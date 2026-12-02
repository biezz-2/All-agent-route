# Changelog

All notable changes to **OmniGate (`All-Agent-Route`)** are documented in this file.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
