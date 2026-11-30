# Status Komponen OmniGate

Rekonsiliasi implementasi aktual (`src/`) vs spesifikasi `docs/TECH_STACK_FINAL.md`,
diperbarui setelah patch keamanan P0-2 + docs-sync P1-1 (schema v7). Snapshot
audit sebelumnya (2026-11-15) sudah usang — HTTP transport, upstream connector,
dan server runtime saat itu masih skeleton, kini sudah implementasi penuh.
Sinkron terakhir mencakup: OAuth 2.0 Authorization Server + Dynamic Client
Registration (default OFF) + admin consent, Dashboard SPA admin, built-in
`server-ops` tools (fail-closed admin gate), dan rate limiter transport.

**Wave-1 (P0-2 lanjutan):** schema v8 — tabel `pending_approvals` +
`client_grants`; Tier-2 human approval flow untuk `invoke_destructive`
(P2-1) dan client grants (P2-2) diperkenalkan di level fitur (endpoint HTTP +
method approval ditambahkan track paralel). P1-2 menambah pipeline CI/CD
(`.github/workflows/ci.yml`: verify → deploy self-hosted), P1-3 loader
`secrets.env`, P1-4 observability + backup DB (`scripts/backup-db.sh`,
`scripts/deploy.sh`).

**Kebijakan OAuth admin-terbatas (2026-11-30):** klien OAuth yang
`redirect_uris`-nya mengarah ke Gemini/Google (`gemini.google.com` atau
`*.googleusercontent.com`) — atau `client_id`-nya terdaftar di env
`OMNIGATE_OAUTH_ADMIN_CLIENTS` (static client, mis. `ai-studio`) — mendapat
permission `ADMIN AGENT` saat baris `client_tokens` `oauth:*`-nya dibuat;
nilai tersimpan tetap source of truth. Agar tetap "admin terbatas": grant
`client_grants` `('*'->1, 'server-ops'->0)` membatasi eksekusi Tier-2 dan
mutasi server-ops, `checkClientGrant` kini most-specific-wins (exact >
prefix > wildcard), dan endpoint `/admin/grants` (mutasi) serta keputusan
`/admin/approvals/:id/*` menolak klien `oauth:*` (mencegah self-elevation /
self-approval).

Konteks produk tidak berubah: Sprint 0 menghasilkan vonis **NO-GO OmniGate untuk
Hermes** (`benchmarks/sprint0/SPRINT0_STATE.md` — retrieval native sudah
optimal). Gateway ini ditujukan untuk klien non-Hermes / full-schema; keputusan
lanjut/stop tetap domain manusia — lihat `docs/FR_DISPOSITION.md`.

| Komponen | Status | Keterangan |
| :--- | :--- | :--- |
| **Embedded SQLite WAL (`schema.ts`)** | Ada & Teruji | `better-sqlite3` + WAL + `synchronous=NORMAL` + FK ON; `SCHEMA_VERSION = 8`. Tabel: `client_tokens`, `servers`, `tools`, `skills`, `artifacts`, `audit_logs`, `oauth_clients`, `oauth_codes`, `oauth_tokens` (v6), `dashboard_sessions` (v7), `pending_approvals` + `client_grants` (v8, Wave-1). Migrasi bertahap via `PRAGMA user_version`. |
| **Canonical Hash RFC 8785 (`security.ts`)** | Ada & Teruji | `computeCanonicalToolHash` + `canonicalizeJson`; subset RFC 8785 (cukup untuk hash internal). |
| **Fail-Closed Tier Gate (`gateway.ts`)** | Ada & Teruji | `executeTool()` menolak tier mismatch, tier invalid (NaN/out-of-range), injeksi `::`; `invoke_destructive` deny-by-default. |
| **Output Governor (`output.ts`)** | Ada & Teruji | Truncation 12K char, JSON envelope valid, artifact `chmod 700/600`, path-traversal/symlink protection. **Baru:** metadata artefak kini dicatat ke tabel `artifacts` (`expires_at` = +24 jam) sehingga FK `audit_logs.artifact_id` valid; `readArtifact` menegakkan TTL; `cleanExpiredArtifacts()` dijadwalkan (sweeper 1 jam di `index.ts`). Env override `OMNIGATE_ARTIFACTS_DIR` tersedia untuk test. |
| **Meta-tools MCP Facade (`server.ts`)** | Ada (7 meta-tools) | `search_tools`, `describe_tool`, `invoke_read`, `invoke_write`, `invoke_destructive`, `read_artifact`, **`manage_server`** — ADMIN-only: disembunyikan dari `tools/list` untuk non-ADMIN dan call langsung ditolak (`DENIED_PERMISSION`, teraudit). `load_skill` tetap ditunda (spec §2.9). |
| **Audit attribution & validasi (`server.ts`, `gateway.ts`)** | Ada & Teruji | `client_id` + `session_id` klien terautentikasi diteruskan ke `audit_logs` (HTTP: dari `client_tokens`; SSE/Streamable: session ID transport via `sessionRef`). `search_tools`/`manage_server` teraudit via `auditInternal`; limit `search_tools` di-clamp 1–50. |
| **Lexical Retrieval MiniSearch (`engine.ts`)** | Ada | BM25 + boost nama/compact; `limit` di-clamp (NaN/negatif/huge aman). Belum dievaluasi Recall@5/MRR pada query nyata gateway. |
| **Semantic Embedding / RRF (`semantic.ts`)** | Utilitas Ada, Belum Di-wire | `semantic.ts` berisi cosine/RRF murni + stub `OnnxEmbedder`; `engine.ts` masih lexical-only. Jangan dianggap fitur aktif. |
| **Koneksi Upstream MCP (stdio & streamable-http)** | Ada & Teruji | `UpstreamConnector`: lazy spawn/connect, `clientFactory` seam untuk test, paginasi `listTools`, `notifications/tools/list_changed` (debounced resync), rug-pull → `LOCKED_PENDING_REVIEW`. **Baru:** connect() concurrency-safe (mutex), `disconnect()` membatalkan connect in-flight (generasi), guard cursor berulang + cap 200 halaman. |
| **Boot & Recovery (`index.ts`)** | Ada | Initial connect **bounded concurrency (4)** + retry pass; DEGRADED reaper tiap 5 menit (maks 2 concurrent); **boot reconciliation** men-disable server/tools ACTIVE yang hilang dari config; refresh katalog Supabase saat connector pulih; artifact sweeper. |
| **Server Runtime CRUD (`serverRuntime.ts`, `serverStore.ts`, `serverHistory.ts`)** | Ada & Teruji | add/update/remove/enable/disable + snapshot/rollback YAML atomik (0600). **Baru:** disable/remove server non-managed (Hermes) menulis **tombstone `enabled:false`** yang menimpa config sumber saat boot; enable fallback rebuild connector dari baris DB. |
| **Config loader (`upstreamServers.ts`)** | Ada & Teruji | Merge Hermes → `omnicate.servers.yaml` (cwd) → `~/.omnigate/servers.yaml`; `${VAR}` expansion dari `~/.hermes/.env` + `process.env`; OAuth token reuse Hermes; **tombstone `enabled:false` menghapus config id yang sama dari sumber lain**. |
| **HTTP Transport Fastify (`transport/http.ts`)** | Ada & Teruji | `/mcp` Streamable HTTP + `/sse`,`/sse/messages` legacy + `/health` + `/admin/*` + OAuth (`/authorize`,`/token`,`/register`,well-known) + Dashboard (`/`,`/login`,`/logout`,`/dashboard/api/*`). Bearer auth (SHA-256), permission AGENT/ADMIN, validasi Host/Origin (anti-DNS-rebinding), body limit 4MB, TLS opsional. **Wave-1:** endpoint HTTP untuk Tier-2 human approval flow (P2-1) dan client grants (P2-2) — dikelola track paralel, level fitur. **Baru:** session lifecycle lengkap — `onsessionclosed` cleanup, idle reaper 30m, max 100 session, cleanup semua session saat shutdown; **rate limiter in-memory** (sliding window, default 30 req/menit/IP) pada `/register`,`/authorize`,`/token`,`/login` → 429. |
| **OAuth 2.0 Authorization Server (`transport/oauth.ts`)** | Ada & Teruji | RFC 6749/7591/7636 + RFC 9728 protected-resource metadata. **P0-2:** DCR `POST /register` default OFF (`OMNIGATE_OAUTH_DCR=true` untuk aktif; opsional `OMNIGATE_OAUTH_DCR_TOKEN` bearer atau sesi admin). `/authorize` wajib sesi admin dashboard (`ogn_dash`) → consent page + CSRF token sekali pakai (TTL 5m, in-memory) → `POST /authorize` approve/deny. PKCE **S256 wajib** (`plain` ditolak & dihapus dari metadata). `redirect_uri` `http:` non-loopback ditolak; static env client (`OMNIGATE_OAUTH_CLIENTS`) wajib prefix `OMNIGATE_OAUTH_STATIC_REDIRECT_PREFIXES` bila diset. |
| **Dashboard SPA (`transport/dashboard.ts`)** | Ada & Teruji | Login admin (token `client_tokens` permission ADMIN → cookie `ogn_dash` HttpOnly, persist `dashboard_sessions` v7), SPA Blocks Kinetic UI, API `/dashboard/api/{overview,upstreams,system,tools,audit,oauth-clients}`. **P0-2:** `getDashboardSession` diekspor untuk OAuth consent gate; `next` redirect anti open-redirect (hanya path relatif `/` non-`//`); LIKE search di-escape (`ESCAPE '\'`). |
| **Built-in Server Ops (`ops/serverOps.ts`)** | Ada & Teruji | Tool host-management in-process (`system_info`, `exec_command`, `pm2_*`, `docker_*`, `file_*`, `service_status`) di serverId `server-ops`. Path guard allowed-roots + anti symlink, blocklist perintah destruktif, audit JSONL append-only + `audit_logs` (`DENIED_PERMISSION`). **P0-2:** `OMNIGATE_OPS_REQUIRE_ADMIN` kini **fail-closed** (default true) — tool mutasi tier 1 butuh `isAdmin`; opt-out eksplisit `=false|0|no`. Mutasi tetap tier 1 (`invoke_destructive` deny-by-default sampai P2-1). |
| **Admin endpoints `/admin/*`** | Ada | Tools approve/reject, servers enable/disable, CRUD servers + history/rollback — semua ADMIN-only. |
| **Stdio Supervisor / systemd sandbox (§2.5)** | Sebagian | Lazy spawn + disconnect bersih ada; `systemd-run` MemoryMax, RSS watcher, idle reaping per-koneksi belum diimplementasi (bukan blocker untuk single-daemon). |
| **Credential Isolation (§2.4)** | Ada & Teruji | Token OAuth disimpan di `~/.hermes/mcp-tokens` (di luar DB); `servers.yaml` mode 0600. **Wave-1 (P1-3):** loader `~/.omnigate/secrets.env` (chmod 600) kini ada sebagai sumber rahasia resmi — kredensial tetap dilarang di SQLite. |
| **Approval Schema Diff (admin surface)** | Ada | Rug-pull → `LOCKED_PENDING_REVIEW` + `is_enabled=0`; approve via `gateway.approveTool()` + `/admin/tools/:id/approve`. **Wave-1 (P2-1):** Tier-2 human approval flow — `invoke_destructive` dapat menunggu approval manusia via tabel `pending_approvals` (schema v8) + endpoint HTTP terkait; detail method/endpoint ditambahkan track paralel. Belum ada UI diff viewer. |
| **Client Grants (P2-2)** | Ada (Wave-1) | Tabel `client_grants` (schema v8) + endpoint HTTP untuk grant/scope per-klien — detail dikelola track paralel. |
| **Pinned Tools (§2.1)** | Skema Ada, Eksekusi Belum | Kolom `is_pinned` ada; override anotasi/listing belum diimplementasi. |
| **Deteksi MIME & Buffer Binary Governor (§2.2.3)** | Belum Ada | Governor menangani string/JSON; `is_binary` di artifacts disiapkan tapi deteksi magic-bytes belum. |
| **Containerized Sandboxing Impor GitHub (§8.2)** | Ditunda oleh Spec | Di luar scope aktif sesuai spec. |
| **CI/CD & Backup (P1-2, P1-4)** | Ada | `.github/workflows/ci.yml`: job `verify` (npm ci, tsc --noEmit, npm test, gitleaks, npm audit --omit=dev, build) + job `deploy` self-hosted `[biezz-4]` hanya pada push main/master → `scripts/deploy.sh` (backup DB → backup `dist/` → build → `pm2 restart` → smoke test `/health`,`/mcp`,`/register`,Host-guard; rollback `dist/`+restart bila gagal). `scripts/backup-db.sh`: `sqlite3 .backup` (fallback better-sqlite3), `PRAGMA integrity_check`, retensi 14 hari di `~/.omnigate/backups/`. |
| **Dashboard, Eval Harness, Mode B Router** | Dashboard Ada; lainnya Non-Goal/Sebagian | Dashboard SPA admin sudah live (lihat baris di atas). `benchmarks/sprint0/` = eval retrieval native Hermes (bukan gateway). Mode B `/v1/route` non-goal v2.2. |

## Catatan verifikasi

- `npm run build` (tsc strict) — hijau.
- `npm test` — suite `node:test`; test hardening di `tests/hardening.test.ts`
  (ADMIN-gate `manage_server`, audit attribution, artefak+FK, clamp limit,
  mutex connector, cursor guard, tombstone Hermes) dan regresi keamanan P0-2
  di `tests/p0-security.test.ts` (DCR off→403, consent gate, PKCE S256,
  redirect_uri hardening, fail-closed server-ops, rate limit 429) +
  `tests/server-ops.test.ts`.
- **Wave-1:** pipeline CI (`.github/workflows/ci.yml`) menjalankan verify
  (typecheck + test + gitleaks + audit + build) sebelum deploy self-hosted;
  deploy dan backup DB tercakup `scripts/deploy.sh` + `scripts/backup-db.sh`
  (smoke test pasca-restart + rollback `dist/` otomatis).
- Klaim performa ("<5 ms", "<180 MB RAM") tetap **target belum terbukti** —
  belum ada benchmark reproducible untuk komponen gateway.
