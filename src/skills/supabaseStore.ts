/**
 * SupabaseSkillStore — akses katalog skill di Supabase lewat upstream MCP
 * `supabase` (tool `execute_sql`), dipanggil langsung via UpstreamConnector
 * (bypass tier gate karena ini jalur internal trusted, bukan tool LLM).
 *
 * Kontrak DB: schema `skills`, tabel skill_categories/skills/skill_versions,
 * function list_skills/get_skill_content/search_skills.
 */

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

/**
 * execute_sql membungkus hasil dalam JSON envelope:
 * {"result":"...<untrusted-data-UUID>\n<rows JSON>\n</untrusted-data-UUID>..."}
 * Ekstrak payload di antara tag pembuka pertama dan tag penutup TERAKHIR
 * (payload bisa memuat teks yang mirip tag di dalam string JSON).
 */
function extractPayload(text: string): string {
  const t = text.trim();
  const closeIdx = t.lastIndexOf('</untrusted-data-');
  if (closeIdx === -1) return t;
  // Prosa pembungkus juga menyebut tag yang sama ("below <untrusted-data-..>
  // boundaries") — blok data adalah tag pembuka TERAKHIR sebelum penutup.
  const openIdx = t.lastIndexOf('<untrusted-data-', closeIdx);
  if (openIdx === -1) return t;
  const payloadStart = t.indexOf('>', openIdx) + 1;
  return t.slice(payloadStart, closeIdx).trim();
}

function parseRows(text: string, what: string): Record<string, unknown>[] {
  let payload = text.trim();
  // execute_sql envelope: JSON object {"result":"...<untrusted-data-..>ROWS</untrusted-data-..>..."}
  try {
    const outer = JSON.parse(payload) as unknown;
    if (outer && typeof outer === 'object' && typeof (outer as { result?: unknown }).result === 'string') {
      payload = extractPayload((outer as { result: string }).result);
    }
  } catch {
    // bukan JSON envelope — coba extract tag langsung (bare array / plain rows)
    payload = extractPayload(payload);
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(payload);
  } catch {
    throw new Error(`SupabaseSkillStore: ${what} — non-JSON response: ${payload.slice(0, 200)}`);
  }
  if (!Array.isArray(parsed)) {
    throw new Error(`SupabaseSkillStore: ${what} — expected JSON array, got ${typeof parsed}`);
  }
  return parsed as Record<string, unknown>[];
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
  constructor(private readonly runner: SqlRunner) {}

  async listSkills(): Promise<SkillCatalogRow[]> {
    const text = await this.runner('SELECT * FROM skills.list_skills()');
    return parseRows(text, 'listSkills').map(toCatalogRow);
  }

  async getSkillContent(slug: string): Promise<SkillContent | null> {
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
    const args = [
      escOrNull(opts.query ?? null),
      escOrNull(opts.category ?? null),
      escOrNull(opts.tag ?? null),
      escOrNull(opts.source ?? null),
      String(Math.max(1, Math.min(1000, opts.limit ?? 50))),
    ];
    const text = await this.runner(
      `SELECT * FROM skills.search_skills(${args.join(',')})`
    );
    return parseRows(text, 'searchSkills').map(toCatalogRow);
  }

  async ensureCategory(slug: string, name: string): Promise<string | null> {
    const text = await this.runner(
      `INSERT INTO skills.skill_categories (slug, name)
       VALUES ('${esc(slug)}', '${esc(name)}')
       ON CONFLICT (slug) DO NOTHING
       RETURNING id`
    );
    const rows = parseRows(text, 'ensureCategory');
    const id = rows[0]?.id;
    if (id) return String(id);
    const existing = await this.runner(
      `SELECT id FROM skills.skill_categories WHERE slug = '${esc(slug)}'`
    );
    const id2 = parseRows(existing, 'ensureCategory-lookup')[0]?.id;
    return id2 ? String(id2) : null;
  }

  async upsertSkill(input: UpsertSkillInput): Promise<{ slug: string; version: number; changed: boolean }> {
    const existingText = await this.runner(
      `SELECT id, version, content_hash FROM skills.skills WHERE slug = '${esc(input.slug)}'`
    );
    const existing = parseRows(existingText, 'upsertSkill-select')[0] as
      | { id: string; version: number; content_hash: string }
      | undefined;

    if (existing && existing.content_hash === input.contentHash) {
      // Heal: upsert sebelumnya bisa gagal setelah INSERT skills tapi sebelum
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

    const version = existing ? Number(existing.version) + 1 : 1;
    const categoryId = input.categorySlug ? await this.ensureCategory(input.categorySlug, input.categorySlug) : null;
    const skillId = existing
      ? String(existing.id)
      : await this.insertSkillRow(input, version, categoryId);

    if (!existing) {
      await this.insertVersionRow(skillId, input, version);
      return { slug: input.slug, version, changed: true };
    }

    await this.runner(
      `UPDATE skills.skills SET
         name = '${esc(input.name)}',
         description = ${escOrNull(input.description)},
         version = ${version},
         content_hash = '${esc(input.contentHash)}',
         category_id = ${categoryId ? `'${esc(categoryId)}'::uuid` : 'NULL'},
         tags = ${textArray(input.tags)},
         frontmatter = ${jsonb(input.frontmatter)},
         updated_at = now()
       WHERE id = '${esc(skillId)}'::uuid`
    );
    await this.insertVersionRow(skillId, input, version);
    return { slug: input.slug, version, changed: true };
  }

  private async insertSkillRow(
    input: UpsertSkillInput,
    version: number,
    categoryId: string | null
  ): Promise<string> {
    const text = await this.runner(
      `INSERT INTO skills.skills
         (slug, name, description, source, version, content_hash, category_id, tags, frontmatter, updated_at)
       VALUES ('${esc(input.slug)}', '${esc(input.name)}', ${escOrNull(input.description)},
               '${esc(input.source)}', ${version}, '${esc(input.contentHash)}',
               ${categoryId ? `'${esc(categoryId)}'::uuid` : 'NULL'},
               ${textArray(input.tags)}, ${jsonb(input.frontmatter)}, now())
       RETURNING id`
    );
    const id = parseRows(text, 'upsertSkill-insert')[0]?.id;
    if (!id) throw new Error(`SupabaseSkillStore: upsertSkill('${input.slug}') — INSERT returned no id`);
    return String(id);
  }

  private async insertVersionRow(skillId: string, input: UpsertSkillInput, version: number): Promise<void> {
    await this.runner(
      `INSERT INTO skills.skill_versions
         (skill_id, version, content_hash, content, frontmatter, change_note)
       VALUES ('${esc(skillId)}'::uuid, ${version}, '${esc(input.contentHash)}',
               '${esc(input.content)}', ${jsonb(input.frontmatter)}, ${escOrNull(input.changeNote ?? null)})`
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
  serverId = 'supabase'
): SupabaseSkillStore {
  if (!connector) {
    throw new Error(`SupabaseSkillStore: upstream connector '${serverId}' not available`);
  }
  const runner: SqlRunner = async (query: string) => {
    // Endpoint self-hosted kadang reset koneksi (envoy/studio cold start);
    // retry transient connection errors dengan backoff pendek.
    const transient = (msg: string) =>
      /connection (termination|reset|refused)|disconnect\/reset|ECONNRESET|ETIMEDOUT|timeout/i.test(msg);
    let lastErr: unknown;
    for (let attempt = 0; attempt < 3; attempt++) {
      try {
        const r = await connector.callTool('execute_sql', { query });
        if (r.isError) throw new Error(`SupabaseSkillStore execute_sql: ${r.text.slice(0, 500)}`);
        return r.text;
      } catch (err) {
        lastErr = err;
        const msg = err instanceof Error ? err.message : String(err);
        if (!transient(msg) || attempt === 2) break;
        await new Promise((r) => setTimeout(r, 1000 * (attempt + 1)));
      }
    }
    throw lastErr instanceof Error ? lastErr : new Error(String(lastErr));
  };
  return new SupabaseSkillStore(runner);
}
