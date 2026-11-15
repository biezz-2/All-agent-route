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
  Supabase, fallback ke filesystem lokal bila Supabase down.

## Skema & fungsi (schema `skills`)

| Objek | Isi |
|---|---|
| `skills.skill_categories` | Kategori skill (nama, deskripsi, slug). |
| `skills.skills` | `slug` (unique), `name`, `description`, `category_id`, `source`, `version`, `content_hash` (sha256), `frontmatter` jsonb, `tags text[]`. |
| `skills.skill_versions` | Konten teks per versi + hash — history lengkap. |

Fungsi SQL:

```sql
skills.list_skills()                          -- daftar katalog
skills.get_skill_content(slug)                -- konten versi aktif
skills.search_skills(query, category, tag, source, limit)  -- full-text filter
```

RLS **enabled** dengan policy allow-all — single-tenant self-hosted, aman
dialihkan lewat app layer; jangan expose PostgREST publik tanpa auth.

## Apply migrasi

Migrasi ada di `db/skills/00X.sql`. Terapkan ke container `supabase-db`
(postgres, docker):

```bash
docker exec -i supabase-db psql \
  "postgresql://supabase_admin@localhost/postgres" -f - < db/skills/001.sql
# ulangi per file migrasi, urut 001, 002, ...
```

## Sync manual

```bash
cd ~/Documents/Project/coding/All-Agent-Route
npm run build
node dist/index.js --sync-skills
```

Syarat: upstream MCP **`supabase` harus ACTIVE** — via PM2 daemon
(`OMNIGATE_TRANSPORT=http` + `pm2 start ecosystem.config.cjs`) atau stdio
instance yang sama-sama resolve connector-nya. Sync **otomatis** juga jalan
sekali setelah upstream connect selesai di mode daemon.

Yang dilakukan sync (`src/skills/supabaseSync.ts`): scan `~/.hermes/skills`,
`~/.claude/skills`, `~/.agents/skills` → hitung sha256 `content_hash` →
derivasi slug/source/kategori/tags → upsert row berversi.

## Query

Lewat psql langsung:

```bash
docker exec -i supabase-db psql \
  "postgresql://supabase_admin@localhost/postgres" \
  -c "select * from skills.search_skills('whatsapp', null, null, null, 10)"
```

Atau via MCP tool `supabase::execute_sql` — **catatan tier-2**: hanya untuk
role admin/approved, tidak tersedia untuk agent biasa. Jalur internal
`supabaseStore.ts` memanggil `execute_sql` lewat connector internal OmniGate
(bypass tier gate, tetap diaudit) — itu jalur yang dipakai modul sync/serve.

## Serving & cache

- `registerSkills` (registry.ts): resolve skill tools dari katalog Supabase
  bila reachable (**canonical**); bila koneksi gagal → fallback baca
  filesystem lokal (perilaku lama).
- Cache: konten skill di-resolve per request dari DB via `get_skill_content`;
  tidak ada TTL in-memory khusus — Supabase adalah single source of truth,
  sinkronisasi versi terjadi saat sync dijalankan.

## Operasional

- **Dedup by content_hash**: file tidak berubah → `content_hash` sama →
  TIDAK ada row `skill_versions` baru; hanya update metadata bila perlu.
- **change_note**: tiap versi baru mencatat catatan perubahan (dari diff/commit
  bila tersedia) untuk audit mundur.
- **Rollback manual** (SQL, tanpa restore):

  ```sql
  update skills.skills set version = <n-1> where slug = '...';
  -- versi target harus ada di skills.skill_versions
  ```

- **Storage bucket**: dipertimbangkan HANYA bila ada skill dengan file besar
  (binary/asset > beberapa MB) — teks SKILL.md tetap di DB.

## Keamanan

- RLS allow-all adalah keputusan **single-tenant self-hosted** — DB tidak
  diekspos publik; jangan aktifkan anon key / PostgREST di internet.
- `execute_sql` via internal connector **bypass tier gate hanya untuk modul
  sync** (`supabaseStore.ts`) — ini jalur trusted internal, tetap tercatat di
  audit. Path publik `invoke_*` TIDAK mendapat bypass ini.
- Credentials (supabase_admin password, service key) disimpan di
  `~/.omnigate/` atau env — **tidak pernah di-commit**; rotasi via
  `SECRETS.md` procedure.
