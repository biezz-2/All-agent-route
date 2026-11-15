# Skills Catalog Schema

Postgres schema (`skills`) backing the OmniGate skills catalog. Applied to the
self-hosted Supabase Postgres in the `supabase-db` docker container (db `postgres`).

## Tables

- `skills.skill_categories` — category taxonomy (slug, name, description).
- `skills.skills` — catalog entries: slug, source (`hermes|claude|agents|upload`),
  current `version`, `content_hash`, `frontmatter` (jsonb), `tags` (text[]),
  `deleted_at` (soft-delete; excluded from all read functions).
- `skills.skill_versions` — immutable versioned content; `content` holds the full
  skill markdown. Unique `(skill_id, version)`. Cascade-deleted with the skill.

Indexes on `category_id`, `source`, GIN on `tags`, partial index on `deleted_at`,
and `content_hash` on versions. CHECK constraints enforce `version >= 1`.

## Functions (RPC)

- `skills.get_skill_content(p_slug)` — latest version row for a slug (serving path).
- `skills.list_skills()` — full catalog with category slug (active rows only).
- `skills.search_skills(query, category, tag, source, limit)` — ranked search
  (exact slug 1.0, name 0.6, description 0.3); `p_tag` is a real filter
  (`tags @> array[tag]`), ILIKE wildcards escaped, limit capped at 500.

## RLS

Row Level Security is enabled on all tables with permissive `allow_all` policies
(for all commands, `using (true) with check (true)`). This is intentional: the
deployment is single-tenant/self-hosted with no untrusted DB users; gateway access
goes through the service role / SECURITY DEFINER functions. Migration 003 also
revokes all privileges from `anon`/`authenticated` — do NOT add `skills` to
PostgREST-exposed schemas.

The sync write path (`SupabaseSkillStore`) uses direct DML via `execute_sql`,
which runs as the postgres/owner role — it does not go through the RPC
functions and does not need extra GRANTs.

## Re-applying

All files are idempotent (IF NOT EXISTS / CREATE OR REPLACE / drop-if-exists
policies / add-column-if-not-exists). Apply in order:

```sh
for f in db/skills/00*.sql; do
  docker exec -i supabase-db psql -U supabase_admin -d postgres \
    -v ON_ERROR_STOP=1 -f - < "$f"
done
```

## Future options

Skill bodies currently live in `skill_versions.content`. Migrating large bodies to
Supabase Storage (bucket + object references) is a possible future optimization.
