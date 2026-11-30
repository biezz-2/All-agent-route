# Dead Code Map — OmniGate (agent/C15)

> **⚠️ ARSIP HISTORIS — 15 November 2026.** Laporan ini adalah snapshot audit
> lama; banyak temuannya sudah usang (mis. klaim "tools selalu kosong",
> "client_tokens tidak pernah di-query", "Dashboard belum ada"). Untuk status
> aktual lihat `STATUS.md` dan `README.md`. Disimpan untuk referensi historis,
> bukan sumber kebenaran.

Inventarisasi kode tidak terjangkau di `src/`. **Tidak ada yang dihapus** — hanya dipetakan.
Konvensi: "pemanggil yang seharusnya" merujuk ke arsitektur di `docs/TECH_STACK_FINAL.md` & PRD.

## Ringkasan Eksekutif

Seluruh pipeline `registerTool → approveTool → reloadIndex → search/execute` **hanya hidup di test**.
Di runtime (`src/index.ts`) tidak ada satupun yang mendaftarkan tool ke DB, sehingga
`tools` selalu kosong → `search_tools`/`invoke_*` selalu gagal `E_TOOL_NOT_FOUND`.
Ketergantungan besar lain: semua tabel DB kecuali `tools`/`audit_logs` tidak pernah di-query,
kolom `embedding`/`is_pinned` tidak pernah dibaca, dan meta-tool `load_skill` belum ada sama sekali.

## 1. Fungsi/metode tanpa caller runtime

| Item | Lokasi | Caller yang seharusnya | Apa yang diblokir | Effort menghidupkan |
|---|---|---|---|---|
| `GatewayCore.registerTool` | src/core/gateway.ts:69-140 | MCP client/discovery layer — saat upstream MCP server connect, toolsnya di-register (autoApprove=false → PENDING_APPROVAL) | Seluruh tool registry; hash-verification rug-pull prevention; tanpa ini tidak ada tool ACTIVE | Sedang-besar: perlu konektor upstream (list_tools dari server MCP) + policy autoApprove. ~200-400 LOC |
| `GatewayCore.approveTool` | src/core/gateway.ts:145-169 | Endpoint/CLI admin approval (HTTP admin API / command) | Alur approval manual PENDING_APPROVAL & LOCKED_PENDING_REVIEW; tanpa ini tool baru tidak pernah jadi ACTIVE | Kecil-sedang: expose via MCP meta-tool `approve_tool` atau HTTP endpoint. ~80-150 LOC |
| `GatewayCore.reloadIndex` (publik) | src/core/gateway.ts:42-64 | Dipanggil internal (ctor, register/approve). Tidak ada trigger eksternal saat DB berubah di luar gateway | Reindex setelah perubahan DB langsung; saat ini hanya dipanggil dari dalam | Kecil: expose sebagai method dipanggil setelah approve/disable eksternal, atau watcher. ~20-50 LOC |
| `HybridRetrievalEngine.addTool` | src/retrieval/engine.ts:47-50 | Incremental index saat `registerTool` autoApprove — saat ini registerTool memanggil `reloadIndex()` (full rebuild), bukan addTool | Incremental perf path; dead karena reloadIndex dipakai | Kecil: ganti reloadIndex→addTool di registerTool autoApprove path. ~10-20 LOC |
| `OutputGovernor.cleanExpiredArtifacts` | src/governor/output.ts:144-171 | Scheduler/cron startup di index.ts (setInterval / on-boot call) | Pembersihan artifact kedaluwarsa; file `.dat` menumpuk selamanya di `~/.omnigate/artifacts` | Kecil: panggil di main() + interval harian. ~10-20 LOC |
| `GatewayCore.readArtifact` | src/core/gateway.ts:287-289 | Dipakai server.ts `read_artifact` handler (server.ts:169-177) — **hidup**, tapi artifact hanya ada jika governor menulisnya | — | — (hidup) |
| `getArtifactsDir` | src/db/schema.ts:19-25 | Dipakai output.ts:21 — hidup | — | — |

## 2. Tabel/kolom DB tanpa akses kode

| Item | Lokasi | Seharusnya dipakai oleh | Efek | Effort |
|---|---|---|---|---|
| Tabel `client_tokens` | schema.ts:40-47 | Auth middleware: verifikasi bearer token hash → `client_id` untuk audit; update `last_used_at` | Tidak ada autentikasi client; `audit_logs.client_id` selalu FK-dangling ('system' default) | Sedang: token issue CLI + middleware lookup. ~150-300 LOC |
| Tabel `servers` | schema.ts:49-63 | Server registry: menyimpan transport/command/url upstream; dibaca saat dispatch executor & registerTool loop | Executor tidak tahu upstream mana; tests insert manual. Dispatch nyata mustahil | Besar: butuh server manager (spawn stdio/SSE, health, reconnect). ~400-800 LOC |
| Tabel `skills` | schema.ts:84-93 | Fitur `load_skill` (docs TECH_STACK_FINAL:146 menyatakan **DITUNDA** — mungkin sengaja dihapus dari scope) | Skill offload tidak ada; semua skill native di host | Besar (atau hapus tabel jika scope resmi tanpa load_skill). ~300-500 LOC |
| Tabel `artifacts` | schema.ts:95-106 | Governor seharusnya INSERT row per artifact (expires_at, byte_size, mime) untuk tracking & TTL berbasis DB; saat ini artifact hanya file `.dat`, DB tidak tahu | `idx_artifacts_expires` & FK `audit_logs.artifact_id` tidak berguna; cleanup berbasis mtime file saja | Sedang: pass db ke OutputGovernor + insert/delete row. ~100-200 LOC |
| Kolom `tools.embedding` | schema.ts:80 | HybridRetrievalEngine saat ini lexical-only (MiniSearch). Embedding kolom untuk vector search | Vector/hybrid semantic search tidak ada | Besar: perlu embedding provider + store/query vector (SQLite-vec atau manual). ~300-600 LOC |
| Kolom `skills.embedding` | schema.ts:91 | Sama, untuk skill retrieval | — | (terikat load_skill) |
| Kolom `tools.is_pinned` | schema.ts:77, gateway.ts:25,109 | Spec (TECH_STACK_FINAL:275): `is_pinned=1 → direct passthrough` (tool selalu di-list, bypass retrieval). Saat ini disimpan tapi `reloadIndex` tidak select-nya dan tidak ada passthrough di server.ts ListTools | Pinned tools tidak muncul langsung ke client; semua lewat meta-tools | Sedang: tambah query pinned di ListTools handler + flag di index. ~80-150 LOC |
| `audit_logs` (tabel) | schema.ts:108-121, gateway.ts:291-329 | Hidup — `logAudit` dipanggil di executeTool. Catatan: `client_id` tidak pernah valid karena client_tokens kosong | — | — |

## 3. Dependensi package.json tidak terpakai

| Dep | Lokasi | Seharusnya dipakai | Efek | Effort |
|---|---|---|---|---|
| `fastify` ^5.2.1 | package.json:20 | HTTP admin API (approve tool, token issuance, server registry, artifact expiry endpoint) | Tidak ada HTTP surface sama sekali; semua fitur admin tidak bisa dijangkau | Besar kalau mau HTTP API penuh; kecil jika hanya 2-3 endpoint (~200-400 LOC) |
| `dotenv` ^16.4.7 | package.json:19 | Load `.env` di index.ts untuk config (port, paths, provider keys) | Konfigurasi hanya via env mentah; tidak ada file config | Kecil: `import 'dotenv/config'` di index.ts. ~5 LOC |

## 4. Fitur spec yang absen total (bukan dead code, tapi gap)

| Item | Lokasi spec | Status | Effort |
|---|---|---|---|
| `UpstreamExecutor` nyata | src/index.ts:11-19 (mock echo JSON) | **Mock** — tidak dispatch ke upstream MCP server manapun | Besar: MCP client per server + transport dari tabel `servers`. ~400-700 LOC |
| Meta-tool `load_skill` | docs/TECH_STACK_FINAL.md:146,155,191 | **Absen** — docs menyatakan DITUNDA sampai evaluasi token selesai | Sedang-besar (jika diaktifkan): handler + skill loader + content offload. ~200-400 LOC |
| Pinned passthrough | docs/TECH_STACK_FINAL.md:275 (`is_pinned=1 → direct passthrough`) | **Absen** — is_pinned disimpan tapi tidak pernah dibaca; ListTools hanya return 6 meta-tools tetap | Sedang: query pinned tools di ListTools + handler invoke langsung. ~100-200 LOC |
| Approval flow end-to-end | gateway.approveTool + status LOCKED_PENDING_REVIEW | Dead loop: registerTool bisa set LOCKED_PENDING_REVIEW tapi tidak ada yang approve | Terkait approveTool + admin surface di atas |

## 5. Urutan prioritas menghidupkan (saran)

1. **UpstreamExecutor + server registry** — tanpanya semua invoke_* mock; paling blocking.
2. **registerTool caller** (discovery tools dari upstream) — mengisi tabel `tools`.
3. **approveTool surface** (admin API/MCP tool) — menutup loop approval.
4. **cleanExpiredArtifacts scheduler** — trivial, cegah disk penuh.
5. **is_pinned passthrough** — sesuai spec, effort sedang.
6. **client_tokens auth** — sebelum expose ke jaringan.
7. **load_skill** — tunggu keputusan scope (docs bilang mungkin dihapus permanen).
8. **embedding/skills/artifacts tables** — hanya jika fitur retrieval semantik & skill offload diaktifkan.
