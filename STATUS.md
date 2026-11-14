# Status Komponen Spesifikasi OmniGate v2.2

Status perbandingan antara dokumen arsitektur `TECH_STACK_FINAL.md` **v2.2** dan implementasi aktual di `src/`,
direkonsiliasi pada **audit 2026-11-15** (worktree `agent/E1`).

Konteks penting: Sprint 0 telah menghasilkan vonis **NO-GO OmniGate**
(`benchmarks/sprint0/SPRINT0_STATE.md` §1 — retrieval native Hermes sudah optimal, Hop 2 ≈ 12.8K token << ambang 25K).
Seluruh status di bawah menggambarkan kondisi kode apa adanya; keputusan melanjutkan/menghentikan proyek adalah
domain manusia dan dirangkum di `docs/FR_DISPOSITION.md`.

| Komponen Spesifikasi v2.2 | Status Saat Ini (terverifikasi ke kode) | Keterangan |
| :--- | :--- | :--- |
| **Embedded SQLite WAL (`schema.ts`)** | Ada & Teruji Sebagian | `initDatabase()` memakai `better-sqlite3` + `journal_mode=WAL`, path default `~/.omnigate/omnigate.db` (`schema.ts:27-36`). Tabel: `client_tokens`, `servers`, `tools`, `skills`, `artifacts`, `audit_logs` — termasuk kolom `embedding BLOB`, `pending_hash`, `schema_diff_json`, `is_stateful`. Belum diuji beban konkurensi multi-klien nyata. |
| **Canonical Hash RFC 8785 (`security.ts`)** | Ada & Teruji | `computeCanonicalToolHash` + `canonicalizeJson` deterministik; diuji pada urutan key acak (`tests/gateway.test.ts`, `tests/security.test.ts`). Catatan: implementasi serializer adalah subset RFC 8785 (tanpa normalisasi numerik penuh) — cukup untuk hash internal, belum tentu interoperabel byte-exact dengan canonicalizer eksternal. |
| **Fail-Closed Tier Gate (`gateway.ts`)** | Ada & Teruji — DENGAN BUG YANG DILAPORKAN | `executeTool()` menolak tier mismatch, tier NULL/invalid, dan injeksi `::` (`gateway.ts:202-248`); diuji di `tests/gateway.test.ts` & `tests/security.test.ts`. **Audit paralel 2026-11-15 (C-agent) menemukan bug pada tier gate — status ditandai apa adanya: gate ADA dan teruji, tetapi diketahui mengandung bug dan TIDAK boleh dianggap aman sampai diperbaiki.** |
| **Output Governor (`output.ts`)** | Ada & Teruji Sebagian | Truncation 12.000 char, JSON envelope valid, head-tail window, artifact `chmod 600`, path-traversal/symlink protection, `cleanExpiredArtifacts()` TTL 24 jam (`output.ts`). **Belum:** deteksi MIME/magic bytes, buffer binary nyata, dan `cleanExpiredArtifacts` tidak dijadwalkan/dipanggil dari mana pun (tidak ada scheduler di `index.ts`). |
| **Meta-tools MCP Facade (`server.ts`)** | Ada (6 meta-tools) | Terdiri dari `search_tools`, `describe_tool`, `invoke_read`, `invoke_write`, `invoke_destructive`, `read_artifact` (`server.ts:25-117`). `load_skill` SENGAJA TIDAK didaftarkan — spec v2.2 §2.9 menandai status **DITUNDA** menunggu data evaluasi (skill native hanya ~1.735 token di system prompt). |
| **Lexical Retrieval MiniSearch (`engine.ts`)** | Ada & Belum Teruji Akurasi | BM25 via MiniSearch dengan boost nama/compact (`engine.ts`). Belum dievaluasi Recall@5/MRR pada dataset query nyata gateway; eval Sprint 0 mengukur `tool_search` milik Hermes, BUKAN engine ini. |
| **Semantic Embedding (`@huggingface/transformers` ONNX)** | Belum Ada | Tidak ada di `package.json`/`src/`. Kolom `embedding BLOB` di `tools`/`skills` sudah disiapkan skema tetapi tidak pernah ditulis/dibaca. |
| **Reciprocal Rank Fusion (RRF)** | Belum Ada | Tidak ada fusion sama sekali — hanya lexical search. |
| **Koneksi Upstream MCP (stdio & HTTP)** | Belum Ada | `index.ts:11-19` memakai `upstreamExecutor` **mock** yang hanya mengembalikan JSON placeholder. Tidak ada MCP client stdio/HTTP/SSE nyata. Catatan: commit `c1a67d8` sempat mengimplementasikan supervisor lalu **di-revert** di `fd12ee6`. |
| **Stdio Supervisor (Process Management)** | Belum Ada | Lazy spawn, idle reaping 15m, `systemd-run` MemoryMax 256M, RSS watcher, dan hash biner spawn (§2.5) semuanya belum ada di `src/` (implementasi sempat ada di `c1a67d8`, di-revert `fd12ee6`). |
| **Autentikasi Klien & Loopback Binding (§2.8)** | Belum Ada | Tabel `client_tokens` ada di skema, tetapi tidak ada verifikasi token/header di kode mana pun. `fastify` ada di `package.json` tetapi **tidak dipakai** — server hanya berjalan di transport stdio (`index.ts`), tidak ada endpoint `/mcp`, `/sse`, `/admin/*`, atau `/dashboard`, tidak ada validasi `Host`/`Origin`. |
| **Alur Approval Schema Diff (`approved_hash`/`pending_hash`)** | Ada Sebagian (method-level) | `registerTool()` mendeteksi rug-pull → `pending_hash` + `LOCKED_PENDING_REVIEW` + `is_enabled=0` (`gateway.ts:118-140`); `approveTool()` mengaktifkan kembali (`gateway.ts:145-169`). **Belum ada:** pemicu `tools/list_changed` dari upstream (karena belum ada koneksi), admin CLI/endpoint approval, dan UI review diff. |
| **Pinned Tools dengan Override Anotasi (§2.1)** | Skema Ada, Eksekusi Belum | Kolom `is_pinned` + opsi `isPinned` di `registerTool` ada, tetapi `ListTools` tidak mengekspos pinned passthrough dan tidak ada logika override tier berbasis anotasi upstream. |
| **Deteksi MIME & Buffer Binary Output Governor (§2.2.3)** | Belum Ada | Governor menangani string teks/JSON saja; tidak ada magic-bytes detection, tidak ada penanganan output biner. |
| **Credential Isolation (§2.4)** | Belum Ada | Tidak ada loader `~/.omnigate/secrets.env` (`chmod 600`), tidak ada integrasi keyring; `env_var_names` di skema `servers` hanya kolom kosong. Sesuai spec, kredensial memang DILARANG di SQLite — implementasi sumber rahasia resminya belum dibuat. |
| **Admin MCP Server / Control Plane (§8.1)** | Belum Ada | Tidak ada endpoint admin, tidak ada permission `ADMIN` enforcement (kolom `permissions` di `client_tokens` ada tapi tak pernah dibaca). |
| **Containerized Sandboxing Impor GitHub (§8.2)** | Ditunda oleh Spec | Spec sendiri menandai impor GitHub **DITUNDA** hingga sandbox container + scanner tersedia. Status: di luar scope aktif. |
| **Dashboard, Eval Harness & Automated Benchmarks** | Sebagian (Sprint 0 saja) | `benchmarks/sprint0/` berisi dataset eval + skrip replay untuk **pencarian native Hermes** — BUKAN eval untuk engine OmniGate. Dashboard admin (Sprint 4, rencana UI Vite statis) belum ada. Eval harness gateway (Recall@5 ≥ 0.85, MRR ≥ 0.70 pada 150 query) belum dibangun. |
| **Mode B LLM Router `POST /v1/route`** | Tidak Ada — Non-Goal v2.2 | Tidak ada endpoint HTTP sama sekali; spec v2.2 §3 secara eksplisit menyatakan "Bukan LLM Router". Fitur PRD FR-05 dipertanyakan — lihat `docs/FR_DISPOSITION.md`. |

Catatan: Klaim performa arbitrer ("<5 ms", "<20 ms routing", "<180 MB RAM") tetap **target rekayasa belum terbukti** — belum ada benchmark reproducible untuk komponen gateway.
