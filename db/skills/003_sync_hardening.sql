-- 003_sync_hardening.sql — hardening untuk sync OmniGate <-> skills catalog
--
-- 1. Soft-delete: file SKILL.md yang dihapus -> deleted_at (bukan DELETE,
--    history skill_versions tetap utuh).
-- 2. Version positif: check constraint version >= 1.
-- 3. Functions: filter deleted_at IS NULL; search_skills — p_tag jadi filter
--    nyata (@>), escape wildcard ILIKE, cap limit 500.
-- 4. Defense-in-depth: cabut privilege anon/authenticated (schema tidak
--    diekspos via PostgREST; execute_sql berjalan sebagai postgres).

alter table skills.skills
  add column if not exists deleted_at timestamptz;

alter table skills.skills drop constraint if exists skills_version_positive;
alter table skills.skills
  add constraint skills_version_positive check (version >= 1);

alter table skills.skill_versions drop constraint if exists skill_versions_version_positive;
alter table skills.skill_versions
  add constraint skill_versions_version_positive check (version >= 1);

create index if not exists skills_deleted_idx
  on skills.skills(deleted_at) where deleted_at is not null;

-- Latest version content for a slug (used by gateway serving path)
create or replace function skills.get_skill_content(p_slug text)
returns table(version integer, content_hash text, content text, frontmatter jsonb)
language sql stable security definer set search_path = skills, public as $$
  select v.version, v.content_hash, v.content, v.frontmatter
  from skills.skills s
  join skills.skill_versions v on v.skill_id = s.id and v.version = s.version
  where s.slug = p_slug
    and s.deleted_at is null
  limit 1
$$;

-- Full catalog row incl. category slug (baris soft-deleted tidak ikut)
create or replace function skills.list_skills()
returns table(
  slug text, name text, description text, source text, version integer,
  category_slug text, tags text[], content_hash text, updated_at timestamptz
)
language sql stable security definer set search_path = skills, public as $$
  select s.slug, s.name, s.description, s.source, s.version,
         c.slug, s.tags, s.content_hash, s.updated_at
  from skills.skills s
  left join skills.skill_categories c on c.id = s.category_id
  where s.deleted_at is null
  order by s.slug
$$;

-- Search: exact slug=1.0, name substring=0.6, description substring=0.3.
-- p_query di-escape wildcard ILIKE; p_tag adalah FILTER (tags @> array[tag]);
-- limit di-cap 500.
create or replace function skills.search_skills(
  p_query text default null,
  p_category text default null,
  p_tag text default null,
  p_source text default null,
  p_limit integer default 20
)
returns table(
  slug text, name text, description text, source text, version integer,
  category_slug text, tags text[], content_hash text, rank real
)
language sql stable security definer set search_path = skills, public as $$
  with q as (
    select
      replace(replace(replace(coalesce(p_query, ''), '\', '\\'), '%', '\%'), '_', '\_') as pat
  )
  select s.slug, s.name, s.description, s.source, s.version,
         c.slug, s.tags, s.content_hash,
         greatest(
           case when p_query is not null and s.slug = lower(p_query) then 1.0 else 0 end,
           case when p_query is not null and s.name ilike '%'||q.pat||'%' escape '\' then 0.6 else 0 end,
           case when p_query is not null and coalesce(s.description,'') ilike '%'||q.pat||'%' escape '\' then 0.3 else 0 end
         )::real as rank
  from skills.skills s
  cross join q
  left join skills.skill_categories c on c.id = s.category_id
  where s.deleted_at is null
    and (p_category is null or c.slug = p_category)
    and (p_source is null or s.source = p_source)
    and (p_tag is null or s.tags @> array[p_tag])
    and (p_query is null or s.slug ilike '%'||q.pat||'%' escape '\'
         or s.name ilike '%'||q.pat||'%' escape '\'
         or coalesce(s.description,'') ilike '%'||q.pat||'%' escape '\')
  order by rank desc, s.slug
  limit least(greatest(coalesce(p_limit, 20), 1), 500)
$$;

-- Defense-in-depth: schema skills tidak boleh diakses role publik.
-- Akses gateway tetap via execute_sql (role postgres / owner).
revoke all on schema skills from anon, authenticated;
revoke all on all tables in schema skills from anon, authenticated;
revoke all on all sequences in schema skills from anon, authenticated;
revoke all on all functions in schema skills from anon, authenticated;
