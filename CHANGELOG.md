# Changelog

All notable changes to **OmniGate (`All-Agent-Route`)** are documented in this file.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Upstream OAuth client flow with discovery, dynamic client registration, PKCE, encrypted token storage, refresh, and dashboard Connect, Reconnect, and Disconnect actions.
- Connect Device dashboard guide, interactive `scripts/connect-device.py`, device templates, and `docs/DEVICE-ONBOARDING.md` for Windows PC, Windows laptop, and Linux server.

### Fixed
- Upstream OAuth connect failures return HTTP 422 with a readable reason. Providers that only accept registered clients, including Figma MCP Catalog, now explain the allowlist rejection instead of a bare HTTP 502.

### Removed
- Temporary report hashes, distribution diff, and raw pytest output files. Historical reports and benchmark data that other documents reference were kept.

## [1.1.0] - 2026-12-13

### Added
- **Async Sync All & Upstream Error Diagnostics (Fase 1):**
  - `POST /dashboard/api/servers-managed/sync-all` returns `202 Accepted` immediately with background job deduplication (`already_running`), per-server `sync_timeout_ms` (default 15s), Drop-guard panic protection, and `GET /dashboard/api/servers-managed/sync-status` progress polling.
  - `ConnectorHealth` (`last_error`, `last_error_at`, `last_latency_ms`, `consecutive_failures`) sanitized against credential/token leaks (`security::sanitize_error_string`) plus stdio `stderr` ring buffer (H13).
  - Unmanaged server lifecycle: `POST /dashboard/api/servers-managed/{id}/adopt` (copies raw `${VAR}` config from `~/.hermes/config.yaml` without secret expansion) and `DELETE /dashboard/api/servers-managed/{id}?purge_db=true` (blocks builtin/active servers with `409`).
- **Realtime Monitoring, Uptime History & Incident Tracking (Fase 2):**
  - SQLite schema v10 (`uptime_samples`, `uptime_incidents` with partial unique index for one open incident per target) and runtime config fields (`health_probe_interval_sec`, `sync_timeout_ms`, `uptime_retention_days`).
  - Non-invasive background health prober (never spawns child processes for lazy `IDLE` servers; exponential backoff up to 5 min for `DEGRADED` servers; detects gateway downtime gaps on startup and marks graceful shutdowns; batched 7-day retention pruning).
  - Dashboard internal SSE channel (`GET /dashboard/api/events` with 2s in-memory zero-DB-write `heartbeat`, `server_status`, `sync_progress`, `audit_event`, `approval_pending`, `resync`) plus `GET /dashboard/api/heartbeat` polling fallback, offline/recovery alert banner, and **Uptime & Monitor** view (24h/7d segmented timeline, Live Health Matrix with `Probe Now`, and Incident History).
- **Management Completeness (Fase 3):**
  - Server-side **Schema Diff Viewer** (`+`/`~`/`-` + tier mismatch warning) and scoped **Bulk Tool Review** (`POST /dashboard/api/tools/bulk`, max 200 ids, per-server or explicit selection with diff acknowledgement).
  - **Artifacts Manager** (`GET/DELETE /dashboard/api/artifacts`, chunked raw escaped preview, `POST /dashboard/api/artifacts/cleanup` with `dry_run` preview and 24h orphan/symlink protection).
  - **Local Skills Manager** (`GET /dashboard/api/skills`, raw escaped `SKILL.md` preview with canonicalized root confinement, live `POST /dashboard/api/skills/rescan` disabling vanished skills).
  - **Audit Live Tail** (SSE) and formula-injection-safe **CSV / NDJSON Export** (`GET /dashboard/api/audit/export`).
  - **Quick Connect**, in-process **MCP Self-Test** (`POST /dashboard/api/system/selftest`), native read-only WAL `VACUUM INTO` **Host DB Backup** (`POST /dashboard/api/system/backup`), and masked `servers.yaml` export (`GET /dashboard/api/system/servers-export`).
- **End-to-End HTTP Integration Tests (`rust/app/tests/integration_http.rs`):** Automated isolated-DB tests for login, async sync-all with hanging upstream, last-admin lockout, SSE heartbeat, self-test, native backup, and restart gap incident detection.

### Security & Hardening
- **Anti-Self-Lockout (PRD §6.3):** `PATCH` and `DELETE /dashboard/api/tokens/{id}` reject self-demote (`409 E_SELF_DEMOTE`) and demoting/deleting the last static `ADMIN` token (`409 E_LAST_ADMIN`) atomically inside a DB savepoint.
- **H8 (Atomic Settings Patch):** `GatewayRuntimeConfig::apply_patch` validates all fields before persisting atomically inside a SQLite savepoint.
- **H2 (Tier-2 Approval Consumption Order):** `invoke_destructive` validates grants and server availability before consuming one-time Tier-2 approvals.
- **K9 (Human-in-the-Loop `file_delete`):** Upgraded `server-ops::file_delete` to Tier 2 (`Destructive`) requiring Tier-2 approval.

## [1.0.0] - 2026-12-02

### Major Architectural Milestone — Pure Rust Standalone Rewrite
OmniGate has been completely rewritten from Node.js/TypeScript (Fastify 5) into a standalone, zero-runtime-dependency native **Rust** binary (`axum` + `tokio` + `rusqlite` + `rustls`), achieving ~90% lower memory footprint (~5.8 MB RSS vs. ~60–80 MB) while maintaining 100% SQLite v8 database compatibility and zero behavioral drift across 135/135 replay test cases.

> **Legacy Backup:** The previous Node.js/TypeScript implementation has been archived in the [`deprecated`](https://github.com/biezz-2/All-agent-route/tree/deprecated) branch.

### Added
- **Pure Rust Core Server (`rust/app/`):**
  - Native HTTP/JSON-RPC 2.0 Streamable MCP server (`POST /mcp`) powered by `axum` 0.8 and `tokio` with `TCP_NODELAY` and graceful `SIGINT`/`SIGTERM` shutdown.
  - Native HTTPS upstream transport via `reqwest` + `rustls` (`--features https-upstream`), eliminating system OpenSSL dependencies.
  - Built-in `server-ops` host management executor (`system_info`, `pm2_list`, `pm2_logs`, `pm2_start`, `pm2_stop`, `pm2_restart`, `docker_ps`, `docker_logs`, `docker_restart`, `service_status`, `file_list`, `file_read`, `file_read_file` with magic-byte MIME detection, `file_read_image`, `file_write`, `file_delete`, `exec_command`) with path-root confinement, symlink-escape protection, and destructive command blocklists.
  - Built-in `local-skills` (`SKILL.md` frontmatter scanner & registry).
  - Native root disk telemetry (`collect_root_disk`) in `/dashboard/api/system` without `unsafe` code.
  - Full OAuth 2.0 Authorization Server (`oauth.rs`) with Dynamic Client Registration (DCR), mandatory PKCE `S256` (RFC 7636), admin consent with one-time CSRF tokens, and bearer token validation.
  - Full Admin Dashboard SPA (`dashboard.rs`) with `ogn_dash` cookie sessions, real-time system/upstream telemetry, Tier-2 approval queue, OAuth client management, per-client `client_grants`, and server config rollback.
  - Output Governor (`governor.rs`) with automatic large payload truncation (`TRUNCATED_JSON_ARRAY` / text chunking) backed by `~/.omnigate/artifacts/`.
- **Verification & Quality Gates:**
  - 24/24 Rust unit and integration tests covering SQLite v8 schema, auth/grants, lexical search, rug-pull lock, Cloudflare/Host/Origin guards, PKCE S256, OAuth validation, MCP meta-tools, and YAML snapshot/rollback.
  - 135/135 `app_replay` parity verification cases passing with 0.0% fallback and zero divergence (`app_drift`).
  - Strict `#![forbid(unsafe_code)]` enforced across all core modules.

### Changed
- **Runtime & Deployment:** Replaced PM2 Node.js execution (`dist/index.js`) with standalone compiled binary `~/.local/bin/omnigate` (`--interpreter none`), preserving all `OMNIGATE_*` environment variables and SQLite v8 production data.
- **Session Handling:** Automatic transparent MCP session recovery across server restarts while preserving OAuth tokens and `client_grants` in SQLite.
- **Branch Structure:** Promoted the Pure Rust implementation to `main` and archived the legacy Node.js codebase to `deprecated`.

### Removed
- Decommissioned Node.js/TypeScript runtime (`src/`, `dist/`, `node_modules/`, `package.json`, `tsconfig.json`) from `main`.
- Removed `original.rs` fallback proxy scaffolding.
- Deprecated legacy SSE transport (`GET /sse`, `POST /sse/messages`), returning `405 Method Not Allowed` (`E_SSE_DEPRECATED`) in favor of Streamable HTTP (`POST /mcp`).

---

## [0.0.0.2-beta] - 2026-11-30

### Fixed
- **Admin Dashboard SPA blank screen (`loading…` / all counters at `0`).** Fixed an unescaped `\n` inside the `APP_HTML` template literal (`src/transport/dashboard.ts`) that injected a literal newline into served JavaScript, causing a `SyntaxError` across all browsers (Issue #1).

---

## [0.0.0.1-beta] - 2026-11-30

### Added
- Initial beta release of OmniGate (`All-Agent-Route`) — Unified Local MCP Gateway (single-process TypeScript, Fastify 5, SQLite WAL, `SCHEMA_VERSION = 8`).
- 7-tool MCP facade: `search_tools`, `describe_tool`, `invoke_read`, `invoke_write`, `invoke_destructive`, `read_artifact`, and `manage_server`.
- OAuth 2.0 Authorization Server (RFC 6749/7591/7636/9728), DCR off by default, one-time CSRF admin consent, mandatory PKCE `S256`, and 30 req/min/IP rate limiter.
- Tier-2 human approval queue (`pending_approvals`), per-client `client_grants` (most-specific-wins), and restricted OAuth admin profiles.
- Deep `GET /health`, runtime `/admin/servers` CRUD (`~/.omnigate/servers.yaml`), snapshot history + rollback, CI/CD workflows, and backup scripts.
