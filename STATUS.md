# Status Komponen Spesifikasi OmniGate v2.1

Status perbandingan antara dokumen arsitektur `TECH_STACK_FINAL.md` v2.1 dan implementasi saat ini.

| Komponen Spesifikasi v2.1 | Status Saat Ini | Keterangan |
| :--- | :--- | :--- |
| **Embedded SQLite WAL (`schema.ts`)** | Ada & Teruji Sebagian | DDL tabel dasar (`tools`, `servers`, `artifacts`, `client_tokens`, `audit_logs`) ada di in-memory / file SQLite. Belum diuji di bawah beban konkurensi multi-klien nyata. |
| **Canonical Hash RFC 8785 (`security.ts`)** | Ada & Teruji | `computeCanonicalToolHash` teruji deterministik pada urutan key objek acak. |
| **Fail-Closed Tier Gate (`gateway.ts`)** | Ada & Teruji Sebagian | Logika `invoke_read`, `invoke_write`, `invoke_destructive` menolak panggilan yang tidak cocok dengan tier di memori. Belum terhubung ke database terisolasi penuh dan belum menangani edge cases penamaan/spasi/server_id palsu. |
| **Output Governor (`output.ts`)** | Ada & Teruji Sebagian | Truncation JSON dan head-tail teruji pada string sintetis. Deteksi MIME dan binary streaming belum ada. |
| **Lexical Retrieval MiniSearch (`engine.ts`)** | Ada & Belum Teruji Akurasi | MiniSearch berjalan, tetapi belum pernah dievaluasi pada dataset query nyata (Recall/MRR belum diketahui). Klaim performa "<5 ms" sebelumnya dihapus karena belum dibuktikan lewat benchmark reproducible. |
| **Semantic Embedding (`transformers.js` ONNX)** | Belum Ada | Belum diintegrasikan ke engine retrieval. |
| **Reciprocal Rank Fusion (RRF)** | Belum Ada | Belum diimplementasikan. |
| **Meta-tool `load_skill`** | Belum Ada | Belum didaftarkan di MCP server facade. |
| **Koneksi Upstream MCP (stdio & HTTP)** | Belum Ada | Gateway belum bisa meneruskan (proxy) eksekusi tool ke server upstream MCP nyata. |
| **Stdio Supervisor (Process Management)** | Belum Ada | Lazy spawn, idle reaping (15m), memory limit (cgroups/RSS), dan hash biner spawn belum dibuat. |
| **Autentikasi Klien & Loopback Binding** | Belum Ada | Tabel `client_tokens` ada di skema DB, tetapi verifikasi header/token dan validasi Host/Origin Fastify belum dibuat. |
| **Alur Approval Schema Diff (`approved_hash` / `pending_hash`)** | Belum Ada | Kolom ada di skema SQLite, tetapi workflow karantina otomatis tool baru dan approval CLI belum diimplementasikan. |
| **Pinned Tools dengan Override Anotasi** | Belum Ada | Logika penimpaan anotasi tier gateway pada pinned tools belum dibuat. |
| **Deteksi MIME & Buffer Binary Output Governor** | Belum Ada | Governor baru menangani teks dan string JSON. |
| **Dashboard, Eval Harness & Automated Benchmarks** | Belum Ada | Menunggu pelaksanaan Sprint 0. |

Catatan: Seluruh klaim performa arbitrer ("<5 ms", "<15-20 ms routing", "diverifikasi spesifikasi v2.1") dicabut sampai ada benchmark terukur dan reproducible.
