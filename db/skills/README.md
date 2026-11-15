# Skills Catalog Schema

Postgres schema (`skills`) backing the OmniGate skills catalog. Applied to the
self-hosted Supabase Postgres in the `supabase-db` docker container (db `postgres`).

## Tables

- `skills.skill_categories` — category taxonomy (slug, name, description).
- `skills.skills` — catalog entries: slug, source (`hermes|claude|agents|upload`),
  current `version`, `content_hash`, `frontmatter` (jsonb), `tags` (text[]).
- `skills.skill_versions` — immutable versioned content; `content` holds the full
  skill markdown. Unique `(skill_id, version)`. Cascade-deleted with the skill.

Indexes on `category_id`, `source`, GIN on `tags`, and `content_hash` on versions.

## Functions (RPC)

- `skills.get_skill_content(p_slug)` — latest version row for a slug (serving path).
- `skills.list_skills()` — full catalog with category slug.
- `skills.search_skills(query, category, tag, source, limit)` — ranked search
  (exact slug 1.0, name 0.6, description 0.3, tag 0.5).

## RLS

Row Level Security is enabled on all tables with permissive `allow_all` policies
(for all commands, `using (true) with check (true)`). This is intentional: the
deployment is single-tenant/self-hosted with no untrusted DB users; gateway access
goes through the service role / SECURITY DEFINER functions.

## Re-applying

Both files are idempotent (IF NOT EXISTS / CREATE OR REPLACE / drop-if-exists policies):

```sh
docker exec -i supabase-db psql "postgresql://supabase_admin@localhost/postgres" \
  -v ON_ERROR_STOP=1 -f - < db/skills/001_schema.sql
docker exec -i supabase-db psql "postgresql://supabase_admin@localhost/postgres" \
  -v ON_ERROR_STOP=1 -f - < db/skills/002_functions.sql
```

## Future options

Skill bodies currently live in `skill_versions.content`. Migrating large bodies to
Supabase Storage (bucket + object references) is a possible future optimization.
