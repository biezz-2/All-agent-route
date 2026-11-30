/**
 * SupabaseSkillStore — akses katalog skill di Supabase lewat upstream MCP
 * `supabase` (tool `execute_sql`), dipanggil langsung via UpstreamConnector
 * (bypass tier gate karena ini jalur internal trusted, bukan tool LLM).
 *
 * Kontrak DB: schema `skills`, tabel skill_categories/skills/skill_versions,
 * function list_skills/get_skill_content/search_skills.
 * Butuh migrasi db/skills/003_sync_hardening.sql (kolom deleted_at).
 */

import crypto from 'node:crypto';

export interface SkillCatalogRow {
  slug: string;
  name: string;
  description: string | null;
  source: string;
  version: number;
  category_slug: string | null;
  tags: string[];
  content_hash: string;
  updated_at: string;
}

export interface SkillContent {
  version: number;
  content_hash: string;
  content: string;
  frontmatter: Record<string, unknown>;
}

export interface UpsertSkillInput {
  slug: string;
  name: string;
  description: string | null;
  source: 'hermes' | 'claude' | 'agents' | 'upload';
  categorySlug: string | null;
  tags: string[];
  frontmatter: Record<string, unknown>;
  content: string;
  contentHash: string;
  changeNote?: string;
}

export type SqlRunner = (query: string) => Promise<string>;

/** Audit hook opsional — dipanggil sekali per query dengan hash+metadata saja. */
export interface SqlAuditEntry {
  queryHash: string;
  queryBytes: number;
  attempts: number;
  ok: boolean;
  error?: string;
}
export type SqlAuditHook = (entry: SqlAuditEntry) => void;

const SLUG_RE = /^[a-z0-9][a-z0-9-]{0,79}$/;
const MAX_CONTENT_BYTES = 512 * 1024;

function esc(v: string): string {
  return v.replace(/'/g, "''");
}

function escOrNull(v: string | null): string {
  return v === null ? 'NULL' : `'${esc(v)}'`;
}

function jsonb(v: Record<string, unknown>): string {
  return `'${esc(JSON.stringify(v))}'::jsonb`;
}

function textArray(tags: string[]): string {
  if (tags.length === 0) return "'{}'::text[]";
  return `ARRAY[${tags.map((t) => `'${esc(t)}'`).join(',')}]::text[]`;
}

function assertSlug(slug: string, what: string): void {
  if (!SLUG_RE.test(slug)) {
    throw new Error(`SupabaseSkillStore: ${what} slug tidak valid: ${JSON.stringify(slug.slice(0, 100))}`);
  }
}

/**
 * execute_sql membungkus hasil dalam JSON envelope:
 * {"result":"...<untrusted-data-UUID>\n<rows JSON>\n</untrusted-data-UUID>..."}
 * Payload diekstrak dari tag pembuka/penutup; konten skill bisa memuat teks
 * mirip tag di dalam string JSON, jadi kandidat diambil dari beberapa
 * strategi dan JSON.parse dicoba per kandidat.
 */
function payloadCandidates(text: string): string[] {
  const t = text.trim();
  const out: string[] = [t];
  const slice = (openIdx: number, closeIdx: number): string | null => {
    if (openIdx === -1 || closeIdx === -1) return null;
    const payloadStart = t.indexOf('>', openIdx) + 1;
    if (payloadStart <= 0) return null;
    return t.slice(payloadStart, closeIdx).trim();
  };
  // Strategi 1: tag penutup TERAKHIR + tag pembuka terakhir sebelumnya
  // (prosa pembungkus ikut menyebut tag yang sama).
  const closeLast = t.lastIndexOf('</untrusted-data-');
  if (closeLast !== -1) {
    const open = t.lastIndexOf('<untrusted-data-', closeLast);
    const p = slice(open, closeLast);
    if (p && p !== t) out.push(p);
  }
  // Strategi 2: pasangan pertama (cadangan bila konten memuat close-tag palsu).
  const openFirst = t.indexOf('<untrusted-data-');
  if (openFirst !== -1) {
    const close = t.indexOf('</untrusted-data-', openFirst);
    const p = slice(openFirst, close);
    if (p && p !== t && !out.includes(p)) out.push(p);
  }
  return out;
}

function tryParseRows(payload: string, what: string): Record<string, unknown>[] {
  let parsed: unknown;
  try {
    parsed = JSON.parse(payload);
  } catch {
    throw new Error(`SupabaseSkillStore: ${what} — non-JSON response: ${payload.slice(0, 200)}`);
  }
  if (!Array.isArray(parsed)) {
    throw new Error(`SupabaseSkillStore: ${what} — expected JSON array, got ${typeof parsed}`);
  }
  if (!parsed.every((r) => r !== null && typeof r === 'object' && !Array.isArray(r))) {
    throw new Error(`SupabaseSkillStore: ${what} — expected array of objects`);
  }
  return parsed as Record<string, unknown>[];
}

function parseRows(text: string, what: string): Record<string, unknown>[] {
  let payload = text.trim();
  // execute_sql envelope: JSON object {"result":"...<untrusted-data-..>ROWS</untrusted-data-..>..."}
  try {
    const outer = JSON.parse(payload) as unknown;
    if (outer && typeof outer === 'object' && typeof (outer as { result?: unknown }).result === 'string') {
      payload = (outer as { result: string }).result;
    }
  } catch {
    // bukan JSON envelope — coba extract tag langsung (bare array / plain rows)
  }
  let lastErr: unknown;
  for (const candidate of payloadCandidates(payload)) {
    try {
      return tryParseRows(candidate, what);
    } catch (err) {
      lastErr = err;
    }
  }
  throw lastErr instanceof Error ? lastErr : new Error(String(lastErr));
}

function toCatalogRow(r: Record<string, unknown>): SkillCatalogRow {
  return {
    slug: String(r.slug ?? ''),
    name: String(r.name ?? ''),
    description: (r.description as string | null) ?? null,
    source: String(r.source ?? ''),
    version: Number(r.version ?? 0),
    category_slug: (r.category_slug as string | null) ?? null,
    tags: Array.isArray(r.tags) ? (r.tags as string[]) : [],
    content_hash: String(r.content_hash ?? ''),
    updated_at: String(r.updated_at ?? ''),
  };
}

export class SupabaseSkillStore {
  private readonly categoryIds = new Map<string, string>();

  constructor(private readonly runner: SqlRunner) {}

  async listSkills(): Promise<SkillCatalogRow[]> {
    const text = await this.runner('SELECT * FROM skills.list_skills()');
    return parseRows(text, 'listSkills').map(toCatalogRow);
  }

  async getSkillContent(slug: string): Promise<SkillContent | null> {
    assertSlug(slug, 'getSkillContent');
    const text = await this.runner(
      `SELECT * FROM skills.get_skill_content('${esc(slug)}')`
    );
    const rows = parseRows(text, 'getSkillContent');
    const r = rows[0];
    if (!r) return null;
    return {
      version: Number(r.version ?? 0),
      content_hash: String(r.content_hash ?? ''),
      content: String(r.content ?? ''),
      frontmatter:
        r.frontmatter && typeof r.frontmatter === 'object'
          ? (r.frontmatter as Record<string, unknown>)
          : {},
    };
  }

  async searchSkills(opts: {
    query?: string;
    category?: string;
    tag?: string;
    source?: string;
    limit?: number;
  } = {}): Promise<SkillCatalogRow[]> {
    const rawLimit = opts.limit ?? 50;
    const limit = Number.isFinite(rawLimit)
      ? Math.max(1, Math.min(1000, Math.floor(rawLimit)))
      : 50;
    const args = [
      escOrNull(opts.query ?? null),
      escOrNull(opts.category ?? null),
      escOrNull(opts.tag ?? null),
      escOrNull(opts.source ?? null),
      String(limit),
    ];
    const text = await this.runner(
      `SELECT * FROM skills.search_skills(${args.join(',')})`
    );
    return parseRows(text, 'searchSkills').map(toCatalogRow);
  }

  async ensureCategory(slug: string, name: string): Promise<string | null> {
    assertSlug(slug, 'ensureCategory');
    const cached = this.categoryIds.get(slug);
    if (cached) return cached;
    const displayName = slug
      .split('-')
      .map((w) => (w ? w[0].toUpperCase() + w.slice(1) : w))
      .join(' ');
    const text = await this.runner(
      `INSERT INTO skills.skill_categories (slug, name)
       VALUES ('${esc(slug)}', '${esc(displayName)}')
       ON CONFLICT (slug) DO NOTHING
       RETURNING id`
    );
    const rows = parseRows(text, 'ensureCategory');
    let id = rows[0]?.id ? String(rows[0].id) : null;
    if (!id) {
      const existing = await this.runner(
        `SELECT id FROM skills.skill_categories WHERE slug = '${esc(slug)}'`
      );
      const id2 = parseRows(existing, 'ensureCategory-lookup')[0]?.id;
      id = id2 ? String(id2) : null;
    }
    if (id) this.categoryIds.set(slug, id);
    return id;
  }

  /**
   * Upsert atomik per skill:
   *  - SELECT existing (id, version, content_hash, deleted_at)
   *  - hash sama & tidak deleted -> heal cek versi yatim -> unchanged
   *  - selain itu SATU statement CTE: INSERT..ON CONFLICT(slug) DO UPDATE
   *    (version = lama + 1) + INSERT skill_versions ON CONFLICT DO NOTHING.
   *    Atomic dalam satu execute_sql dan idempotent terhadap retry
   *    (unique violation mustahil; write yang sama bisa diulang aman).
   */
  async upsertSkill(input: UpsertSkillInput): Promise<{ slug: string; version: number; changed: boolean }> {
    assertSlug(input.slug, 'upsertSkill');
    if (Buffer.byteLength(input.content, 'utf8') > MAX_CONTENT_BYTES) {
      throw new Error(`SupabaseSkillStore: konten '${input.slug}' melebihi ${MAX_CONTENT_BYTES} bytes`);
    }
    const existingText = await this.runner(
      `SELECT id, version, content_hash, deleted_at FROM skills.skills WHERE slug = '${esc(input.slug)}'`
    );
    const existing = parseRows(existingText, 'upsertSkill-select')[0] as
      | { id: string; version: number; content_hash: string; deleted_at: string | null }
      | undefined;
    const resurrect = existing?.deleted_at != null;

    if (existing && existing.content_hash === input.contentHash && !resurrect) {
      // Heal: upsert sebelumnya bisa gagal setelah UPDATE skills tapi sebelum
      // INSERT skill_versions — hash cocok tapi konten versi belum tentu ada.
      const versionCheck = await this.runner(
        `SELECT 1 AS ok FROM skills.skill_versions
         WHERE skill_id = '${esc(String(existing.id))}'::uuid AND version = ${Number(existing.version)}
         LIMIT 1`
      );
      if (parseRows(versionCheck, 'upsertSkill-version-check').length === 0) {
        await this.insertVersionRow(String(existing.id), input, Number(existing.version));
      }
      return { slug: input.slug, version: Number(existing.version), changed: false };
    }

    const categoryId = input.categorySlug
      ? await this.ensureCategory(input.categorySlug, input.categorySlug)
      : null;
    const catSql = categoryId ? `'${esc(categoryId)}'::uuid` : 'NULL';
    const changeNote = escOrNull(input.changeNote ?? null);

    // SATU statement: upsert baris skills + insert versi baru (idempotent).
    // `sk.version` di DO UPDATE = versi lama -> +1; INSERT baru selalu v1.
    // ON CONFLICT (skill_id, version) DO NOTHING membuat retry pasca-commit
    // tidak meledak unique violation.
    const text = await this.runner(
      `WITH up AS (
         INSERT INTO skills.skills AS sk
           (slug, name, description, source, version, content_hash, category_id, tags, frontmatter, updated_at, deleted_at)
         VALUES ('${esc(input.slug)}', '${esc(input.name)}', ${escOrNull(input.description)},
                 '${esc(input.source)}', 1, '${esc(input.contentHash)}',
                 ${catSql}, ${textArray(input.tags)}, ${jsonb(input.frontmatter)}, now(), NULL)
         ON CONFLICT (slug) DO UPDATE SET
           name = excluded.name,
           description = excluded.description,
           source = excluded.source,
           version = sk.version + 1,
           content_hash = excluded.content_hash,
           category_id = excluded.category_id,
           tags = excluded.tags,
           frontmatter = excluded.frontmatter,
           updated_at = now(),
           deleted_at = NULL
         RETURNING id, version
       ),
       ver AS (
         INSERT INTO skills.skill_versions
           (skill_id, version, content_hash, content, frontmatter, change_note)
         SELECT up.id, up.version, '${esc(input.contentHash)}',
                '${esc(input.content)}', ${jsonb(input.frontmatter)}, ${changeNote}
         FROM up
         ON CONFLICT (skill_id, version) DO NOTHING
       )
       SELECT id, version FROM up`
    );
    const row = parseRows(text, 'upsertSkill-upsert')[0];
    const version = Number(row?.version ?? (existing ? Number(existing.version) + 1 : 1));
    return { slug: input.slug, version, changed: true };
  }

  /**
   * Soft-delete baris katalog yang filenya sudah tidak ada (slug tidak lagi
   * discan). Hanya baris non-deleted; return jumlah baris yang ditandai.
   */
  async softDeleteSkills(slugs: string[]): Promise<number> {
    if (slugs.length === 0) return 0;
    for (const s of slugs) assertSlug(s, 'softDeleteSkills');
    const arr = `ARRAY[${slugs.map((s) => `'${esc(s)}'`).join(',')}]::text[]`;
    const text = await this.runner(
      `UPDATE skills.skills
       SET deleted_at = now(), updated_at = now()
       WHERE deleted_at IS NULL AND slug = ANY(${arr})
       RETURNING slug`
    );
    return parseRows(text, 'softDeleteSkills').length;
  }

  private async insertVersionRow(skillId: string, input: UpsertSkillInput, version: number): Promise<void> {
    await this.runner(
      `INSERT INTO skills.skill_versions
         (skill_id, version, content_hash, content, frontmatter, change_note)
       VALUES ('${esc(skillId)}'::uuid, ${version}, '${esc(input.contentHash)}',
               '${esc(input.content)}', ${jsonb(input.frontmatter)}, ${escOrNull(input.changeNote ?? null)})
       ON CONFLICT (skill_id, version) DO NOTHING`
    );
  }
}

export function createSupabaseSkillStore(
  connector:
    | {
        callTool(
          name: string,
          args: Record<string, unknown>
        ): Promise<{ text: string; isError: boolean }>;
      }
    | null
    | undefined,
  serverId = 'supabase',
  audit?: SqlAuditHook
): SupabaseSkillStore {
  if (!connector) {
    throw new Error(`SupabaseSkillStore: upstream connector '${serverId}' not available`);
  }
  const runner: SqlRunner = async (query: string) => {
    // Endpoint self-hosted kadang reset koneksi (envoy/studio cold start);
    // retry transient connection errors dengan backoff pendek.
    const transient = (msg: string) =>
      /connection (termination|reset|refused)|disconnect\/reset|ECONNRESET|ETIMEDOUT|timeout/i.test(msg);
    const queryHash = crypto.createHash('sha256').update(query, 'utf8').digest('hex');
    const queryBytes = Buffer.byteLength(query, 'utf8');
    let lastErr: unknown;
    let attempts = 0;
    for (let attempt = 0; attempt < 3; attempt++) {
      attempts = attempt + 1;
      try {
        const r = await connector.callTool('execute_sql', { query });
        if (r.isError) throw new Error(`SupabaseSkillStore execute_sql: ${r.text.slice(0, 500)}`);
        audit?.({ queryHash, queryBytes, attempts, ok: true });
        return r.text;
      } catch (err) {
        lastErr = err;
        const msg = err instanceof Error ? err.message : String(err);
        if (!transient(msg) || attempt === 2) break;
        await new Promise((r) => setTimeout(r, 1000 * (attempt + 1)));
      }
    }
    audit?.({
      queryHash,
      queryBytes,
      attempts,
      ok: false,
      error: lastErr instanceof Error ? lastErr.message.slice(0, 300) : String(lastErr).slice(0, 300),
    });
    throw lastErr instanceof Error ? lastErr : new Error(String(lastErr));
  };
  return new SupabaseSkillStore(runner);
}
