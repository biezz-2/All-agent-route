# Changelog

Semua perubahan penting pada OmniGate (`All-Agent-Route`) dicatat di sini.
Format mengikuti [Keep a Changelog](https://keepachangelog.com/); versi mengikuti rilis GitHub.

## [0.0.0.2-beta] - 2026-11-30

### Fixed

- **Dashboard admin SPA mati total (semua widget `loading…` / angka 0).**
  Escape `\n` di dalam template literal `APP_HTML` (`src/transport/dashboard.ts`)
  dikonsumsi saat render, sehingga JavaScript yang tersaji mengandung newline
  literal di dalam string → `SyntaxError` yang mematikan seluruh script
  dashboard untuk semua user di semua browser. Diperbaiki menjadi `'\\n'`.
  Backend, auth session, dan seluruh endpoint `/dashboard/api/*` sudah
  terverifikasi sehat — murni korupsi output template.

## [0.0.0.1-beta] - 2026-11-30

### Added

- Rilis beta pertama OmniGate — Unified Local MCP Gateway (single-process
  TypeScript, Fastify 5, SQLite WAL, `SCHEMA_VERSION = 8`).
- Facade 7 meta-tools: `search_tools`, `describe_tool`, `invoke_read`,
  `invoke_write`, `invoke_destructive`, `read_artifact`, `manage_server`.
- OAuth 2.0 Authorization Server (RFC 6749/7591/7636/9728), DCR default OFF,
  consent admin + CSRF sekali pakai, PKCE `S256`, rate limiter 30 req/menit/IP.
- Tier-2 human approval (`pending_approvals`) + panel dashboard, dan
  `client_grants` (most-specific-wins) dengan profil OAuth admin-terbatas.
- Deep `GET /health`, endpoint `/admin/servers` CRUD runtime
  (`~/.omnigate/servers.yaml` kanonik), history + rollback snapshot.
- Reuse token OAuth upstream dari Hermes (`~/.hermes/mcp-tokens/`) via
  `auth: oauth`; reaper upstream + idle timeout.
- CI/CD GitHub Actions, `scripts/deploy.sh` (auto-rollback),
  `scripts/backup-db.sh` (SQLite WAL `.backup` + `integrity_check`).
- Katalog Skills Supabase (`supabase-skills::*`) dengan fallback lokal.
