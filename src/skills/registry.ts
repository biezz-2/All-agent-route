/**
 * SkillRegistry — memindai direktori skill (Hermes/Claude/agents) dan
 * mendaftarkan tiap SKILL.md sebagai tool Tier-0 read-only di gateway.
 *
 * Skills adalah paket instruksi (prompt), bukan eksekusi langsung — tool
 * `skill::<name>` mengembalikan konten SKILL.md (via output governor,
 * terpotong + artifact bila >12K char) agar klien bisa memuat instruksinya.
 */

import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import type Database from 'better-sqlite3';
import { GatewayCore } from '../core/gateway.js';
import type { SupabaseSkillStore, SkillCatalogRow } from './supabaseStore.js';
import { skillSlug } from './supabaseSync.js';

export const SKILLS_SERVER_ID = 'local-skills';
export const SUPABASE_SKILLS_SERVER_ID = 'supabase-skills';

export interface SkillEntry {
  serverId: string;
  toolName: string; // sudah disanitasi ke charset identifier
  skillId: string; // <source>:<relpath> unik
  filePath: string;
  name: string;
  description: string;
}

/** Tool yang diregistrasi dari katalog skill Supabase (bukan file lokal). */
export interface SupabaseSkillToolEntry {
  serverId: string;
  toolName: string; // sudah disanitasi + dedupe vs skill lokal (supabase prioritas)
  slug: string; // slug katalog Supabase
  name: string;
  description: string;
}

export interface RegisterSkillsOptions {
  /** Store katalog Supabase; null/undefined -> hanya skill lokal seperti biasa. */
  supabaseStore?: SupabaseSkillStore | null;
}

const DEFAULT_SKILL_DIRS = [
  path.join(os.homedir(), '.hermes', 'skills'),
  path.join(os.homedir(), '.claude', 'skills'),
  path.join(os.homedir(), '.agents', 'skills'),
];

function parseFrontmatter(content: string): { name?: string; description?: string } {
  const m = content.match(/^---\s*\n([\s\S]*?)\n---/);
  if (!m) return {};
  const out: Record<string, string> = {};
  for (const line of m[1].split('\n')) {
    const kv = line.match(/^(\w+)\s*:\s*(.*)$/);
    if (kv) out[kv[1]] = kv[2].trim().replace(/^["']|["']$/g, '');
  }
  return { name: out.name, description: out.description };
}

function sanitizeToolName(raw: string): string {
  const cleaned = raw.replace(/[^a-zA-Z0-9._-]/g, '-').replace(/-{2,}/g, '-').replace(/^-|-$/g, '');
  return (cleaned || 'skill').slice(0, 100);
}

/** Pindai `dirs` (rekursif) untuk SKILL.md; return daftar skill ditemukan. */
export function scanSkills(dirs: string[] = DEFAULT_SKILL_DIRS): SkillEntry[] {
  const skills: SkillEntry[] = [];
  const seenToolNames = new Set<string>();

  for (const dir of dirs) {
    if (!fs.existsSync(dir)) continue;
    const source = path.basename(path.dirname(dir)).replace(/^\./, '') || path.basename(dir);
    const walk = (d: string) => {
      let entries: fs.Dirent[];
      try {
        entries = fs.readdirSync(d, { withFileTypes: true });
      } catch {
        return;
      }
      for (const e of entries) {
        const full = path.join(d, e.name);
        if (e.isDirectory()) {
          walk(full);
        } else if (e.isFile() && e.name === 'SKILL.md') {
          try {
            const content = fs.readFileSync(full, 'utf8');
            const fm = parseFrontmatter(content);
            const rel = path.relative(dir, path.dirname(full));
            const rawName = fm.name || rel || path.basename(path.dirname(full));
            let toolName = sanitizeToolName(rawName);
            // hindari tabrakan nama tool antar sumber
            if (seenToolNames.has(toolName)) toolName = sanitizeToolName(`${source}-${toolName}`);
            let suffix = 2;
            while (seenToolNames.has(toolName)) toolName = `${sanitizeToolName(rawName)}-${suffix++}`;
            seenToolNames.add(toolName);
            skills.push({
              serverId: SKILLS_SERVER_ID,
              toolName,
              skillId: `${source}:${rel || rawName}`,
              filePath: full,
              name: rawName,
              description: fm.description || `Skill: ${rawName}`,
            });
          } catch {
            // file tak terbaca -> lewati
          }
        }
      }
    };
    walk(dir);
  }
  return skills;
}

/** Ambil katalog Supabase; error -> stderr sekali + [] (fallback lokal). */
async function fetchSupabaseCatalog(store: SupabaseSkillStore | null | undefined): Promise<SkillCatalogRow[]> {
  if (!store) return [];
  try {
    return await store.listSkills();
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    process.stderr.write(`[omnigate:skills] supabase catalog unavailable: ${msg}\n`);
    return [];
  }
}

/** Dedupe toolName antar baris katalog (supabase vs supabase). */
function dedupeToolName(base: string, taken: Set<string>): string {
  let toolName = base;
  let suffix = 2;
  while (taken.has(toolName)) toolName = `${base}-${suffix++}`;
  taken.add(toolName);
  return toolName;
}

/**
 * Register semua skill ke gateway + upsert baris `servers`.
 * Bila `options.supabaseStore` tersedia & reachable, tiap baris katalog
 * Supabase ikut diregistrasi sebagai tool (serverId 'supabase-skills').
 * Bila toolName lokal & supabase bertabrakan, baris supabase (kanonik)
 * memegang nama bersih; skill lokal di-rename dengan sufiks sumbernya.
 *
 * Return jumlah tool terdaftar + daftar skill lokal & tool supabase
 * (untuk wiring executor di index.ts).
 */
export async function registerSkills(
  gateway: GatewayCore,
  db: Database.Database,
  dirs?: string[],
  options?: RegisterSkillsOptions
): Promise<{ registered: number; skills: SkillEntry[]; supabaseTools: SupabaseSkillToolEntry[] }> {
  const skills = scanSkills(dirs);
  const catalog = await fetchSupabaseCatalog(options?.supabaseStore);

  db.prepare(
    `INSERT INTO servers (id, display_name, transport, status)
     VALUES (?, 'Local Skills (SKILL.md registry)', 'local', 'ACTIVE')
     ON CONFLICT(id) DO UPDATE SET status = 'ACTIVE', updated_at = CURRENT_TIMESTAMP`
  ).run(SKILLS_SERVER_ID);

  // --- Katalog Supabase dulu: prioritas nama kanonik ---
  const taken = new Set<string>();
  const supabaseTools: SupabaseSkillToolEntry[] = [];
  for (const row of catalog) {
    const toolName = dedupeToolName(sanitizeToolName(row.name || row.slug), taken);
    supabaseTools.push({
      serverId: SUPABASE_SKILLS_SERVER_ID,
      toolName,
      slug: row.slug,
      name: row.name,
      description: row.description ?? `Skill: ${row.name}`,
    });
  }

  // --- Skill lokal; rename bila tabrakan dengan nama supabase ---
  // Skill yang sudah ada di katalog Supabase (slug cocok) tidak didaftarkan
  // ulang dari filesystem — Supabase canonical yang melayani (hindari duplikat).
  const catalogSlugs = new Set(catalog.map((r) => r.slug));
  const localServed = skills.filter((s) => catalogSlugs.has(skillSlug(s.skillId)));
  const localOnly = skills.filter((s) => !catalogSlugs.has(skillSlug(s.skillId)));
  if (localServed.length > 0) {
    process.stderr.write(
      `[omnigate:skills] ${localServed.length} skill dilayani dari katalog Supabase (canonical).\n`
    );
  }
  for (const s of localOnly) {
    if (taken.has(s.toolName)) {
      const source = s.skillId.split(':')[0] || 'skill';
      const renamed = dedupeToolName(sanitizeToolName(`${source}-${s.toolName}`), taken);
      s.toolName = renamed;
    } else {
      taken.add(s.toolName);
    }
  }

  for (const s of localOnly) {
    gateway.registerTool(
      SKILLS_SERVER_ID,
      {
        name: s.toolName,
        description: `${s.description} [skill: ${s.skillId}]`,
        inputSchema: { type: 'object', properties: {}, additionalProperties: false },
        annotations: { readOnlyHint: true },
      },
      { tier: 0, autoApprove: true }
    );
  }

  if (supabaseTools.length > 0) {
    db.prepare(
      `INSERT INTO servers (id, display_name, transport, status)
       VALUES (?, 'Supabase Skills Catalog', 'remote', 'ACTIVE')
       ON CONFLICT(id) DO UPDATE SET status = 'ACTIVE', updated_at = CURRENT_TIMESTAMP`
    ).run(SUPABASE_SKILLS_SERVER_ID);

    for (const t of supabaseTools) {
      gateway.registerTool(
        SUPABASE_SKILLS_SERVER_ID,
        {
          name: t.toolName,
          description: `${t.description} [skill: ${t.slug}]`,
          inputSchema: { type: 'object', properties: {}, additionalProperties: false },
          annotations: { readOnlyHint: true },
        },
        { tier: 0, autoApprove: true }
      );
    }
  }

  // Nonaktifkan tool skill yang tidak lagi terdaftar (file dihapus / pindah
  // ke canonical Supabase) — cegah baris stale tetap enabled di katalog.
  const disableStale = (serverId: string, keep: string[]) => {
    if (keep.length === 0) {
      db.prepare(
        `UPDATE tools SET is_enabled = 0, status = 'DISABLED', updated_at = CURRENT_TIMESTAMP
         WHERE server_id = ? AND is_enabled = 1`
      ).run(serverId);
      return;
    }
    const placeholders = keep.map(() => '?').join(',');
    db.prepare(
      `UPDATE tools SET is_enabled = 0, status = 'DISABLED', updated_at = CURRENT_TIMESTAMP
       WHERE server_id = ? AND is_enabled = 1 AND name NOT IN (${placeholders})`
    ).run(serverId, ...keep);
  };
  disableStale(SKILLS_SERVER_ID, localOnly.map((s) => s.toolName));
  disableStale(SUPABASE_SKILLS_SERVER_ID, supabaseTools.map((t) => t.toolName));

  gateway.reloadIndex();
  return { registered: localOnly.length + supabaseTools.length, skills, supabaseTools };
}

/** Executor untuk tool skill: kembalikan konten SKILL.md apa adanya. */
export function skillExecutor(skills: SkillEntry[]) {
  const byTool = new Map(skills.map((s) => [s.toolName, s]));
  return async (_serverId: string, toolName: string): Promise<string> => {
    const s = byTool.get(toolName);
    if (!s) throw new Error(`E_SKILL_NOT_FOUND: skill '${toolName}' tidak terdaftar.`);
    return fs.readFileSync(s.filePath, 'utf8');
  };
}

/**
 * Executor untuk tool dari katalog Supabase: kembalikan `content` skill
 * via store.getSkillContent(slug). Cache in-memory per-proses (slug ->
 * content), tidak pernah di-invalidate — aman untuk umur proses daemon.
 */
export function supabaseSkillExecutor(
  store: SupabaseSkillStore,
  tools: SupabaseSkillToolEntry[]
) {
  const slugByTool = new Map(tools.map((t) => [t.toolName, t.slug]));
  const cache = new Map<string, string>();
  return async (_serverId: string, toolName: string): Promise<string> => {
    const slug = slugByTool.get(toolName);
    if (!slug) throw new Error(`E_SKILL_NOT_FOUND: skill '${toolName}' tidak terdaftar.`);
    const hit = cache.get(slug);
    if (hit !== undefined) return hit;
    const content = await store.getSkillContent(slug);
    if (!content) {
      throw new Error(`E_SKILL_NOT_FOUND: skill '${slug}' tidak ada di katalog Supabase.`);
    }
    cache.set(slug, content.content);
    return content.content;
  };
}
