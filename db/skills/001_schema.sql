-- Skills catalog schema (single-tenant self-hosted Supabase)

create schema if not exists skills;

create table if not exists skills.skill_categories (
  id uuid primary key default gen_random_uuid(),
  slug text not null unique,
  name text not null,
  description text,
  created_at timestamptz not null default now()
);

create table if not exists skills.skills (
  id uuid primary key default gen_random_uuid(),
  slug text not null unique,
  name text not null,
  description text,
  category_id uuid references skills.skill_categories(id) on delete set null,
  source text not null check (source in ('hermes','claude','agents','upload')),
  version integer not null default 1,
  content_hash text not null,
  frontmatter jsonb not null default '{}'::jsonb,
  tags text[] not null default '{}',
  created_at timestamptz not null default now(),
  updated_at timestamptz not null default now()
);

create table if not exists skills.skill_versions (
  id bigint generated always as identity primary key,
  skill_id uuid not null references skills.skills(id) on delete cascade,
  version integer not null,
  content_hash text not null,
  content text not null,
  frontmatter jsonb not null default '{}'::jsonb,
  change_note text,
  created_at timestamptz not null default now(),
  unique (skill_id, version)
);

create index if not exists skills_category_idx on skills.skills(category_id);
create index if not exists skills_source_idx on skills.skills(source);
create index if not exists skills_tags_idx on skills.skills using gin(tags);
create index if not exists skill_versions_hash_idx on skills.skill_versions(content_hash);

-- Row Level Security: enabled for defense-in-depth, but policies are
-- intentionally allow-all. This is a single-tenant self-hosted Supabase
-- deployment with no untrusted users; gateway access is via service role.
alter table skills.skill_categories enable row level security;
alter table skills.skills enable row level security;
alter table skills.skill_versions enable row level security;

drop policy if exists allow_all on skills.skill_categories;
create policy allow_all on skills.skill_categories
  for all using (true) with check (true);

drop policy if exists allow_all on skills.skills;
create policy allow_all on skills.skills
  for all using (true) with check (true);

drop policy if exists allow_all on skills.skill_versions;
create policy allow_all on skills.skill_versions
  for all using (true) with check (true);
