/**
 * supabaseSync — sinkronisasi skill lokal (SKILL.md registry) ke katalog
 * skill Supabase via upstream MCP server 'supabase' (execute_sql).
 *
 * Setiap skill di-upsert sebagai baris katalog + konten ber-hash sha256;
 * store menentukan changed/unchanged dari content_hash sehingga sync
 * idempotent dan murah dijalankan berulang. Skill yang filenya hilang
 * di-soft-delete (deleted_at) — baris 'upload' tidak pernah disentuh.
 */

import crypto from 'node:crypto';
import fs from 'node:fs';
import { parse as parseYaml } from 'yaml';
import type { SkillEntry } from './registry.js';
import type {
  SupabaseSkillStore,
  UpsertSkillInput,
} from './supabaseStore.js';

export type SkillSource = 'hermes' | 'claude' | 'agents' | 'upload';

const KNOWN_SOURCES = new Set<SkillSource>(['hermes', 'claude', 'agents']);

/** Batas ukuran SKILL.md yang di-sync (byte). */
export const MAX_SKILL_CONTENT_BYTES = 512 * 1024;
/** Abort sync bila terlalu banyak kegagalan beruntun (Supabase down parah). */
const MAX_CONSECUTIVE_FAILURES = 8;

/** sha256 hex dari konten skill — dipakai store untuk deteksi perubahan. */
export function computeContentHash(content: string): string {
  return crypto.createHash('sha256').update(content, 'utf8').digest('hex');
}

/** `source:relpath` -> slug aman [a-z0-9-], maks 80 char. */
export function skillSlug(skillId: string): string {
  return skillId
    .replace(/[^a-zA-Z0-9]+/g, '-')
    .replace(/-{2,}/g, '-')
    .replace(/^-|-$/g, '')
    .toLowerCase()
    .slice(0, 80) || 'skill';
}

/**
 * Petakan skillId -> slug final yang dijamin unik dalam satu batch.
 * skillSlug() lossy (sanitize + truncate 80) — dua skillId berbeda bisa
 * kolaps ke slug sama dan saling menimpa di katalog. Yang pertama (urut
 * skillId) memegang slug dasar; sisanya dapat sufiks hash6 deterministik.
 * Dipakai bareng oleh sync DAN registry (pencocokan canonical).
 */
export function assignSkillSlugs(entries: { skillId: string }[]): Map<string, string> {
  const sorted = [...entries].sort((a, b) =>
    a.skillId < b.skillId ? -1 : a.skillId > b.skillId ? 1 : 0
  );
  const bySlug = new Map<string, string[]>();
  for (const e of sorted) {
    const s = skillSlug(e.skillId);
    const list = bySlug.get(s);
    if (list) list.push(e.skillId);
    else bySlug.set(s, [e.skillId]);
  }
  const map = new Map<string, string>();
  for (const [slug, ids] of bySlug) {
    ids.forEach((id, i) => {
      if (i === 0) {
        map.set(id, slug);
      } else {
        const h = crypto.createHash('sha256').update(id, 'utf8').digest('hex').slice(0, 6);
        const base = slug.slice(0, 73).replace(/-+$/, '');
        map.set(id, `${base}-${h}`);
      }
    });
  }
  return map;
}

function slugifySegment(raw: string): string {
  return raw
    .replace(/[^a-zA-Z0-9]+/g, '-')
    .replace(/-{2,}/g, '-')
    .replace(/^-|-$/g, '')
    .toLowerCase();
}

/** Parse blok frontmatter YAML di awal konten; {} bila tidak ada/rusak. */
function parseFrontmatterObject(content: string): Record<string, unknown> {
  const m = content.match(/^---\s*\n([\s\S]*?)\n---/);
  if (!m) return {};
  try {
    const parsed = parseYaml(m[1]);
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

function normalizeTags(value: unknown): string[] {
  if (Array.isArray(value)) return value.map((v) => String(v));
  if (typeof value === 'string' && value.trim()) return [value];
  return [];
}

export interface SkillMeta {
  slug: string;
  source: SkillSource;
  categorySlug: string | null;
  tags: string[];
  frontmatter: Record<string, unknown>;
}

/**
 * Turunkan metadata katalog dari SkillEntry + konten SKILL.md.
 * slug       = skillId disanitasi (`source:relpath` -> `source-relpath`).
 *              CATATAN: slug final anti-tumbukan dihitung assignSkillSlugs(),
 *              bukan fungsi ini — caller wajib menimpanya.
 * source     = segmen sebelum ':' pertama, dipetakan ke hermes|claude|agents
 *              (fallback 'upload').
 * category   = segmen direktori pertama relpath di bawah root sumber.
 * tags       = frontmatter `tags`/`keywords` (string atau list).
 * frontmatter= objek frontmatter utuh hasil parse YAML.
 */
export function deriveSkillMeta(entry: {
  skillId: string;
  filePath: string;
  name: string;
  description: string;
  content: string;
}): SkillMeta {
  const colon = entry.skillId.indexOf(':');
  const rawSource = colon >= 0 ? entry.skillId.slice(0, colon) : '';
  const source: SkillSource = KNOWN_SOURCES.has(rawSource as SkillSource)
    ? (rawSource as SkillSource)
    : 'upload';
  const rel = colon >= 0 ? entry.skillId.slice(colon + 1) : entry.skillId;

  // Segmen pertama relpath hanya kategori bila ada pemisah path (i.e. nested).
  const segments = rel.split(/[\\/]/).filter(Boolean);
  const categorySlug = segments.length > 1 ? slugifySegment(segments[0]) || null : null;

  const frontmatter = parseFrontmatterObject(entry.content);
  const tagsValue = frontmatter.tags ?? frontmatter.keywords;

  return {
    slug: skillSlug(entry.skillId),
    source,
    categorySlug: categorySlug || null,
    tags: normalizeTags(tagsValue),
    frontmatter,
  };
}

export interface SyncResult {
  scanned: number;
  created: number;
  updated: number;
  unchanged: number;
  /** Baris katalog yang di-soft-delete karena filenya hilang. */
  pruned: number;
  /** true bila sync dihentikan dini karena kegagalan beruntun. */
  aborted?: boolean;
  failed: { slug: string; error: string }[];
}

/**
 * Baca tiap SKILL.md, hash konten, dan upsert ke store Supabase.
 * Error per-skill dikumpulkan ke `failed` tanpa menghentikan skill lain;
 * setelah MAX_CONSECUTIVE_FAILURES kegagalan beruntun sync di-abort
 * (indikasi Supabase down — jangan churn ratusan query sia-sia).
 * Terakhir, baris katalog non-'upload' yang slug-nya tidak ada di scan
 * di-soft-delete (file dihapus -> katalog ikut mati, bukan stale served).
 */
export async function syncSkillsToSupabase(
  skills: SkillEntry[],
  store: SupabaseSkillStore
): Promise<SyncResult> {
  const result: SyncResult = {
    scanned: skills.length,
    created: 0,
    updated: 0,
    unchanged: 0,
    pruned: 0,
    failed: [],
  };

  const slugBySkillId = assignSkillSlugs(skills);
  // Himpunan "masih ada di filesystem" dihitung dari HASIL SCAN, bukan dari
  // keberhasilan upsert — skill yang upsert-nya gagal TIDAK boleh ikut
  // ter-prune selama filenya masih ada.
  const activeSlugs = new Set<string>();
  const scannedSources = new Set<SkillSource>();
  for (const s of skills) {
    activeSlugs.add(slugBySkillId.get(s.skillId) ?? skillSlug(s.skillId));
    const srcRaw = s.skillId.split(':')[0] ?? '';
    scannedSources.add(
      KNOWN_SOURCES.has(srcRaw as SkillSource) ? (srcRaw as SkillSource) : 'upload'
    );
  }
  let consecutiveFailures = 0;

  for (const s of skills) {
    const slug = slugBySkillId.get(s.skillId) ?? skillSlug(s.skillId);
    try {
      const content = await fs.promises.readFile(s.filePath, 'utf8');
      if (Buffer.byteLength(content, 'utf8') > MAX_SKILL_CONTENT_BYTES) {
        throw new Error(`konten melebihi ${MAX_SKILL_CONTENT_BYTES} bytes`);
      }
      const meta = deriveSkillMeta({ ...s, content });
      const input: UpsertSkillInput = {
        slug,
        name: s.name,
        description: s.description,
        source: meta.source,
        categorySlug: meta.categorySlug,
        tags: meta.tags,
        frontmatter: meta.frontmatter,
        content,
        contentHash: computeContentHash(content),
        changeNote: `fs-sync:${meta.source}`,
      };
      const res = await store.upsertSkill(input);
      consecutiveFailures = 0;
      // Kontrak store: changed=false -> hash sama (unchanged);
      // changed + version 1 -> baris baru (created); changed + version >1 -> update.
      if (!res.changed) result.unchanged++;
      else if (res.version === 1) result.created++;
      else result.updated++;
    } catch (err) {
      result.failed.push({
        slug,
        error: err instanceof Error ? err.message : String(err),
      });
      consecutiveFailures++;
      if (consecutiveFailures >= MAX_CONSECUTIVE_FAILURES) {
        result.aborted = true;
        break;
      }
    }
  }

  // Prune: soft-delete baris katalog yang filenya sudah tidak ada.
  // Guard conservative: hanya source yang benar-benar punya minimal satu
  // skill ter-scan; source tanpa satupun skill discan tidak disentuh
  // (mungkin dirs-nya sedang unmount). Baris 'upload' tidak pernah di-prune.
  // Best-effort: kegagalan list/softDelete tidak membatalkan hasil sync.
  if (!result.aborted && scannedSources.size > 0) {
    try {
      const catalog = await store.listSkills();
      const stale = catalog
        .filter(
          (r) =>
            r.source !== 'upload' &&
            scannedSources.has(r.source as SkillSource) &&
            !activeSlugs.has(r.slug)
        )
        .map((r) => r.slug);
      if (stale.length > 0) {
        result.pruned = await store.softDeleteSkills(stale);
      }
    } catch {
      // prune best-effort — tidak apa-apa bila gagal
    }
  }

  return result;
}

function formatSyncSummary(r: SyncResult): string {
  const aborted = r.aborted ? ' [ABORTED: consecutive failures]' : '';
  return (
    `[OmniGate] skills sync: ${r.created} created, ${r.updated} updated, ` +
    `${r.unchanged} unchanged, ${r.pruned} pruned, ${r.failed.length} failed${aborted}`
  );
}

/** Convenience: jalankan sync lalu tulis ringkasan ke stderr. */
export async function syncAndLog(
  skills: SkillEntry[],
  store: SupabaseSkillStore
): Promise<SyncResult> {
  const r = await syncSkillsToSupabase(skills, store);
  process.stderr.write(`${formatSyncSummary(r)}\n`);
  return r;
}

/** Dipakai index.ts untuk logging fire-and-forget. */
export function formatSkillsSyncSummary(r: SyncResult): string {
  return formatSyncSummary(r);
}
