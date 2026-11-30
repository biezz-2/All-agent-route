-- Skills catalog RPC functions (used by OmniGate gateway)

-- Latest version content for a slug (used by gateway serving path)
create or replace function skills.get_skill_content(p_slug text)
returns table(version integer, content_hash text, content text, frontmatter jsonb)
language sql stable security definer set search_path = skills, public as $$
  select v.version, v.content_hash, v.content, v.frontmatter
  from skills.skills s
  join skills.skill_versions v on v.skill_id = s.id and v.version = s.version
  where s.slug = p_slug
  limit 1
$$;

-- Full catalog row incl. category slug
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
  order by s.slug
$$;

-- Search: exact slug=1.0, name substring=0.6, description substring=0.3, tag exact=0.5 (max wins, >0 only)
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
  select s.slug, s.name, s.description, s.source, s.version,
         c.slug, s.tags, s.content_hash,
         greatest(
           case when p_query is not null and s.slug = lower(p_query) then 1.0 else 0 end,
           case when p_query is not null and s.name ilike '%'||p_query||'%' then 0.6 else 0 end,
           case when p_query is not null and coalesce(s.description,'') ilike '%'||p_query||'%' then 0.3 else 0 end,
           case when p_tag is not null and p_tag = any(s.tags) then 0.5 else 0 end
         )::real as rank
  from skills.skills s
  left join skills.skill_categories c on c.id = s.category_id
  where (p_category is null or c.slug = p_category)
    and (p_source is null or s.source = p_source)
    and (p_query is null or s.slug ilike '%'||p_query||'%' or s.name ilike '%'||p_query||'%' or coalesce(s.description,'') ilike '%'||p_query||'%')
  order by rank desc, s.slug
  limit greatest(p_limit, 1)
$$;
