# Status Komponen OmniGate

Rekonsiliasi implementasi aktual (`src/`) vs spesifikasi `docs/TECH_STACK_FINAL.md`,
diperbarui setelah hardening pass (schema v5). Snapshot audit sebelumnya
(2026-11-15) sudah usang — HTTP transport, upstream connector, dan server
runtime saat itu masih skeleton, kini sudah implementasi penuh.

Konteks produk tidak berubah: Sprint 0 menghasilkan vonis **NO-GO OmniGate untuk
Hermes** (`benchmarks/sprint0/SPRINT0_STATE.md` — retrieval native sudah
optimal). Gateway ini ditujukan untuk klien non-Hermes / full-schema; keputusan
lanjut/stop tetap domain manusia — lihat `docs/FR_DISPOSITION.md`.

| Komponen | Status | Keterangan |
| :--- | :--- | :--- |
| **Embedded SQLite WAL (`schema.ts`)** | Ada & Teruji | `better-sqlite3` + WAL + `synchronous=NORMAL` + FK ON; `SCHEMA_VERSION = 5`. Tabel: `client_tokens`, `servers`, `tools`, `skills`, `artifacts`, `audit_logs`. Migrasi bertahap via `PRAGMA user_version`. |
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
| **HTTP Transport Fastify (`transport/http.ts`)** | Ada & Teruji | `/mcp` Streamable HTTP + `/sse`,`/sse/messages` legacy + `/health` + `/admin/*`. Bearer auth (SHA-256), permission AGENT/ADMIN, validasi Host/Origin (anti-DNS-rebinding), body limit 4MB, TLS opsional. **Baru:** session lifecycle lengkap — `onsessionclosed` cleanup, idle reaper 30m, max 100 session, cleanup semua session saat shutdown. |
| **Admin endpoints `/admin/*`** | Ada | Tools approve/reject, servers enable/disable, CRUD servers + history/rollback — semua ADMIN-only. |
| **Stdio Supervisor / systemd sandbox (§2.5)** | Sebagian | Lazy spawn + disconnect bersih ada; `systemd-run` MemoryMax, RSS watcher, idle reaping per-koneksi belum diimplementasi (bukan blocker untuk single-daemon). |
| **Credential Isolation (§2.4)** | Sebagian | Token OAuth disimpan di `~/.hermes/mcp-tokens` (di luar DB); `servers.yaml` mode 0600. Loader `secrets.env`/keyring resmi belum ada — kredensial memang dilarang di SQLite. |
| **Approval Schema Diff (admin surface)** | Ada | Rug-pull → `LOCKED_PENDING_REVIEW` + `is_enabled=0`; approve via `gateway.approveTool()` + `/admin/tools/:id/approve`. Belum ada UI diff viewer. |
| **Pinned Tools (§2.1)** | Skema Ada, Eksekusi Belum | Kolom `is_pinned` ada; override anotasi/listing belum diimplementasi. |
| **Deteksi MIME & Buffer Binary Governor (§2.2.3)** | Belum Ada | Governor menangani string/JSON; `is_binary` di artifacts disiapkan tapi deteksi magic-bytes belum. |
| **Containerized Sandboxing Impor GitHub (§8.2)** | Ditunda oleh Spec | Di luar scope aktif sesuai spec. |
| **Dashboard, Eval Harness, Mode B Router** | Sebagian / Non-Goal | `benchmarks/sprint0/` = eval retrieval native Hermes (bukan gateway). Dashboard belum ada. Mode B `/v1/route` non-goal v2.2. |

## Catatan verifikasi

- `npm run build` (tsc strict) — hijau.
- `npm test` — suite `node:test`; test hardening baru di `tests/hardening.test.ts`
  mencakup ADMIN-gate `manage_server`, audit attribution, artefak+FK, clamp
  limit, mutex connector, cursor guard, dan tombstone Hermes.
- Klaim performa ("<5 ms", "<180 MB RAM") tetap **target belum terbukti** —
  belum ada benchmark reproducible untuk komponen gateway.
