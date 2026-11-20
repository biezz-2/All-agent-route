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
import { assignSkillSlugs, skillSlug } from './supabaseSync.js';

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
  let cleaned = raw
    .replace(/[^a-zA-Z0-9._-]/g, '-')
    .replace(/-{2,}/g, '-')
    .replace(/^-|-$/g, '');
  // Kontrak identifier gateway: harus diawali alfanumerik — nama seperti
  // '.hidden'/'..' akan dilempar E_INVALID_IDENTIFIER dan membunuh bootstrap.
  if (cleaned && !/^[A-Za-z0-9]/.test(cleaned)) cleaned = `s-${cleaned}`;
  return (cleaned || 'skill').slice(0, 100);
}

/**
 * Pindai `dirs` (rekursif) untuk SKILL.md; return daftar skill ditemukan.
 * Async (fs.promises) agar ratusan file tidak mem-block event loop daemon.
 * Urutan deterministik: entry di-sort per nama direktori.
 */
export async function scanSkills(dirs: string[] = DEFAULT_SKILL_DIRS): Promise<SkillEntry[]> {
  const skills: SkillEntry[] = [];
  const seenToolNames = new Set<string>();

  const walk = async (dir: string, source: string, baseDir: string): Promise<void> => {
    let entries: fs.Dirent[];
    try {
      entries = await fs.promises.readdir(dir, { withFileTypes: true });
    } catch {
      return;
    }
    entries.sort((a, b) => (a.name < b.name ? -1 : a.name > b.name ? 1 : 0));
    for (const e of entries) {
      const full = path.join(dir, e.name);
      if (e.isDirectory()) {
        await walk(full, source, baseDir);
      } else if (e.isFile() && e.name === 'SKILL.md') {
        try {
          const content = await fs.promises.readFile(full, 'utf8');
          const fm = parseFrontmatter(content);
          const rel = path.relative(baseDir, path.dirname(full));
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

  for (const dir of dirs) {
    try {
      const stat = await fs.promises.stat(dir);
      if (!stat.isDirectory()) continue;
    } catch {
      continue;
    }
    const source = path.basename(path.dirname(dir)).replace(/^\./, '') || path.basename(dir);
    await walk(dir, source, dir);
  }
  return skills;
}

/**
 * Ambil katalog Supabase.
 * ok=true  -> katalog valid (boleh kosong); ok=false -> fetch GAGAL.
 * Bila fetch gagal, caller TIDAK boleh men-disable tool supabase-skills yang
 * sudah ada — katalog kosong karena error bukan berarti semua skill dihapus.
 * ok=true juga bila tidak ada store (fitur nonaktif -> disableStale wajar).
 */
async function fetchSupabaseCatalog(
  store: SupabaseSkillStore | null | undefined
): Promise<{ rows: SkillCatalogRow[]; ok: boolean }> {
  if (!store) return { rows: [], ok: true };
  try {
    return { rows: await store.listSkills(), ok: true };
  } catch (err) {
    const msg = err instanceof Error ? err.message : String(err);
    process.stderr.write(`[omnigate:skills] supabase catalog unavailable: ${msg}\n`);
    return { rows: [], ok: false };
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
): Promise<{
  registered: number;
  skills: SkillEntry[];
  supabaseTools: SupabaseSkillToolEntry[];
  /** false = fetch katalog gagal; supabaseTools=[] tapi tool lama JANGAN di-disable. */
  catalogOk: boolean;
}> {
  const skills = await scanSkills(dirs);
  const { rows: catalog, ok: catalogOk } = await fetchSupabaseCatalog(options?.supabaseStore);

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
  // Slug anti-tumbukan harus SAMA dengan yang dipakai syncSkillsToSupabase —
  // assignSkillSlugs() deterministik untuk himpunan skillId yang sama.
  const slugBySkillId = assignSkillSlugs(skills);
  const slugOf = (s: SkillEntry) => slugBySkillId.get(s.skillId) ?? skillSlug(s.skillId);
  const localServed = skills.filter((s) => catalogSlugs.has(slugOf(s)));
  const localOnly = skills.filter((s) => !catalogSlugs.has(slugOf(s)));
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

  // Satu skill rusak (nama aneh, dsb.) tidak boleh membunuh seluruh bootstrap.
  const safeRegister = (
    serverId: string,
    def: Parameters<GatewayCore['registerTool']>[1],
    opts: Parameters<GatewayCore['registerTool']>[2]
  ) => {
    try {
      gateway.registerTool(serverId, def, opts);
    } catch (err) {
      process.stderr.write(
        `[omnigate:skills] skip tool '${serverId}::${def.name}': ${err instanceof Error ? err.message : String(err)}\n`
      );
    }
  };
  const skillRegOpts = {
    tier: 0 as const,
    autoApprove: true,
    reviveDisabled: true,
    deferIndexReload: true,
  };

  for (const s of localOnly) {
    safeRegister(
      SKILLS_SERVER_ID,
      {
        name: s.toolName,
        description: `${s.description} [skill: ${s.skillId}]`,
        inputSchema: { type: 'object', properties: {}, additionalProperties: false },
        annotations: { readOnlyHint: true },
      },
      skillRegOpts
    );
  }

  if (supabaseTools.length > 0) {
    db.prepare(
      `INSERT INTO servers (id, display_name, transport, status)
       VALUES (?, 'Supabase Skills Catalog', 'remote', 'ACTIVE')
       ON CONFLICT(id) DO UPDATE SET status = 'ACTIVE', updated_at = CURRENT_TIMESTAMP`
    ).run(SUPABASE_SKILLS_SERVER_ID);

    for (const t of supabaseTools) {
      safeRegister(
        SUPABASE_SKILLS_SERVER_ID,
        {
          name: t.toolName,
          description: `${t.description} [skill: ${t.slug}]`,
          inputSchema: { type: 'object', properties: {}, additionalProperties: false },
          annotations: { readOnlyHint: true },
        },
        skillRegOpts
      );
    }
  }

  // Nonaktifkan tool skill yang tidak lagi terdaftar (file dihapus / pindah
  // ke canonical Supabase) — cegah baris stale tetap enabled di katalog.
  // PENTING: disableStale untuk supabase-skills hanya bila katalog BERHASIL
  // di-fetch — fetch gagal != semua skill dihapus.
  const disableStale = (serverId: string, keep: string[]) => {
    if (keep.length === 0) {
      db.prepare(
        `UPDATE tools SET is_enabled = 0, status = 'DISABLED', updated_at = CURRENT_TIMESTAMP
         WHERE server_id = ? AND is_enabled = 1`
      ).run(serverId);
      return;
    }
    // json_each: satu parameter JSON — aman dari batas SQLITE_MAX_VARIABLE_NUMBER.
    db.prepare(
      `UPDATE tools SET is_enabled = 0, status = 'DISABLED', updated_at = CURRENT_TIMESTAMP
       WHERE server_id = ? AND is_enabled = 1
         AND name NOT IN (SELECT value FROM json_each(?))`
    ).run(serverId, JSON.stringify(keep));
  };
  disableStale(SKILLS_SERVER_ID, localOnly.map((s) => s.toolName));
  if (catalogOk) {
    disableStale(SUPABASE_SKILLS_SERVER_ID, supabaseTools.map((t) => t.toolName));
  } else {
    process.stderr.write(
      '[omnigate:skills] catalog fetch gagal — tool supabase-skills yang ada dibiarkan (tidak di-disable).\n'
    );
  }

  gateway.reloadIndex();
  return {
    registered: localOnly.length + supabaseTools.length,
    skills,
    supabaseTools,
    catalogOk,
  };
}

/** Executor untuk tool skill: kembalikan konten SKILL.md apa adanya. */
export function skillExecutor(skills: SkillEntry[]) {
  const byTool = new Map(skills.map((s) => [s.toolName, s]));
  return async (_serverId: string, toolName: string): Promise<string> => {
    const s = byTool.get(toolName);
    if (!s) throw new Error(`E_SKILL_NOT_FOUND: skill '${toolName}' tidak terdaftar.`);
    return fs.promises.readFile(s.filePath, 'utf8');
  };
}

/**
 * Executor untuk tool dari katalog Supabase: kembalikan `content` skill
 * via store.getSkillContent(slug). Cache in-memory per-proses dengan TTL
 * (default 15 menit) — konten bisa berubah via sync tanpa restart daemon.
 */
export function supabaseSkillExecutor(
  store: SupabaseSkillStore,
  tools: SupabaseSkillToolEntry[],
  ttlMs = 15 * 60_000
) {
  const slugByTool = new Map(tools.map((t) => [t.toolName, t.slug]));
  const cache = new Map<string, { content: string; expires: number }>();
  return async (_serverId: string, toolName: string): Promise<string> => {
    const slug = slugByTool.get(toolName);
    if (!slug) throw new Error(`E_SKILL_NOT_FOUND: skill '${toolName}' tidak terdaftar.`);
    const hit = cache.get(slug);
    if (hit && hit.expires > Date.now()) return hit.content;
    const content = await store.getSkillContent(slug);
    if (!content) {
      throw new Error(`E_SKILL_NOT_FOUND: skill '${slug}' tidak ada di katalog Supabase.`);
    }
    cache.set(slug, { content: content.content, expires: Date.now() + ttlMs });
    return content.content;
  };
}
