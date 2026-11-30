# OmniGate — Skills Catalog (Supabase)

Status: **katalog skill canonical di Supabase self-hosted**, di atas data
lokal `SKILL.md`. Detail desain: lihat kontrak Sprint skills; file ini adalah
dokumentasi operasional.

## Tujuan

- Skills menjadi **canonical** di Supabase, terorganisir: kategori, tags,
  source (`hermes|claude|agents|upload`), dan **versioning penuh**.
- Konten tiap versi skill disimpan sebagai teks di DB (`skill_versions`),
  BUKAN di Storage bucket — queryable langsung via SQL.
- AI bisa menjelajah katalog lewat `skills.search_skills()` di DB, atau
  lewat gateway: `registerSkills` menyajikan skill tools dari katalog
  Supabase sebagai `supabase-skills::<nama>` (tier-0, read-only), fallback ke
  filesystem lokal (`local-skills::*`) bila Supabase down.

## Skema & fungsi (schema `skills`)

| Objek | Isi |
|---|---|
| `skills.skill_categories` | Kategori skill (nama, deskripsi, slug). |
| `skills.skills` | `slug` (unique), `name`, `description`, `category_id`, `source`, `version`, `content_hash` (sha256), `frontmatter` jsonb, `tags text[]`, `deleted_at` (soft-delete). |
| `skills.skill_versions` | Konten teks per versi + hash — history lengkap. |

Fungsi SQL (semua memfilter `deleted_at IS NULL`):

```sql
skills.list_skills()                          -- daftar katalog aktif
skills.get_skill_content(slug)                -- konten versi aktif
skills.search_skills(query, category, tag, source, limit)  -- ranked search
```

`search_skills`: `p_tag` adalah **filter** (`tags @> array[tag]`), bukan sekadar
boost; `p_query` di-escape wildcard ILIKE; limit di-cap 500.

RLS **enabled** dengan policy allow-all — single-tenant self-hosted; schema
`skills` tidak diekspos via PostgREST dan privilege `anon`/`authenticated`
dicabut (003). Akses gateway tetap via `execute_sql` (role postgres/owner).

## Apply migrasi

Migrasi ada di `db/skills/00X_*.sql` — terapkan urut ke container `supabase-db`:

```bash
for f in db/skills/00*.sql; do
  docker exec -i supabase-db psql -U supabase_admin -d postgres \
    -v ON_ERROR_STOP=1 -f - < "$f"
done
```

| File | Isi |
|---|---|
| `001_schema.sql` | Schema + tabel + RLS allow-all. |
| `002_functions.sql` | `list_skills` / `get_skill_content` / `search_skills`. |
| `003_sync_hardening.sql` | `deleted_at` soft-delete, check `version>=1`, filter deleted di functions, `p_tag` filter, cap limit, REVOKE anon/authenticated. **Wajib** untuk sync versi sekarang. |

## Sync manual

```bash
cd ~/Documents/Project/coding/All-Agent-Route
npm run build
node dist/index.js --sync-skills
```

Syarat: upstream MCP **`supabase` harus bisa connect** — one-shot mode hanya
connect connector `supabase` (bukan semua upstream). Exit code **0 = sukses
penuh, 1 = ada skill gagal / aborted / supabase tak terjangkau** — aman untuk
CI/cron.

Sync **otomatis** jalan fire-and-forget setelah upstream connect selesai — di
mode HTTP **dan** stdio. Bila supabase baru pulih lewat degraded reaper
(5 menit), katalog + tool `supabase-skills::*` otomatis di-refresh dan sync
diulang — tidak perlu restart PM2.

Yang dilakukan sync (`src/skills/supabaseSync.ts`): scan `~/.hermes/skills`,
`~/.claude/skills`, `~/.agents/skills` → slug anti-tumbukan
(`assignSkillSlugs`, sufiks hash6 bila slugify bertabrakan) → sha256
`content_hash` → upsert **atomik** (satu statement CTE: `INSERT .. ON CONFLICT
(slug) DO UPDATE` + `INSERT skill_versions ON CONFLICT DO NOTHING`) →
soft-delete (`deleted_at`) untuk baris non-`upload` yang filenya hilang.

Guard: konten >512KB ditolak; >8 kegagalan beruntun → sync aborted; source
yang tidak punya satupun skill ter-scan tidak ikut ter-prune.

## Query

Lewat psql langsung:

```bash
docker exec -i supabase-db psql -U supabase_admin -d postgres \
  -c "select * from skills.search_skills('whatsapp', null, null, null, 10)"
```

Atau via MCP tool `supabase::execute_sql` — **tier-2** (butuh
`invoke_destructive`/admin; agent biasa tidak menjangkaunya). Jalur internal
`supabaseStore.ts` memanggil `execute_sql` lewat connector internal OmniGate
(bypass tier gate **namun tetap diaudit** — tiap query tercatat di
`audit_logs` sebagai `supabase::execute_sql` berstatus SUCCESS/ERROR dengan
`sha256`+`bytes`, tanpa konten) — itu jalur yang dipakai modul sync/serve.

## Serving & cache

- `registerSkills` (registry.ts): resolve skill tools dari katalog Supabase
  bila reachable (**canonical**, server `supabase-skills`); skill lokal yang
  slug-nya ada di katalog disuppress (Supabase yang melayani); fetch katalog
  **gagal** → fallback filesystem lokal **dan tool supabase-skills yang sudah
  ada TIDAK di-disable** (error ≠ penghapusan).
- Tool stale di-disable via `disableStale`; tool yang kembali lagi dengan
  definisi sama **direvive otomatis** (`reviveDisabled` di registerTool).
- Cache executor: konten di-resolve per request dari DB dengan **TTL 15
  menit** — update via sync terlihat tanpa restart.

## Operasional

- **Dedup by content_hash**: file tidak berubah → skip; hash beda → versi+1.
- **change_note**: tiap versi baru mencatat `fs-sync:<source>`.
- **Rollback manual** (SQL, tanpa restore):

  ```sql
  update skills.skills set version = <n-1>, deleted_at = null where slug = '...';
  -- versi target harus ada di skills.skill_versions
  ```

- **Un-delete**: `update skills.skills set deleted_at = null where slug='...'`
  lalu sync akan me-resurrect normal.
- **Storage bucket**: dipertimbangkan HANYA bila ada skill dengan file besar
  (binary/asset > beberapa MB) — teks SKILL.md tetap di DB.

## Keamanan

- RLS allow-all adalah keputusan **single-tenant self-hosted** — DB tidak
  diekspos publik; schema `skills` tidak masuk `db-schemas` PostgREST dan
  privilege `anon`/`authenticated` dicabut (003).
- `execute_sql` via internal connector **bypass tier gate hanya untuk modul
  sync** (`supabaseStore.ts`) — jalur trusted internal, tetap tercatat di
  `audit_logs` (sha256+bytes per query). Path publik `invoke_*` TIDAK mendapat
  bypass ini; `supabase::execute_sql` sendiri tier-2.
- Konten SKILL.md apa adanya masuk katalog dan disajikan ke agent — skill
  adalah prompt; pasang hanya skill tepercaya (prompt-injection surface).
- Credentials (supabase_admin password, service key) disimpan di
  `~/.omnigate/` atau env — **tidak pernah di-commit**; rotasi via
  `SECRETS.md` procedure.
