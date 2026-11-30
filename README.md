# OmniGate

Gateway MCP lokal yang mem-proxy beberapa upstream MCP server di balik facade
meta-tool yang kecil, dengan tiered authorization, proteksi rug-pull schema,
output governor, audit log, OAuth 2.0 Authorization Server, dashboard admin SPA,
built-in server-ops tools, transport stdio + HTTP, Tier-2 human approval flow,
client grants, dan pipeline CI/CD + backup DB.

## Mode operasional

- **stdio** (default): `npm start` — satu instance per klien MCP lokal.
  Diperlakukan trusted/admin.
- **HTTP daemon**: `OMNIGATE_TRANSPORT=http npm start` (atau `--http`) —
  Fastify di `127.0.0.1:8640` (default), endpoint `/mcp` (Streamable HTTP),
  `/sse` + `/sse/messages` (legacy), `/health`, `/admin/*`, OAuth 2.0
  (`/authorize`, `/token`, `/.well-known/*`), dan Dashboard SPA (`/`, `/login`,
  `/dashboard/api/*`).
  Auth `Bearer` token (SHA-256 di `client_tokens`), permission `AGENT`/`ADMIN`.
  Token disimpan di `~/.omnigate/http-tokens.json` (mode 0600).
  Untuk deployment publik: set `OMNIGATE_HOST`, `OMNIGATE_ALLOWED_HOSTS`,
  `OMNIGATE_ALLOWED_ORIGINS`, `OMNIGATE_PUBLIC_URL`, dan opsional TLS via
  `OMNIGATE_TLS_CERT`/`OMNIGATE_TLS_KEY`/`OMNIGATE_TLS_CA`.
  Rate limiter in-memory (default 30 req/menit/IP) menjaga `/register`,
  `/authorize`, `/token`, dan `/login` → `429` saat banjir.

## OAuth 2.0 Authorization Server

- Endpoint: `/.well-known/oauth-authorization-server`,
  `/.well-known/oauth-protected-resource[/mcp]` (RFC 9728), `POST /register`,
  `GET|POST /authorize`, `POST /token` (authorization_code + PKCE S256 wajib,
  client_credentials, refresh_token).
- **Dynamic Client Registration default OFF** — aktif hanya dengan
  `OMNIGATE_OAUTH_DCR=true`; opsional `OMNIGATE_OAUTH_DCR_TOKEN` mewajibkan
  bearer token (atau sesi admin dashboard).
- **Admin consent**: `/authorize` mengharuskan login dashboard admin
  (`ogn_dash`); consent page menerbitkan CSRF token sekali pakai (TTL 5 m)
  sebelum `oac_` code diterbitkan.
- `redirect_uri` `http:` non-loopback ditolak; static client env
  (`OMNIGATE_OAUTH_CLIENTS`) dapat dibatasi prefix via
  `OMNIGATE_OAUTH_STATIC_REDIRECT_PREFIXES`.

## Dashboard admin

- `GET /` menyajikan SPA dashboard (Blocks Kinetic UI) setelah login;
  `POST /login` memverifikasi token admin (`client_tokens` permission ADMIN)
  dan mengeluarkan cookie `ogn_dash` HttpOnly (persist di
  `dashboard_sessions`, schema v7 — survive restart PM2).
- API JSON `/dashboard/api/{overview,upstreams,system,tools,audit,oauth-clients}`.

## Server ops bawaan (`server-ops`)

- Tool manajemen host in-process: `system_info`, `exec_command`, `pm2_*`,
  `docker_*`, `file_*`, `service_status` — dibatasi allowed roots
  (`OMNIGATE_OPS_ROOTS`, default `$HOME`+`/tmp`), blocklist perintah
  (`OMNIGATE_OPS_BLOCKLIST`), dan audit JSONL + `audit_logs`.
- **Fail-closed**: tool mutasi (tier 1) wajib `ADMIN` kecuali
  `OMNIGATE_OPS_REQUIRE_ADMIN=false|0|no`.

## Meta-tools (7)

`search_tools`, `describe_tool`, `invoke_read`, `invoke_write`,
`invoke_destructive` (deny-by-default), `read_artifact`, dan `manage_server`
(**ADMIN-only** — disembunyikan dari `tools/list` untuk client non-ADMIN).

## Upstream & runtime management

- Sumber config: `~/.hermes/config.yaml` (`mcp_servers`) + `omnigate.servers.yaml`
  (cwd) + `~/.omnigate/servers.yaml` (kanonik; entry `enabled:false` di sini
  berfungsi sebagai tombstone yang menimpa config sumber lain).
- Runtime CRUD via `manage_server` (meta-tool) atau `/admin/servers*`
  (HTTP, ADMIN): add/update/remove/enable/disable/history/rollback.
  Perubahan dipersist ke `servers.yaml` (atomik, 0600) + snapshot history di
  `~/.omnigate/server-history/` untuk rollback.
- Schema upstream di-pin via canonical hash; perubahan -> `LOCKED_PENDING_REVIEW`.
- Connect upstream: bounded concurrency (4), timeout per transport, retry pass,
  degraded reaper tiap 5 menit.

## Artefak & audit

- Output >12.000 char dipotong + disimpan sebagai artefak (`~/.omnigate/artifacts/`,
  `chmod 700/600`, TTL 24 jam). Metadata artefak dicatat ke tabel `artifacts`
  (`expires_at`); `readArtifact` menolak artefak kedaluwarsa; sweeper berjalan
  tiap jam + saat `cleanExpiredArtifacts()` dipanggil.
- `audit_logs` mencatat `client_id` + `session_id` klien terautentikasi,
  `args_hash` + `masked_args_json` (secret di-mask), status termasuk
  `DENIED_PERMISSION` untuk penolakan admin. Kegagalan persistensi audit
  dihitung (`getAuditFailureCount`) dan dilaporkan ke stderr — tidak pernah
  menjatuhkan eksekusi tool.

## Credential & secrets

- Kredensial **tidak pernah** disimpan di SQLite. Sumber rahasia resmi:
  environment variables, `~/.hermes/.env` (basis ekspansi `${VAR}` config
  upstream), dan `~/.omnigate/secrets.env` (chmod 600, loader P1-3).
- Token OAuth disimpan di `~/.hermes/mcp-tokens` (di luar DB); `servers.yaml`
  mode 0600.

## Tier-2 approval & client grants (Wave-1)

- **Human approval flow (P2-1):** pemanggilan `invoke_destructive` dapat
  masuk antrean approval manusia — persist di tabel `pending_approvals`
  (schema v8) dengan endpoint HTTP untuk submit/approve/deny (detail
  method/endpoint mengikuti implementasi track terkait).
- **Client grants (P2-2):** tabel `client_grants` (schema v8) + endpoint
  HTTP untuk grant/scope per-klien.

## CI/CD & backup

- `.github/workflows/ci.yml`: job `verify` (npm ci → `tsc --noEmit` →
  `npm test` → gitleaks → `npm audit --omit=dev --audit-level=high` → build)
  lalu job `deploy` pada runner self-hosted `[biezz-4]`, **hanya** push ke
  `main`/`master`.
- `scripts/deploy.sh`: backup DB → backup `dist/` → `npm run build` →
  `pm2 restart ecosystem.config.cjs --update-env` → smoke test
  (`GET /health`=200, `POST /mcp` tanpa token=401+`WWW-Authenticate`,
  `POST /register`=403, `Host` asing=403). Gagal → restore `dist/` + restart
  ulang, exit 1. Base URL via `OMNIGATE_DEPLOY_BASE_URL` (default
  `http://127.0.0.1:${OMNIGATE_PORT:-8640}`).
- `scripts/backup-db.sh`: `sqlite3 .backup` (fallback better-sqlite3) +
  `PRAGMA integrity_check` + retensi 14 hari di
  `~/.omnigate/backups/`. Path DB: `$OMNIGATE_DB` → `$OMNIGATE_DB_PATH` →
  `~/.omnigate/omnigate.db`.

## Pengembangan

```bash
npm install
npm run build     # tsc -> dist/
npm test          # node:test via tsx (tests/**/*.test.ts)
npm run dev       # tsx watch
```

Lihat `docs/GATEWAY.md` untuk arsitektur detail, `STATUS.md` untuk status
komponen vs spesifikasi, dan `docs/FR_DISPOSITION.md` untuk disposisi
requirement (Sprint 0: NO-GO untuk Hermes native; gateway ditujukan untuk
klien non-Hermes / full-schema).

## Batasan yang diketahui

- Retrieval masih **lexical-only** (MiniSearch/BM25); `src/retrieval/semantic.ts`
  berisi utilitas RRF/embedding + stub ONNX yang belum di-wire ke engine.
- `invoke_destructive` tetap deny-by-default; Tier-2 human approval flow
  (P2-1, schema v8 `pending_approvals`) menjadi jalur konfirmasi resminya.
- Pinned tools: skema DB ada, daftar isi/override anotasi belum diimplementasi.
- Deploy publik wajib loopback-origin/host allowlist + TLS termination yang benar.
