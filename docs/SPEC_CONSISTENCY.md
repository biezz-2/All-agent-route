# SPEC CONSISTENCY AUDIT — TECH_STACK_FINAL.md (v2.2) vs Implementasi

> **Subagent:** E2 | **Tanggal audit:** Sprint 0 (post-DAY-2 reconciliation)  
> **Referensi:** `docs/TECH_STACK_FINAL.md` (419 baris) vs `src/` (1.008 baris TypeScript)  
> **Cakupan:** drift versi dokumen, pragma SQLite, jumlah meta-tool, dan daftar item "belum dispesifikasi".

> **ADDENDUM (hardening pass, schema v5):** Dokumen ini adalah snapshot audit
> point-in-time dan beberapa temuannya sudah usang — mis. `src/` kini jauh
> lebih besar dari 1.008 baris, upstream connector/HTTP transport/auth sudah
> diimplementasikan, dan jumlah meta-tool aktif adalah **7** (`manage_server`
> ditambah; `load_skill` tetap ditunda). Untuk status terkini lihat
> `STATUS.md` dan `docs/GATEWAY.md`.

---

## 1. Peta Drift Versi Dokumen (v2.2 vs v2.1)

Dokumen mengklaim **DRAFT v2.2** di header tetapi masih membawa footer dan judul internal v2.1. Pemetaan lengkap:

| Lokasi | Klaim Versi | Baris | Status |
|---|---|---|---|
| Judul dokumen | `DRAFT v2.2` | 1 | ✅ Konsisten |
| Status header | `DRAFT v2.2 (Hasil Rekonsiliasi Sprint 0 Hari 1 & Hari 2)` | 4 | ✅ Konsisten |
| Keputusan arsitektur | `Keputusan Arsitektur v2.2` | 23 | ✅ Konsisten |
| Judul §4 | `Topologi Arsitektur v2.1 (Single-Process TypeScript)` | 168 | ⚠️ **DRIFT — masih v2.1** |
| Footer dokumen | `Dokumen ini berstatus DRAFT v2.1` | 420 | ⚠️ **DRIFT — masih v2.1** |
| Komentar kode `schema.ts` | `-- Skema v2.1` | 38 | ⚠️ **DRIFT — masih v2.1** |

**Tindakan yang direkomendasikan:**
1. Footer baris 420 harus diubah menjadi `DRAFT v2.2` (sisa kalimat footer sudah benar).
2. Judul §4 baris 168 harus diperbarui ke `v2.2` — topologinya memang sudah mencerminkan keputusan v2.2 (single-process, tanpa 9 container).
3. Komentar `src/db/schema.ts:38` `// Skema v2.1` harus diganti `// Skema v2.2` agar sinkron dengan dokumen.

### Drift angka internal tambahan (di luar pertanyaan versi):
- **§6.2 baris 344** masih memakai nomenklatur lama: *"Audit System Instructions (128K Token)"* dan *"52 berkas skills"* — bertentangan dengan §2.9 baris 141–143 yang menetapkan 67 berkas `SKILL.md` dan porsi skill di prompt hanya 1.735 token. Judul §6.2 dan frasa "40+ domain skills" (baris 346) perlu direkonsiliasi ke angka v2.2.

---

## 2. WAL / Journal Mode — Spec Tidak Menyebut, Implementasi Memakai

**Temuan:**
- Dokumen §5 (baris 232–328) hanya menyatakan `SQLite 3 (better-sqlite3)` embedded dan menampilkan DDL. **Tidak ada satu pun pragma journal/mode yang dispesifikasi** di seluruh dokumen (grep `WAL|journal|synchronous` → 0 hasil di `TECH_STACK_FINAL.md`).
- Implementasi `src/db/schema.ts:33–36`:
  ```ts
  // WAL mode for concurrency and performance
  db.pragma('journal_mode = WAL');
  db.pragma('synchronous = NORMAL');
  db.pragma('foreign_keys = ON');
  ```

**Implikasi:**
- WAL adalah keputusan implementasi yang **benar secara teknis** (daemon single-process dengan read concurrent dari admin UI + gateway writer), tetapi tidak terdokumentasi → risiko drift: developer/PMI tidak tahu WAL disengaja, dan file `omnigate.db-wal`/`omnigate.db-shm` muncul tanpa penjelasan di backup policy (relevan dengan §2.4 larangan secret di DB — WAL juga harus masuk cakupan proteksi backup).
- `synchronous = NORMAL` dan `foreign_keys = ON` juga belum dispesifikasi.

**Rekomendasi:** tambahkan satu paragraf di §5 "Pragmas wajib" — `journal_mode=WAL`, `synchronous=NORMAL`, `foreign_keys=ON` — beserta catatan bahwa backup harus memakai `VACUUM INTO` / checkpoint, bukan copy file `.db` mentah.

---

## 3. Meta-Tool Count — Inkonsistensi Internal + Drift Spec vs Kode

### 3.1 Hitungan di dokumen (7 meta-tools, termasuk `load_skill`)

| Lokasi | Daftar | Jumlah |
|---|---|---|
| §3 Scope baris 155 | `invoke_read`, `invoke_write`, `invoke_destructive` + `search_tools` + `describe_tool` + `load_skill` + `read_artifact` | **7** |
| §4 Diagram baris 185–192 | `search_tools`, `describe_tool`, `invoke_read`, `invoke_write`, `invoke_destructive`, `load_skill`, `read_artifact` | **7** |
| §7 Sprint 2 baris 394 | `"Implementasi 7 meta-tools"` eksplisit mencantumkan `load_skill` | **7** |

### 3.2 Kontradiksi internal
- **§2.9 baris 140–147** menetapkan `load_skill` **DITUNDA** ("Status: DITUNDA. Meta-tool `load_skill` ditunda dari implementasi aktif hingga evaluasi selesai"), namun §3, §4, dan §7 Sprint 2 tetap menuliskannya sebagai bagian scope aktif dan menjanjikan "7 meta-tools". Ini inkonsistensi langsung: dokumen yang sama menyatakan fitur ditunda DAN menjadwalkannya di sprint.

### 3.3 Drift spec vs implementasi
- `src/mcp/server.ts:27–115` mengekspos **hanya 6 meta-tools**: `search_tools`, `describe_tool`, `invoke_read`, `invoke_write`, `invoke_destructive`, `read_artifact`. **`load_skill` tidak ada** — handler `CallToolRequestSchema` (baris 119–180) juga tidak mengenalinya → `Unknown tool` error.
- Implementasi (6) justru selaras dengan **keputusan §2.9**, bukan dengan §3/§4/§7 (7). Tabel `skills` tetap dibuat di `schema.ts:84–93` (siap untuk masa depan), tapi tidak ada jalur runtime.

**Rekomendasi:**
1. §3 baris 155, §4 diagram baris 191, dan §7 Sprint 2 baris 394 harus ditandai `load_skill` sebagai `[DITUNDA — §2.9]` atau jumlahnya dikoreksi menjadi "6 meta-tools aktif + 1 deferred".
2. Klaim "7 meta-tools" di Sprint 2 harus direvisi — acceptance criteria sprint saat ini akan gagal jika `load_skill` tidak diimplementasikan.

---

## 4. Daftar Item "Belum Dispesifikasi"

Berikut parameter/keputusan yang **tidak dispesifikasi di dokumen** namun diperlukan implementasi (atau sudah diasumsikan implisit oleh kode):

| # | Item | Status di spec | Status di kode |
|---|---|---|---|
| 1 | **Konstanta `k` RRF** | §4 baris 200 menyebut "Reciprocal Rank Fusion (RRF)" dan §6.5 baris 362 menyebut spike `BM25 + ONNX + RRF`, tetapi **tidak ada formula/konstanta `k`** (tipikal `k=60`) maupun bobot lexical-vs-semantic | `src/retrieval/engine.ts` **tidak punya RRF sama sekali** — hanya MiniSearch BM25 (`search()` baris 55–70). Tidak ada lane semantik/ONNX. Spek menjanjikan hybrid, kode baru lexical-only. |
| 2 | **Library deteksi MIME/magic bytes** | §2.2 baris 59 mewajibkan "Deteksi magic bytes / MIME type" untuk konten non-teks; §4 baris 207 mengulang "Binary MIME Detector". **Tidak ada library yang dispesifikasi** (mis. `file-type`, `mime-sniff`, tabel magic manual) | `src/governor/output.ts:44` hanya menerima `mimeTypeHint` string dari caller — **tidak ada deteksi magic bytes**; parameter `isBinary` di `saveArtifact` (baris 27,37) tidak pernah dipanggil dengan `true`. Deteksi biner praktis belum ada. |
| 3 | **Autentikasi HTTP upstream** | §5 tabel `servers` punya kolom `url` untuk `streamable-http`, tetapi dokumen **tidak dispesifikasi** bagaimana kredensial upstream HTTP dikirim (header `Authorization`? env var? OAuth? per-server secret mapping) | Tidak ada transport upstream sama sekali di `src/` — hanya facade meta-tool; `upstreamExecutor` di-inject (`server.ts:10`). Keputusan auth upstream masih terbuka. |
| 4 | **Daftar pinned tools** | §2.1 baris 50 menyebut "10–15 tool harian" direct passthrough; §3 baris 156 "Pinned tools passthrough". **Tidak ada kriteria seleksi, daftar tool, atau mekanisme kurasi** (siapa memilih, kapan refresh) | `schema.ts:77` punya `is_pinned INTEGER DEFAULT 0`; `gateway.ts:72,109` menerima `isPinned` — plumbing ada, **daftar isi tidak ada**. |
| 5 | **Embedding runtime & format blob** | §2.7/§2.6 dispesifikasi model kandidat + 512-token cap, §5 `embedding BLOB` "Float32Array 384 dimensions". **Tidak dispesifikasi**: serialisasi blob (endian, layout array), quantisasi INT8 vs FP32 saat penyimpanan, dan apakah embedding disimpan per-tool di DB atau dihitung on-demand | `schema.ts:80,91` punya kolom `embedding BLOB` tapi **tidak ada kode yang menulis/membacanya** — `@huggingface/transformers` belum ada di dependency. |
| 6 | **Synchronous / busy_timeout SQLite** | (terkait §2) — WAL dispesifikasi implisit di kode saja | `schema.ts:35` `synchronous=NORMAL` tanpa busy_timeout; concurrent writer dari daemon + reader admin bisa `SQLITE_BUSY` — belum dispesifikasi di spec. |
| 7 | **Error code taxonomy** | §2.1 mendefinisikan `E_TIER_VIOLATION_READ_ONLY` / `E_TIER_VIOLATION_WRITE_ONLY`; `output.ts:108,115` menambah `E_INVALID_ARTIFACT_ID`, `E_SECURITY_PATH_TRAVERSAL`, `E_SECURITY_INVALID_FILE`. **Tidak ada katalog error code resmi** — tidak jelas mana yang kontrak publik | `gateway.ts` dan `output.ts` melempar error string ad-hoc; tidak ada enum/registry. |
| 8 | **TTL enforcement artifacts** | §2.2 baris 63 "Background cleaner secara berkala" — **interval pembersihan tidak dispesifikasi** | `output.ts:144 cleanExpiredArtifacts()` ada, tetapi tidak ada scheduler/interval yang memanggilnya di `src/index.ts`. |

---

## 5. Ringkasan Temuan

| # | Temuan | Severity | Lokasi |
|---|---|---|---|
| 1 | Footer `DRAFT v2.1` + judul §4 `v2.1` + komentar `Skema v2.1` bertentangan dengan header v2.2 | Medium | doc:168,420; schema.ts:38 |
| 2 | §6.2 masih pakai angka lama "128K token / 52 skills" vs §2.9 (67 skills, 1.735 token) | Medium | doc:344–346 |
| 3 | WAL pragma (`journal_mode=WAL`, `synchronous=NORMAL`, `foreign_keys=ON`) dipakai di kode tapi tidak dispesifikasi | Low–Medium | schema.ts:33–36 vs doc §5 |
| 4 | `load_skill`: spec §3/§4/§7 klaim 7 meta-tools aktif, §2.9 menunda, kode hanya expose 6 | **High** | doc:155,191,394,146; server.ts:27–115 |
| 5 | RRF tanpa konstanta `k` + kode belum punya lane semantik/RRF sama sekali | High | doc:200,362; engine.ts |
| 6 | MIME magic-byte detection diwajibkan spec tapi library tidak dispesifikasi dan kode tidak mengimplementasikan | High | doc:59,207; output.ts:44 |
| 7 | Auth upstream HTTP, daftar pinned tools, format embedding blob, katalog error code, interval artifact cleaner — semua belum dispesifikasi | Medium | doc §2.1/§5; schema.ts, gateway.ts |

**Verdict:** Dokumen v2.2 secara substansi sudah mengoreksi arsitektur (single-process), tetapi **belum dilakukan pass rekonsiliasi versi internal** (v2.1 footer/judul) dan **belum sinkron dengan implementasi Sprint-awal** pada 4 titik keras: meta-tool count, RRF/embedding, MIME detection, dan pragma WAL. Rekomendasi: terbitkan v2.3 minor yang menutup semua item §4 dokumen ini sebelum Sprint 1 GO.
