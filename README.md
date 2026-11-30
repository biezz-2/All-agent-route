<div align="center">

# OmniGate (`All-Agent-Route`)

**Unified Local MCP Gateway, Dynamic Tool Router & Zero-Trust Execution Control Plane**

[![Release](https://img.shields.io/badge/release-v0.0.0.1--beta-blue?style=flat-square)](https://github.com/biezz-2/All-agent-route/releases)
[![Node.js](https://img.shields.io/badge/node-%E2%89%A520-339933?style=flat-square&logo=node.js&logoColor=white)](https://nodejs.org/)
[![TypeScript](https://img.shields.io/badge/TypeScript-5.8-3178C6?style=flat-square&logo=typescript&logoColor=white)](https://www.typescriptlang.org/)
[![Fastify](https://img.shields.io/badge/Fastify-5-000000?style=flat-square&logo=fastify&logoColor=white)](https://fastify.dev/)
[![SQLite WAL](https://img.shields.io/badge/SQLite%20WAL-Schema%20v8-003B57?style=flat-square&logo=sqlite&logoColor=white)](https://www.sqlite.org/wal.html)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow?style=flat-square)](./package.json)

*Proxy puluhan server MCP upstream, katalog skills, dan manajemen host di balik facade **7 meta-tool** yang ringan, dilengkapi otorisasi fail-closed, proteksi rug-pull RFC 8785, OAuth 2.0 Authorization Server, Dashboard Admin SPA, dan Tier-2 Human Approval.*

[Arsitektur](#arsitektur) • [Fitur Utama](#fitur-utama) • [Quick Start](#quick-start) • [7 Meta-Tools](#7-meta-tools) • [Endpoint HTTP](#referensi-endpoint-http) • [Keamanan](#model-keamanan--secrets) • [CI/CD & Backup](#cicd-deploy--backup)

</div>

---

## Mengapa OmniGate?

Menghubungkan agen AI langsung ke puluhan server MCP (300–600+ tool) dapat memakan **~120K–144K token per turn** hanya untuk mengirim seluruh skema tool ke LLM. **OmniGate** menyelesaikan masalah ini dalam satu proses TypeScript yang ramping:

- **Context Efficiency:** Seluruh upstream dan *skills* disajikan di balik **7 meta-tool** (`search_tools` → `describe_tool` → `invoke_*`) sehingga skema dimuat *on-demand*.
- **Zero-Trust Execution:** Setiap panggilan melewati *fail-closed tier gate*, *per-client grants*, *hash pinning* anti *rug-pull*, pembatas output 12K karakter, dan log audit dengan *redaction* secret otomatis.
- **Siap untuk Web & Lokal:** Mendukung **stdio** untuk klien lokal dan **Streamable HTTP + OAuth 2.0 + Dashboard SPA** untuk klien web seperti Gemini Connected Apps & Google AI Studio.

---

## Arsitektur

```mermaid
flowchart TB
    Client["Klien MCP<br/>(Gemini · AI Studio · Claude · Hermes · CLI)"]

    Client -->|stdio trusted ADMIN| Facade
    Client -->|HTTPS /mcp · /sse · OAuth 2.0 · Dashboard SPA| HTTP

    subgraph OmniGate["OmniGate Single-Process Daemon (Node.js + TypeScript)"]
        HTTP["Fastify 5 Transport<br/>Host/Origin Guard · Rate Limiter · Bearer/OAuth · Dashboard SPA"]
        Facade["MCP Meta-Tool Facade (7 Tools)<br/>search · describe · invoke_read/write/destructive · read_artifact · manage_server"]
        Core["GatewayCore + SQLite WAL (Schema v8)<br/>Tier Gate · Per-Client Grants · Tier-2 Approvals · RFC 8785 Hash Pinning<br/>Output Governor (12K + 24h Artifacts) · Audit Log · MiniSearch BM25"]

        HTTP --> Facade --> Core
    end

    Core --> Upstream["Upstream MCP Connectors<br/>(stdio & streamable-http)"]
    Core --> Skills["Skills Catalog<br/>(Supabase canonical + local fallback)"]
    Core --> Ops["Built-in server-ops<br/>(in-process host management)"]
```

---

## Fitur Utama

| Pilar | Kemampuan |
| :--- | :--- |
| **Facade 7 Meta-Tools** | Menggantikan ratusan skema tool mentah dengan `search_tools`, `describe_tool`, `invoke_read`, `invoke_write`, `invoke_destructive`, `read_artifact`, dan `manage_server` (`ADMIN`-only). |
| **Fail-Closed Tier Gate & Tier-2 Approval** | Pemisahan ketat `READ` (0), `WRITE` (1), dan `DESTRUCTIVE` (2). Eksekusi Tier 2 masuk antrean `pending_approvals` (sekali pakai, TTL 5 menit, terikat `args_hash`) untuk disetujui admin via Dashboard SPA. |
| **Per-Client Grants (*Most-Specific-Wins*)** | Kontrol `max_tier` per klien dan pola server (`exact > prefix* > *`) di tabel `client_grants`, mendukung profil **OAuth Admin Terbatas** (mis. klien Gemini bisa `manage_server` & Tier 1 upstream, tetapi terblokir dari Tier 2 destructive & mutasi `server-ops`). |
| **Proteksi *Rug-Pull* (RFC 8785)** | Setiap definisi tool di-pin dengan SHA-256 kanonik. Perubahan skema tak terduga dari upstream otomatis mengunci tool ke `LOCKED_PENDING_REVIEW` sampai disetujui admin. |
| **OAuth 2.0 Authorization Server** | RFC 6749 / 7591 / 7636 / 9728 (`/.well-known/*`, `/register`, `/authorize`, `/token`). DCR default **OFF**, PKCE **`S256` wajib**, consent admin + CSRF sekali pakai (TTL 5m), dan penolakan `http:` non-loopback. |
| **Dashboard Admin SPA Built-in** | Tersaji langsung di `GET /` (tanpa build frontend terpisah) — memantau overview, upstream, tools, audit log, klien OAuth, dan panel **Tier-2 Approvals**, dengan sesi cookie `ogn_dash` (`HttpOnly`) persisten di SQLite. |
| **Output Governor & Multimodal Blocks** | Output teks/JSON >12.000 karakter dipotong ke envelope JSON valid dan disimpan sebagai artefak (`chmod 700/600`, TTL 24 jam). Payload gambar/audio/biner (`file_read_image`, `file_read_file`) diteruskan langsung sebagai MCP `ContentBlock[]`. |
| **Runtime Hot-Reload & Rollback** | CRUD server upstream live via `manage_server` atau `/admin/servers*`, ditulis atomik (`0600`) ke `~/.omnigate/servers.yaml` lengkap dengan snapshot rollback, tombstone `enabled: false`, retry pass, dan degraded reaper 5 menit. |
| **Built-in `server-ops` (In-Process)** | 17 tool manajemen host (`system_info`, `exec_command`, `pm2_*`, `docker_*`, `file_*`, `service_status`) dengan allowed roots (`realpath` anti-symlink), command blocklist, audit ganda (JSONL + SQLite), dan gate `ADMIN` fail-closed. |
| **Katalog Skills Supabase** | Sinkronisasi `SKILL.md` dari `~/.hermes/skills`, `~/.claude/skills`, `~/.agents/skills` ke Supabase (`supabase-skills::*`) dengan versioning penuh + fallback otomatis ke `local-skills::*`. |

---

## Quick Start

### Prasyarat
- **Node.js ≥ 20** & **npm**
- Opsional: **PM2** untuk menjalankan daemon HTTP di produksi

### 1. Clone, Install, Build & Test

```bash
git clone https://github.com/biezz-2/All-agent-route.git
cd All-agent-route
npm install
npm run build
npm test
```

### 2. Jalankan Mode `stdio` (Lokal, 1 Instance per Klien)

```bash
npm start
```

> Mode `stdio` lokal diperlakukan sebagai trusted `ADMIN`.

### 3. Jalankan Mode HTTP Daemon (Produksi / Multi-Klien)

```bash
# 1) Simpan secret di luar repositori (mode 0600)
mkdir -p ~/.omnigate && chmod 700 ~/.omnigate
cat << 'EOF' > ~/.omnigate/secrets.env
OMNIGATE_OAUTH_CLIENTS=ai-studio:<RANDOM_SECRET>
EOF
chmod 600 ~/.omnigate/secrets.env

# 2) Jalankan via PM2 (atau: OMNIGATE_TRANSPORT=http npm start)
pm2 start ecosystem.config.cjs && pm2 save

# 3) Verifikasi deep health check
curl -s http://127.0.0.1:8640/health
```

---

## 7 Meta-Tools

| Meta-Tool | Tier / Izin | Deskripsi |
| :--- | :--- | :--- |
| `search_tools` | `AGENT` / `ADMIN` | Pencarian BM25 MiniSearch lintas seluruh upstream & skills (`limit` 1–50). |
| `describe_tool` | `AGENT` / `ADMIN` | Mengambil JSON Schema penuh untuk `server_id::tool_name`. |
| `invoke_read` | Tier 0 (`READ`) | Eksekusi tool read-only. Fail-closed bila tier tool ≠ 0. |
| `invoke_write` | Tier 1 (`WRITE`) | Eksekusi mutasi non-destruktif. Fail-closed bila tier ≠ 1 atau dibatasi `client_grants`. |
| `invoke_destructive` | Tier 2 (`DESTRUCTIVE`) | Memerlukan `approval_id` dari alur **Tier-2 Human Approval** (`pending_approvals`). Tanpa `approval_id`, membuat antrean `E_APPROVAL_PENDING`. |
| `read_artifact` | `AGENT` / `ADMIN` | Membaca chunk artefak (maks 12.000 char/call) dengan validasi UUID, anti-traversal, dan TTL 24 jam. |
| `manage_server` | **`ADMIN`-only** | CRUD upstream runtime (`list`, `add`, `update`, `remove`, `enable`, `disable`, `history`, `rollback`). Disembunyikan dari non-`ADMIN`. |

---

## Referensi Endpoint HTTP

| Kategori | Endpoint | Keterangan |
| :--- | :--- | :--- |
| **MCP Streamable HTTP** | `POST \| GET \| DELETE /mcp` | Transport MCP utama (Bearer `AGENT`/`ADMIN`, idle reaper 30m, cap 100 sesi). |
| **MCP Legacy SSE** | `GET /sse`, `POST /sse/messages` | Transport SSE untuk klien lama. |
| **Health Check** | `GET /health` | Deep status (`status`, `db`, `schema_version`, `version`, `uptime_seconds`, `mcp_sessions`, `servers`). |
| **OAuth Discovery** | `GET /.well-known/oauth-authorization-server`<br/>`GET /.well-known/openid-configuration`<br/>`GET /.well-known/oauth-protected-resource[/mcp]` | Metadata RFC 6749 & RFC 9728. |
| **OAuth Flows** | `POST /register`, `GET \| POST /authorize`, `POST /token` | DCR (default OFF), consent admin + CSRF (TTL 5m), PKCE `S256` wajib, rate-limited (`429`). |
| **Dashboard SPA** | `GET /`, `GET \| POST /login`, `POST /logout`, `/dashboard/api/*` | SPA admin (cookie `ogn_dash` HttpOnly di `dashboard_sessions`) termasuk `/dashboard/api/approvals`. |
| **Admin API** | `/admin/servers*`, `/admin/tools*`, `/admin/approvals*`, `/admin/grants*` | Khusus `ADMIN`. Mutasi `/admin/grants` & keputusan `/admin/approvals/:id/*` menolak klien `oauth:*`. |

---

## Model Keamanan & Secrets

- **Zero Secrets di Repo & SQLite:** Kredensial tidak pernah disimpan di database maupun di-commit ke Git. Sumber rahasia resmi adalah environment variables, `~/.omnigate/secrets.env` (`chmod 600`, dimuat otomatis via `dotenv` di `src/index.ts`), dan `~/.hermes/.env`.
- **SHA-256 Token Hashing:** Seluruh token (`client_tokens`, `oauth_tokens`, `dashboard_sessions`) hanya disimpan dalam bentuk hash SHA-256.
- **OAuth Admin Terbatas:** Klien OAuth Gemini/Google (atau `OMNIGATE_OAUTH_ADMIN_CLIENTS`) dapat diberi `ADMIN AGENT` dengan pembatasan otomatis lewat `client_grants` (`* → 1`, `server-ops → 0`) serta guard `isOAuthClient` yang memblokir *self-elevation* dan *self-approval*.
- **Anti-DNS-Rebinding & Rate Limiter:** Validasi ketat `Host` & `Origin` di semua rute, ditambah sliding-window rate limiter (30 req/menit/IP → `429`) pada `/register`, `/authorize`, `/token`, dan `/login`.
- **Pre-Commit Secret Scan:**
  ```bash
  git config core.hooksPath hooks
  ```

---

## Variabel Lingkungan Utama

| Variabel | Default | Keterangan |
| :--- | :--- | :--- |
| `OMNIGATE_TRANSPORT` | `stdio` | Mode transport: `stdio` atau `http`. |
| `OMNIGATE_HOST` / `OMNIGATE_PORT` | `127.0.0.1` / `8640` | Alamat bind & port Fastify. |
| `OMNIGATE_PUBLIC_URL` | — | Origin publik (mis. `https://mcp.example.com`) untuk issuer OAuth & allowlist. |
| `OMNIGATE_ALLOWED_HOSTS` / `ORIGINS` | loopback | Daftar tambahan host/origin (comma-separated). |
| `OMNIGATE_TLS_CERT` / `KEY` / `CA` | — | Opsi HTTPS langsung bila tidak memakai reverse proxy/tunnel. |
| `OMNIGATE_OAUTH_DCR` | `off` | Set `true` hanya bila Dynamic Client Registration dibutuhkan sementara. |
| `OMNIGATE_OAUTH_DCR_TOKEN` | — | Initial Access Token wajib bila DCR aktif. |
| `OMNIGATE_OAUTH_CLIENTS` | — | Static client `id:secret` — **simpan hanya di `~/.omnigate/secrets.env`**. |
| `OMNIGATE_OAUTH_ADMIN_CLIENTS` | — | Daftar `client_id` static client dengan profil OAuth admin terbatas. |
| `OMNIGATE_OAUTH_STATIC_REDIRECT_PREFIXES` | — | Allowlist prefix `https://` untuk `redirect_uri` static client. |
| `OMNIGATE_OPS_REQUIRE_ADMIN` | `true` | Fail-closed untuk mutasi `server-ops` (hanya `false`/`0`/`no` yang melonggarkan). |
| `OMNIGATE_OPS_ROOTS` / `BLOCKLIST` | `$HOME,/tmp` / default | Allowed roots `server-ops` dan regex blocklist perintah shell. |
| `OMNIGATE_ENFORCE_CLIENT_GRANTS` | `false` | Tegakkan `client_grants` untuk seluruh klien non-`system`. |

---

## CI/CD, Deploy & Backup

- **GitHub Actions (`.github/workflows/ci.yml`):** `npm ci` → `npx tsc --noEmit` → `npm test` → `gitleaks` → `npm audit --omit=dev --audit-level=high` → `npm run build`, diikuti job deploy self-hosted khusus push ke branch utama.
- **Automated Deploy & Rollback (`scripts/deploy.sh`):** Backup DB WAL → backup `dist/` → `npm run build` → `pm2 restart ecosystem.config.cjs --update-env` → smoke test (`/health`, `/mcp` 401 + `WWW-Authenticate`, `/register` 403, `Host` asing 403) → rollback otomatis ke `dist/` sebelumnya bila gagal.
- **SQLite WAL Backup (`scripts/backup-db.sh`):** Backup aman WAL (`sqlite3 .backup` / fallback `better-sqlite3`), verifikasi `PRAGMA integrity_check`, dan retensi 14 hari di `~/.omnigate/backups/`.

---

## Struktur Direktori

```text
All-Agent-Route/
├── src/
│   ├── core/          # gateway.ts, security.ts, serverRuntime.ts
│   ├── transport/     # http.ts, oauth.ts, dashboard.ts
│   ├── ops/           # serverOps.ts (17 built-in host tools)
│   ├── upstream/      # connector.ts (stdio & streamable-http)
│   ├── config/        # upstreamServers.ts, hermesTokens.ts, serverStore.ts, serverHistory.ts
│   ├── skills/        # registry.ts, supabaseStore.ts, supabaseSync.ts
│   ├── governor/      # output.ts (12K truncation + 24h artifacts)
│   ├── retrieval/     # engine.ts (MiniSearch BM25), semantic.ts (RRF/ONNX stub)
│   ├── mcp/           # server.ts (7 meta-tools facade)
│   ├── db/            # schema.ts (SQLite WAL, SCHEMA_VERSION = 8)
│   └── index.ts       # Bootstrap, secrets.env loader, lifecycle & reapers
├── db/skills/         # Migrasi SQL katalog skills Supabase (001..003)
├── scripts/           # deploy.sh, backup-db.sh, & skrip evaluasi
├── tests/             # 200+ unit, security regression & e2e tests (node:test via tsx)
├── hooks/             # pre-commit-secret-scan.sh & guard_test_set.sh
├── docs/              # GATEWAY.md, SECRETS.md, GUARDRAILS.md, SKILLS_SUPABASE.md
└── .github/workflows/ # ci.yml
```

---

## Batasan yang Diketahui

- **Retrieval lexical-only (BM25):** Utilitas cosine/RRF dan stub `OnnxEmbedder` tersedia di `src/retrieval/semantic.ts`, tetapi belum di-wire ke `engine.ts`.
- **Pinned tools (`is_pinned`):** Skema DB tersedia, namun passthrough langsung di `tools/list` belum diaktifkan.
- **Benchmark performa gateway:** Target `<5 ms` pencarian dan `<180 MB` RAM daemon belum memiliki benchmark reproducible terpisah.

---

<div align="center">
  <sub>Dibangun dengan TypeScript · Dilindungi MIT License · Lihat <a href="./STATUS.md">STATUS.md</a> dan <a href="./docs/GATEWAY.md">docs/GATEWAY.md</a> untuk detail teknis lanjutan.</sub>
</div>
