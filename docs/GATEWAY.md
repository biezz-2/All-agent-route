# OmniGate — Gateway MCP Aktif (pasca-keputusan revitalize)

Status: **BERFUNGSI end-to-end** (diverifikasi live 2026-11-15).
`KEPUTUSAN_OMNIGATE` berubah dari `BELUM_DIPUTUSKAN` → gateway diaktifkan
untuk klien non-Hermes dan Hermes sendiri.

## Arsitektur

```
Klien MCP (Hermes/Claude/dll)
  └─ stdio → src/index.ts (7 meta-tools: search_tools, describe_tool,
             invoke_read, invoke_write, invoke_destructive, read_artifact,
             manage_server [ADMIN-only])
       ├─ GatewayCore: tier gate, hash pinning, rug-pull, audit, output governor
       ├─ UpstreamConnector × N → server MCP upstream (stdio/http)
       └─ SkillRegistry → 114 SKILL.md sebagai tool tier-0
```

## Sumber upstream

1. `~/.hermes/config.yaml` → `mcp_servers` (read-only). Hanya `enabled != false`.
   Entry `omnigate` (pointer ke gateway sendiri) otomatis di-skip — mencegah
   rekursi spawn.
2. `omnigate.servers.yaml` (opsional, cwd) — tambah/override; `autoApprove: false`
   untuk mewajibkan approval manual.
3. `~/.omnigate/servers.yaml` (opsional) — **sumber kanonik daemon**. Karena klien
   (Hermes dll) men-disable upstream langsung agar tidak spawn duplikat, definisi
   upstream untuk gateway disimpan di sini (mode 0600, tidak di-commit). Entry di
   file ini menang atas id yang sama di sumber lain. Field opsional:
   `requestTimeoutMs` (default stdio 120s / http 60s), `autoApprove`, `defaultTier`.
   Entry `enabled:false` di file ini berfungsi sebagai **tombstone** — menghapus
   config id yang sama dari sumber Hermes saat load (disable persisten).

## Manajemen runtime upstream

`manage_server` (meta-tool, ADMIN-only) dan `/admin/servers*` (HTTP, ADMIN)
menyediakan CRUD live: add/update/remove/enable/disable/history/rollback.
Mutasi menulis `~/.omnigate/servers.yaml` secara atomik + snapshot ke
`~/.omnigate/server-history/` (bisa di-rollback). Disable/remove server
non-managed (asal Hermes) tetap persisten via tombstone; enable me-rebuild
connector dari baris DB `servers`. Perubahan langsung sinkron: connector
diconnect/connect live, `gateway.reloadIndex()` memperbarui retrieval.

## Ketahanan upstream

- Koneksi upstream berjalan di background; server gagal → `DEGRADED` (diblokir
  gate), daemon tetap melayani klien.
- Satu retry pass setelah sync awal, lalu **reaper tiap 5 menit** mencoba ulang
  upstream DEGRADED (maks 2 concurrent) sampai pulih.
- Timeout per-request MCP (initialize/listTools/callTool) diatur per upstream:
  default stdio 120s (uvx/npx cold start), http 60s; connect race stdio 300s.

## Autentikasi upstream

- **OAuth** (`auth: oauth`): OmniGate me-*reuse* token Hermes dari
  `~/.hermes/mcp-tokens/<key>.json`. Access token kedaluwarsa → refresh_token
  grant ke `token_endpoint` (meta.json), hasil ditulis atomik kembali.
  Lock `*.refresh.lock` Hermes dihormati. Token TIDAK pernah di-print.
- **`${VAR}`** di url/headers/args/command di-expand dari `~/.hermes/.env`
  lalu `process.env` (process.env menang).
- **Header statis** di config tetap menang atas token injeksi.

Hermes sendiri kini juga memakai OmniGate: entry `omnigate` ditambahkan ke
`~/.hermes/config.yaml` (backup: `config.yaml.bak-pre-omnigate`). Hermes melihat
hanya 7 meta-tools, bukan ~300 schema — pengurangan konteks sesuai tujuan gateway.

## Status live terakhir

- 19 upstream **semuanya ACTIVE** termasuk supabase & ouroboros (uvx cold start
  tertangani timeout stdio 120s + reaper), + local-skills. Self-entry `omnigate`
  DISABLED by design.
- ~594 tools terdaftar (266 tier-0 / 283 tier-1 / 45 tier-2) + 114 skills.
- Satu-satunya gagal: `ouroboros` (uvx spawn timeout 30s — bisa jadi cold start
  dependency; row sempat ACTIVE via reconnect background).
- Verifikasi: `invoke_read searxng::searxng_instance_info` dan
  `search_tools figma` mengembalikan data nyata lewat full path gateway.

## Menjalankan

```bash
npm install && npm run build
npm start          # stdio MCP server (satu instance per klien)
npm run dev        # watch mode
```

### Mode HTTP daemon (production, PM2)

```bash
OMNIGATE_TRANSPORT=http OMNIGATE_PORT=8640 node dist/index.js
# atau via PM2:
pm2 start ecosystem.config.cjs && pm2 save
```

- Endpoint: `http://127.0.0.1:8640/mcp` (Streamable HTTP) + `/sse` legacy.
- Auth: `Authorization: Bearer <token>` — token di `~/.omnigate/http-tokens.json`
  (mode 0600): `agent` (permission AGENT, untuk /mcp) dan `admin` (ADMIN,
  untuk /admin/*). Hash disimpan di `client_tokens`.
- Satu daemon melayani SEMUA klien & sesi — upstream connectors dishare,
  jauh lebih hemat resource daripada stdio-per-klien.
- Admin API: `GET /admin/servers`, `GET /admin/tools`,
  `POST /admin/tools/:id/approve|reject`, `POST /admin/servers/:id/enable|disable`.

### Streamable HTTPS untuk cloud/team

Untuk VPS/cloud, akses tim, atau client web/mobile, jalankan daemon dengan TLS
direct dan bind eksplisit:

```bash
OMNIGATE_TRANSPORT=http \
OMNIGATE_HOST=0.0.0.0 \
OMNIGATE_PORT=8640 \
OMNIGATE_PUBLIC_URL=https://mcp.example.com \
OMNIGATE_TLS_CERT=/etc/omnigate/fullchain.pem \
OMNIGATE_TLS_KEY=/etc/omnigate/privkey.pem \
node dist/index.js
```

- `OMNIGATE_HOST` default tetap `127.0.0.1`; set `0.0.0.0` hanya saat memang
  akan diekspos.
- `OMNIGATE_PUBLIC_URL` adalah origin publik (`https://host[:port]`). Host dan
  Origin header yang cocok otomatis diizinkan; loopback tetap diizinkan untuk
  health check lokal.
- Tambahan allowlist exact-match: `OMNIGATE_ALLOWED_HOSTS=api.example.com,mcp.example.com`
  dan `OMNIGATE_ALLOWED_ORIGINS=https://app.example.com,https://admin.example.com`.
- TLS opsional lain: `OMNIGATE_TLS_CA`, `OMNIGATE_TLS_PASSPHRASE`.
- Bila TLS diterminasi di reverse proxy (Caddy/nginx), biarkan `tls` kosong,
  tetap set `OMNIGATE_PUBLIC_URL=https://mcp.example.com`, dan pastikan proxy
  meneruskan `Host` asli (`proxy_set_header Host $host;` untuk nginx).
- Endpoint MCP jadi `https://mcp.example.com/mcp`; auth Bearer tetap wajib.

DB: `~/.omnigate/omnigate.db` (WAL, schema v5). Artifact besar di
`~/.omnigate/artifacts/` (metadata + `expires_at` di tabel `artifacts`,
TTL 24 jam, sweeper tiap jam). Log PM2: `~/.omnigate/pm2-*.log`.

## Batasan jujur

- `invoke_destructive` tetap deny-by-default (belum ada konfirmasi host).
- OAuth reuse token Hermes — bila refresh_token ikut kedaluwarsa/dirotasi,
  server kembali DEGRADED sampai Hermes re-auth (jalankan flow OAuth di Hermes).
- Token upstream dishare dengan Hermes; rotasi refresh_token dilakukan
  write-back atomik, tapi concurrent refresh sangat rapat tetap berisiko
  (dim mitigasi lock-file 30s).
- Skills diekspos sebagai tool yang mengembalikan konten SKILL.md (bukan
  eksekusi skill) — klien memuat instruksi lalu berjalan sendiri.
- Resource: daemon ~150MB RSS; tiap upstream stdio server menambah ~50–100MB
  (total tree ~1GB untuk 19 upstream). HTTP mode share satu set untuk semua
  klien — stdio mode spawn ulang per klien.
- Session Streamable HTTP & SSE punya lifecycle: `onsessionclosed` cleanup,
  idle reaper 30 menit, cap 100 session per transport, dan cleanup total saat
  shutdown. `manage_server` ADMIN-only (AGENT tidak melihatnya di `tools/list`
  dan call langsung ditolak + teraudit `DENIED_PERMISSION`). Audit mencatat
  `client_id`/`session_id` klien riil — bukan lagi selalu `system`.

## Skills catalog (Supabase)

Skills kini punya katalog canonical di Supabase (schema `skills`,
versioning penuh per `SKILL.md`) — `registerSkills` menyajikan skill tools
dari DB sebagai `supabase-skills::*` (tier-0), fallback filesystem
`local-skills::*` bila Supabase down; fetch katalog gagal tidak men-disable
tool yang ada, dan recovery supabase (reaper) auto-refresh katalog + sync.
Migrasi di `db/skills/` (wajib s/d `003_sync_hardening.sql`), sync manual:
`node dist/index.js --sync-skills` (exit 1 bila ada gagal). Detail:
`docs/SKILLS_SUPABASE.md`.
