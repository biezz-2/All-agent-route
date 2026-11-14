# SPRINT 0 CLOSURE — Dokumen Penutupan & Decision Record

Tanggal: 2026-11-13. Sumber kebenaran detail: `SPRINT0_STATE.md` (Bagian 1–10).
Dokumen ini menutup Sprint 0 investigasi MCP Stack & OmniGate All-Agent-Route
pada fork `hermes_search_fix/` (worktree `All-Agent-Route-wt/E3`, branch `agent/E3`).

---

## 1. Ringkasan Sprint

Sprint 0 mengukur apakah gateway OmniGate All-Agent-Route diperlukan di depan
Hermes, atau apakah perbaikan pada `tool_search` native sudah cukup. Data
terverifikasi dari wire dump, `state.db`, cache schema, dan replay historis
menunjukkan Hop 2 (`tools` dari Hermes ke LLM) jauh di bawah anggaran, sehingga
gateway ditolak dan proyek berputar menjadi perbaikan search native Hermes
(`hermes_search_fix/`). Empat mekanisme perbaikan dikembangkan dengan TDD
(test-gagal-dulu) dan divalidasi silang 5-fold berbasis sesi pada dev set bersih.
Test set bersih dibangun tetapi **sengaja belum dievaluasi** sebagai gerbang
decision sebelum test.

## 2. Verdict: NO-GO OmniGate (final untuk gateway)

| Parameter pre-registered | Hasil terukur | Ambang | Keputusan |
| :--- | :--- | :--- | :--- |
| Hop 2 (`tools` ke LLM) | **12.817 token cl100k** (non-interaktif, 313 deferred); 9.921 token pada capture tanpa MCP | <= 25K token | Terpenuhi — prefiks murah |
| Recall@5 (dev bersih) | **59,3% primary / 64,8% session** | >= 0,85 (85%) | **Tidak terpenuhi** |

Sesuai aturan keputusan pre-registered (`SPRINT0_STATE.md` Bagian 1), karena Hop 2
jauh di bawah ambang tetapi Recall@5 di bawah 0,85, **konsekuensi final adalah
NO-GO OmniGate gateway**. Arsitektur native Hermes dengan `tool_search` lazy
sudah optimal dari sisi token; bottleneck yang tersisa adalah kualitas recall
pencarian — dan itu menjadi domain proyek pivot `hermes_search_fix/`, bukan
gateway.

## 3. Hasil Pivot `hermes_search_fix/` (angka defensible)

Empat mekanisme, satu commit per mekanisme, TDD (`8 passed`), validasi silang
5-fold berbasis sesi pada **dev-91 (47 sesi, mekanis penuh tanpa filter)**:

| Tahap | Primary R@5 | Session R@5 | MRR primary |
| :--- | :--- | :--- | :--- |
| Baseline tanpa patch | 37,4% | 42,9% | 0,2639 |
| + relaxed_gate (Hari 5) | 47,2% | 51,6% | 0,3137 |
| + 4a `name_weight` | 52,8% | 58,2% | 0,3771 |
| + 4b `server_routing` | 58,2% | 62,6% | 0,4005 |
| + 4c `consistent_stemming` | 57,1% | 62,6% | 0,3974 |
| **+ 4d `empty_fallback` (final, Hari 6)** | **59,3%** (CV `58,7% ± 11,2%`) | **64,8%** (CV `64,2% ± 10,9%`) | **0,4194** |

Metrik tambahan:

- **Tingkat kosong pada shadow replay 180 sub-query historis** (katalog penuh
  558 tool): runtime historis `31,11%` kosong -> pencarian lama `29,44%` ->
  patch Hari 5 `5,00%` -> **patch Hari 6 lengkap `0,56%` (1/180), by-construction
  jauh di bawah target `< 10%`**.
- **Diagnostik subset dev intent-aligned (`n=68/91`)**: item di mana runtime
  historis kosong/terputus lalu agent memanggil tool tak-terkait di turn
  otonom kemudian. Primary R@5 naik `50,0% -> 77,9%`, Session R@5 `57,4% -> 85,3%`.
  Artinya sebagian gap recall dev-91 disebabkan label noise historis, bukan
  murni kelemahan retrieval.

**Status evaluasi test set: BELUM dievaluasi.** `eval_test_clean_50.json`
(`SHA-256: 046ffdbf82fb05a8d08969e072c1d622d5b753020f645ee29dca374cc044a26e`,
44 item lintas 23 sesi) sama sekali belum dijalankan retrieval. Tidak ada
angka recall test yang sah untuk dilaporkan; angka dev di atas **bukan**
estimasi test.

## 4. Decision Record — Keputusan Terbuka untuk Manusia

Sprint 0 berhenti di gerbang sebelum evaluasi test sesuai rencana. Dua opsi
terbuka:

### Opsi (a): Jalankan evaluasi final sekali-jalan pada test set

- **Target**: `benchmarks/sprint0/eval_test_clean_50.json`
  (`SHA-256: 046ffdbf…44a26e`; 44 item / 23 sesi; split per sesi,
  `cross_split_session_overlap = 0`).
- **Protokol (pre-registered, tidak boleh diubah)**:
  1. **Tanpa tuning**: konfigurasi flag `hermes_search_fix` dibekukan persis
     seperti pada hasil dev final (`name_weight` + `server_routing` +
     `consistent_stemming` + `empty_fallback`, `relaxed_gate=True`). Tidak ada
     iterasi parameter setelah melihat hasil test.
  2. **Satu run**: retrieval dijalankan tepat satu kali; tidak ada retry,
     tidak ada subset filtering, tidak ada label-mode selection.
  3. **Laporkan apa adanya**: metrik primary/secondary, R@1/3/5, MRR, dan
     empty-rate dilaporkan apa adanya — termasuk jika lebih buruk dari dev.
     Tidak ada "tweak terakhir".
- **Prasyarat wajib sebelum opsi (a)**:
  - **Perbaiki cross-split query overlap dulu**: split saat ini per-*sesi*
    (`cross_split_session_overlap = 0`), tetapi query yang hampir identik
    dapat muncul di dev dan test dari sesi berbeda. Sebelum test dievaluasi,
    wajib diukur dan ditutup overlap pada level *query* (exact + near-dup
    lintas split, misal Jaccard/edit-ratio seperti dedup intra-sesi), dengan
    item test yang overlap dipindah/dibuang dan hash test dihitung ulang
    sebelum commit evaluasi.
- **Konsekuensi**: menghasilkan angka test yang sah dan dapat dipertanggung-
  jawabkan untuk keputusan lanjutan (lanjutkan fork / upstream patch / arsip).

### Opsi (b): Tutup sprint tanpa evaluasi test dan bekukan fork

- **Isi**: sprint ditutup apa adanya; `hermes_search_fix/` dibekukan pada
  commit final (`a1e6cb5` atau commit penutup); `eval_test_clean_50.json`
  tetap utuh dan tidak dievaluasi; tidak ada klaim recall test.
- **Konsekuensi**: hemat waktu, tetapi keputusan berbasis hanya dev CV dan
  shadow replay historis; fork disimpan sebagai artefak yang bisa dihidupkan
  kembali bila dibutuhkan.

**Keputusan manusia**: pilih (a) atau (b). Rekomendasi analitis: (a) lebih
kuat secara evidensial, asalkan prasyarat overlap query lintas split benar-
-benar dibereskan dulu agar angka test tidak terkontaminasi.

## 5. Batasan & Catatan Integritas

- Riwayat git mengandung secret/PII dataset lama (daftar commit di
  `SPRINT0_STATE.md` Bagian 4); riwayat **tidak** ditulis ulang. Working tree
  `benchmarks/` sudah `0` temuan redaksi.
- `eval_test_clean_50.json` tidak boleh diubah sebelum evaluasi; file ini
  sengaja tidak disentuh oleh dokumen penutupan ini.
- Commit `c1a67d8` pernah melanggar NO-GO (implementasi platform padahal
  OmniGate ditolak); sudah di-revert pada `fd12ee6`.
