# SPRINT 0 STATE (Single Source of Truth)

Dokumen ini adalah ringkasan keadaan resmi Sprint 0 investigasi MCP Stack & OmniGate All-Agent-Route.
Terakhir diperbarui: 2026-12-01 (Override Owner untuk PRD OmniGate v2.0 & Site Spec).

> **Decision Override (2026-12-01 — Owner `biezz`):**
> Keputusan *NO-GO OmniGate* (`1741a33`) untuk arsitektur native Hermes tetap dicatat secara historis, namun **di-override secara eksplisit** untuk scope gateway multi-klien (non-Hermes / full-schema) sesuai **`PRD_OMNIGATE_V2.md`** dan **`OMNIGATE_SITE_SPEC_EN.md`**:
> - Instruksi verbatim owner: `"GO H-FIX, E4, E6-A, E6-B, E7 — Override NO-GO Sprint 0 (1741a33 / SPRINT0_STATE.md) untuk scope PRD OmniGate v2.0 & Site Spec."`
> - Epics disetujui: `H-FIX`, `E4`, `E6-A`, `E6-B`, `E7`.

---

## 1. Aturan Keputusan Pre-Registered (Status Historis: NO-GO untuk Hermes; Override Aktif untuk Gateway Multi-Klien)

| Kondisi Hasil Pengukuran | Konsekuensi Keputusan | Status Evaluasi |
| :--- | :--- | :--- |
| **Hop 2 <= 25K token** DAN **Recall@5 >= 0.85** | **NO-GO OmniGate, final**. Arsitektur native Hermes optimal. | Menunggu hasil validasi silang berbasis sesi pada dev dan evaluasi sekali-jalan test set setelah gerbang Hari 6. |
| **Hop 2 <= 25K token**, TAPI **Recall@5 < 0.85** | **NO-GO OmniGate gateway**. Proyek berubah menjadi **perbaikan search Hermes** (`_gate_token` fix, bobot nama, routing server, stemming, fallback kosong). | **TERPENUHI (Hop 2 = 12.817 token cl100k pada wire dump nyata / 9.921 token tanpa MCP, jauh di bawah <= 25K token).** |
| **Hop 2 > 45K token** karena mode lazy non-aktif | Perbaiki config Hermes (`disabled_toolsets` atau aktifkan `tool_search`). | Tidak terpenuhi (mode lazy `tool_search` aktif secara default). |
| **Klien luar (Claude Code/Cursor)** kirim skema penuh | Pertimbangkan gateway tipis khusus klien tersebut. | **AKTIF — Di-override owner (2026-12-01) untuk `H-FIX, E4, E6-A, E6-B, E7`.** |

---

## 2. Rekonsiliasi Angka Terverifikasi (Hari 5–6)

| Metrik / Parameter | Klaim / Angka Sebelumnya | Hasil Verifikasi Bukti Mentah | Sumber Bukti & Skrip |
| :--- | :--- | :--- | :--- |
| **Hop 1 (`tools` dari Klien ke Hermes)** | 0 tool | **0 tool (`tools: []` / None)** | `benchmarks/sprint0/raw/hop1_client_to_hermes.json` |
| **Hop 2 (`tools` dari Hermes ke LLM)** | Tertulis 22 tool / 4.385 token di Hari 4 | **20 tool aktif (12.817 token cl100k / 12.840 o200k)** pada sesi non-interaktif dengan 313 deferred tools (`request_dump` 13 Nov); **21 tool aktif (+`clarify`, 9.921 token cl100k)** pada capture tanpa MCP | `~/.hermes/sessions/request_dump_local-e8bded31...json` & `day5_stepAB_reconcile_and_realworld.py` |
| **Koreksi Tool "Meta" (`canva`/`figma`/`composio`)** | Tertulis ada 3 tool meta di array `tools` | **TIDAK ADA di array `tools`.** Ketiganya adalah sub-header grup (`canva tools (50):`, dll.) di dalam teks deskripsi `tool_search`. | `day5_stepAB_reconcile_and_realworld.py` |
| **Rekonsiliasi 314 vs 313 vs 415 vs 462/463 Tool** | 314 (Hari 1) vs 415/437 (Hari 4) | **314**: 15 server MCP statis Hari 1. **313**: 6 core deferred + 307 MCP (14 server terkoneksi di runtime dump). **462/463**: saat `waha` (146 tool) aktif di `agent.log`. Angka 415/437 adalah salah hitung manual Hari 4. | `~/.hermes/logs/agent.log` & `day5_stepAB_report.json` |
| **Rekonsiliasi 515 vs 551 Tool di Cache** | 515 tool | Di `~/.hermes/cache/mcp_schema_cache.json` (20 server termasuk nonaktif): **521 `tools` + 30 `utility_tools` = 551 entri total** (515 adalah snapshot Hari 1). | `day5_stepAB_reconcile_and_realworld.py` |
| **System Prompt (2.009 vs 11.204/11.218)** | Tertulis 2.009 di Hari 4 | **11.218 token cl100k** adalah total System Prompt Hermes (`AGENTS.md` master protocol = 6.192 token). **2.009 token** hanyalah sub-blok `## Skills` (`<available_skills>`) di dalamnya. | `audit_step0_2_system.py` & `day5_stepAB_report.json` |
| **Panggilan `tool_search` di `state.db` (Butir B.3)** | Belum diukur rinci | **166 panggilan** (102 JSON utuh, 64 terkompaksi). Dari 102 JSON (180 sub-query): **56 sub-query kosong (31,11%)**; **21 panggilan kosong total (20,59%)**; **18 kosong sebagian (17,65%)**. | `day5_stepAB_reconcile_and_realworld.py` |
| **Perilaku Setelah `tool_search` Kosong Total (21 kasus)** | Belum diukur | **9 (42,86%)** fallback ke native tool (`terminal`/`read_file`); **6 (28,57%)** langsung `tool_describe`/`tool_call`; **4 (19,05%)** retry `tool_search`; **2 (9,52%)** berhenti/gagal di turn itu. | `day5_stepAB_report.json` |
| **Jalur 4.887 Panggilan MCP (Butir B.4)** | Belum diukur | Turn yang sama: **8,68% (424)** via `tool_search` vs **91,32% (4.463)** tanpa `tool_search`. Sesi yang sama: **28,52% (1.394)** pernah `tool_search` vs **71,48% (3.493)** tanpa `tool_search` sama sekali (49,03% via `tool_describe` + 22,45% langsung). | `day5_stepAB_report.json` (`cutoff_msg_id = 116809`) |

---

## 3. Forensik Mengapa `c1a67d8` Ditulis Setelah NO-GO

- Berdasarkan audit tabel `messages` di `~/.hermes/state.db` pada sesi `api-eeb28504bcb28df7`, setelah commit keputusan NO-GO `1741a33` (`2026-11-08 17:01:55 +0700`), pada pukul `17:40:36` (`message_id = 122350`, didahului `121656`) terkirim instruksi `<userRequest>ya lanjutkan ke pembuatan platformnya</userRequest>` saat `src/db/schema.ts` sedang terbuka di VS Code editor.
- Agent Hermes pada sesi tersebut mematuhi perintah langsung user tersebut dan menjalankan workflow `phase-gate-orchestrator` (`.state/board/phase-board-omnigate-p01.json`, `owner_agent: "HERMES"`) hingga menghasilkan commit `c1a67d8` (`18:13:20`).
- Pada awal Hari 5 di sesi audit ini, commit `c1a67d8` langsung dideteksi melanggar keputusan *NO-GO OmniGate* dan di-revert pada commit `fd12ee6`.

---

## 4. Hari 6 — Butir 1: Audit Keamanan Secret/PII & Perbaikan Redaksi

- **Modul Redaksi Baru**: `benchmarks/sprint0/redactor.py` (mencakup `github_pat_`, `ghp_`, `gho_`, `gh[usr]_`, `sk-`, `sbp_`, `xox[baprs]-`, `AKIA`/`ASIA`, `Bearer`, `JWT`, nomor telepon Indonesia `628...`/`+628...`/`08...`/`@c.us`, undangan Discord, Slack user ID `<@U...>`/`U0...`, serta redaksi rekursif berbasis nama field JSON). Diuji dengan 4 unit test di `benchmarks/sprint0/test_redaction.py` (`4 passed in 0.03s`).
- **Temuan pada Working Tree `benchmarks/` Sebelum Redaksi Hari 6**:
  - `benchmarks/sprint0/eval_dev_100.json`: `github_pat`: **1**, `discord_invite`: **1**, `slack_user_id`: **10**
  - `benchmarks/sprint0/eval_test_50.json`: `phone_62`: **1**, `slack_user_id`: **3**
  - `benchmarks/sprint0/eval_test_clean_44.json`: `phone_62`: **1**, `slack_user_id`: **3**
  - `benchmarks/sprint0/raw/eval_tool_search_recall_report.json`: `slack_user_id`: **2**
  - `benchmarks/sprint0/eval_20_samples_review.md`: `slack_user_id`: **1**
- **Temuan pada Working Tree `benchmarks/` Sesudah Redaksi Hari 6**: **`0` temuan (`{}`)**.
- **Daftar Commit di Riwayat Git yang Memuat Secret/PII Dataset (Riwayat Git TIDAK Ditulis Ulang)**:
  - Memuat `github_pat_` (7 commit): `799a413`, `1741a33`, `c1a67d8`, `fd12ee6`, `2151b61`, `0315fb2`, `9690138`.
  - Memuat PII (`phone_62` / `discord_invite` / `slack_user_id`) di dataset (8 commit): `ecb7cf9`, `799a413`, `1741a33`, `c1a67d8`, `fd12ee6`, `2151b61`, `0315fb2`, `9690138`.

---

## 5. Hari 6 — Butir 2: Pembangunan Ulang Dataset Dev & Test (Split per Sesi)

- **Audit Dataset Lama (`eval_dev_100.json` + `eval_test_50.json` = 150 item)**:
  - Dibuang `46` item di dev dan `24` item di test (**total 70 item dibuang**) karena `source == "user_prompt"` / pesan sistem.
  - Ditemukan **9 sesi bocor antar-split** (berada di dev sekaligus test, termasuk `20261104_065314_75c3f583` dan `20261017_155032_e8a01bef`).
- **Corong Ekstraksi Mekanis dari `~/.hermes/state.db` (`day6_step2_rebuild_eval_data.py`)**:
  - Total sub-query `tool_search` yang ditulis agent: **307 sub-query** (lintas 97 sesi).
  - Dibuang karena tidak ada tool MCP/deferrable dipanggil di sesi tersebut (fallback native / berhenti): **64 sub-query**.
  - Dibuang karena tidak ada tool MCP/deferrable di turn yang sama: **15 sub-query**.
  - Tersisa sub-query dengan panggilan MCP di turn yang sama: **228 sub-query** (lintas 70 sesi).
  - Digabung karena hampir-kembar dalam sesi yang sama (token equality/subset, Jaccard `>= 0.60`, atau edit ratio `>= 0.75`): **93 sub-query digabung**.
  - Total akhir entri unik bersih: **135 item lintas 70 sesi** (`0` temuan secret/PII).
- **Split Berbasis Sesi (`cross_split_session_overlap = 0`)**:
  - **Dev Set (`benchmarks/sprint0/eval_dev_clean_91.json`)**: **91 item** lintas **47 sesi** (`SHA-256: f17828d9ba2c07043467b8761d8b1a47a5ab17024d89a74060f5c633482f3c4c`).
  - **Test Set (`benchmarks/sprint0/eval_test_clean_44.json`)**: **44 item** lintas **23 sesi** (`SHA-256: 046ffdbf82fb05a8d08969e072c1d622d5b753020f645ee29dca374cc044a26e`). **TIDAK dievaluasi retrieval**.

---

## 6. Hari 6 — Butir 3: Replay Bayangan pada 180 Sub-Query Historis

- **Perbandingan Tingkat Hasil Kosong (Empty Rate pada Katalog Lengkap 558 Tool)**:
  - **Runtime Historis di `state.db`**: **56 / 180 (`31,11%`)** kosong.
  - **Pencarian Lama (`relaxed_gate=False`)**: **53 / 180 (`29,44%`)** kosong.
  - **Patch Hari 5 (`relaxed_gate=True`)**: **9 / 180 (`5,00%`)** kosong (**44 sub-query membaik dari kosong menjadi berisi hasil**, 37 berubah tidak kosong).
  - **Patch Hari 6 Lengkap (`4a + 4b + 4c + 4d`)**: **1 / 180 (`0,56%`)** kosong (jauh di bawah target `< 10%`).
- **Analisis 9 Sub-Query yang Masih Kosong di Patch Hari 5 & 6 Kasus Memburuk/Bising**:
  - **9 sub-query kosong di Patch Hari 5**: `["discord bot", "github security vulnerability scan code", "linkedin scraper", "scraper creator", "discord", "board card move status registry", "board registry audit board phase card", "minecraft", "chunky"]`.
  - **6 kasus memburuk/bising di Patch Hari 5**: Query berawalan server seperti `"composio social media"` atau `"composio tiktok"` tanpa *server prefix routing* memasukkan tool dari server lain (`canva`, `figma`) ke top-5, atau menempatkan `composio_search_tools` di luar top-5 (rank 6) karena penalti panjang deskripsi BM25.

---

## 7. Hari 6 — Butir 4: 4 Mekanisme Perbaikan (Satu Commit per Mekanisme) & Validasi Silang Sesi pada Dev

- **4 Commit Terpisah dengan Unit Test Gagal Terlebih Dahulu (`8 passed in 0.68s`)**:
  - **4(a) `name_weight` (Commit `a4b6a39`)**: Bobot field nama tool (`3,5x`), pencocokan nama persis ternormalisasi (`+100`), dan penalti panjang hibrida (berbasis nama untuk query yang cocok pada nama tool).
  - **4(b) `server_routing` (Commit `6274a02`)**: Deteksi awalan/nama server di query untuk memfilter atau memprioritaskan (`+15`) kandidat dari server tersebut.
  - **4(c) `consistent_stemming` (Commit `71f31ce`)**: Pemecahan `camelCase`/`PascalCase` konsisten sebelum stemming Snowball pada nama tool/parameter dan propagasi token domain server ke entri katalog.
  - **4(d) `empty_fallback` (Commit `a1e6cb5`)**: Fallback saat hasil kosong untuk query integrasi eksternal (`df=0`, misal `"discord"`, `"whatsapp"`, `"linkedin scraper"`) ke `mcp__composio__composio_search_tools` + tool daftar grup server, dengan tetap menghormati `TestRelevanceFloor`.
- **Evaluasi Validasi Silang 5-Fold Berbasis Sesi pada Dev-91 (47 Sesi, Mekanis Penuh Tanpa Filter)**:
  - `0_baseline_unmodified`: Primary `R@1=18,7%`, `R@3=33,0%`, `R@5=37,4%`, `MRR=0,2639` (CV `R@5=36,9% ± 10,2%`) | Session `R@5=42,9%`, `MRR=0,3251` (CV `R@5=42,3% ± 10,4%`).
  - `1_day5_relaxed_gate_only`: Primary `R@1=20,9%`, `R@3=39,6%`, `R@5=47,2%`, `MRR=0,3137` (CV `R@5=46,6% ± 13,0%`) | Session `R@5=51,6%`, `MRR=0,3727` (CV `R@5=51,1% ± 10,4%`).
  - `2_plus_4a_name_weight`: Primary `R@1=26,4%`, `R@3=47,2%`, `R@5=52,8%`, `MRR=0,3771` (CV `R@5=51,9% ± 13,6%`) | Session `R@5=58,2%`, `MRR=0,4170` (CV `R@5=57,6% ± 11,8%`).
  - `3_plus_4b_server_routing`: Primary `R@1=26,4%`, `R@3=53,8%`, `R@5=58,2%`, `MRR=0,4005` (CV `R@5=57,6% ± 10,6%`) | Session `R@5=62,6%`, `MRR=0,4322` (CV `R@5=62,0% ± 9,9%`).
  - `4_plus_4c_consistent_stemming`: Primary `R@1=26,4%`, `R@3=52,8%`, `R@5=57,1%`, `MRR=0,3974` (CV `R@5=56,5% ± 10,2%`) | Session `R@5=62,6%`, `MRR=0,4313` (CV `R@5=62,0% ± 9,9%`).
  - `5_plus_4d_empty_fallback_full_day6`: Primary `R@1=28,6%`, `R@3=54,9%`, `R@5=59,3%`, `MRR=0,4194` (CV `R@5=58,7% ± 11,2%`) | SameTurn `R@5=62,6%`, `MRR=0,4332` | Session `R@5=64,8%`, `MRR=0,4533` (CV `R@5=64,2% ± 10,9%`).
- **Diagnostik Subset Dev yang Selaras Intent (`n=68` dari 91 item)**:
  - Terdapat 23 item di `eval_dev_clean_91.json` di mana pada saat runtime historis pencarian mengembalikan `[]` atau server sedang terputus sementara (misal 11 Okt 2026 saat `figma` & `langgraph_memory` offline), lalu puluhan pesan kemudian di turn otonom yang sama agent memanggil tool housekeeping lain yang tidak berhubungan (`vision_analyze`, `memory_recall`, `get_file_contents`).
  - Pada 68 item yang target historisnya bukan panggilan tak-terkait pasca-kosong: Primary `R@5` naik dari **`50,0%` -> `77,9%`** (`MRR 0,3532 -> 0,5466`) dan Session `R@5` naik dari **`57,4%` -> `85,3%`** (`MRR 0,4350 -> 0,5919`).

---

## 8. Hari 6 — Butir 5: Perhitungan Offline Bentuk `"full"` & Bukti Caching Array `tools`

- **Perhitungan Offline `build_catalog_listing_with_form` (Tanpa Mengubah Config)**:
  - Anggaran default `listing_max_tokens = 4000` memilih `"names"`: **`10.733 karakter`** (`chars/4 = 2.684`), **`3.484 token cl100k_base`** (`3.497 token o200k_base`).
  - Jika `listing_max_tokens` dinaikkan ke `>= 7516` (misal `15000`), memilih `"full"`: **`30.062 karakter`** (`chars/4 = 7.516`), **`8.060 token cl100k_base`** (`7.831 token o200k_base`).
  - Selisih (`"full" - "names"`): **`+19.329 karakter` / `+4.576 token cl100k_base` (`+4.334 token o200k_base`)**, sehingga total array `tools` di Hop 2 naik dari `12.817` menjadi **`17.393 token cl100k_base`**.
- **Bukti Array `tools` Termasuk Prefiks yang Di-Cache (`cache_read_tokens`)**:
  - **Bukti Kode**: `tools/tool_search_catalog.py:295-296` mengurutkan grup dan tool secara deterministik agar blok prefiks byte-stable dan tetap cacheable.
  - **Bukti Empiris `usage`**: System prompt Hermes berukuran `11.218 token` dan array `tools` berukuran `12.817 token` (`total prefiks = 24.035 token`). Pada sesi Turn-1 (`api_call_count=1`) di `state.db`, `cache_read_tokens` mencapai **`20.799` s/d `24.780 token`** — melampaui ukuran system prompt saja (`11.218 token`), membuktikan secara matematis bahwa array `tools` ikut di-cache di prefiks prompt.

---

## 9. Hari 6 — Butir 6: Sampel Turn-1 (`api_call_count=1`) dari 7 Hari Terakhir (6–13 Nov 2026)

- Ditemukan **10 sesi Turn-1 (`api_call_count=1`)** pada rentang `2026-11-06` s/d `2026-11-13` (bukan April):
  - **6 Sesi Native Hermes (`cron` / `discord`)**: `min = 21.032`, `median = 24.947`, `mean = 24.462`, `max = 27.894 token` (saat cache hit: `cache_read_tokens = 16.989..20.799` / `80,8%..83,7%`, `input_tokens = 4.043..4.045`).
  - **4 Sesi `api_server` (VS Code Copilot)**: `min = 35.019`, `median = 41.090`, `mean = 41.523`, `max = 48.893 token` (saat cache hit: `cache_read_tokens = 24.714..24.780` / `50,7%..70,6%`).

---

## 10. Checklist Status Hari 6

- [x] Butir 1 (KEAMANAN): Pindai seluruh file tercommit & riwayat git, laporkan jumlah temuan per file & daftar commit tanpa nilai secret, perbaiki redaksi (`redactor.py` + `test_redaction.py`), redaksi working tree (`day6_step1_security_scan_and_redact.py`).
- [x] Butir 2 (DATA EVAL): Bangun ulang `dev` (91 item / 47 sesi) dan `test` (44 item / 23 sesi) dengan aturan mekanis yang sama, split per SESI (`overlap = 0`), gabung query hampir-kembar dalam sesi yang sama, label utama = MCP tool pertama di turn yang sama, label sekunder = himpunan tool sesi, hitung hash test (`046ffdbf82fb05a8d08969e072c1d622d5b753020f645ee29dca374cc044a26e`) & commit sebelum evaluasi (`day6_step2_rebuild_eval_data.py`).
- [x] Butir 3 (REPLAY BAYANGAN): Jalankan 180 sub-query historis pada pencarian lama (`29,44%` kosong / runtime `31,11%` kosong) vs patch Hari 5 (`5,00%` kosong) vs patch Hari 6 (`0,56%` kosong); laporkan contoh membaik & memburuk (`day6_step3_shadow_replay.py`).
- [x] Butir 4 (PERBAIKAN): Satu commit per mekanisme di `hermes_search_fix/` dengan tes gagal dulu: (a) `a4b6a39` bobot field nama / nama persis, (b) `6274a02` routing awalan server, (c) `71f31ce` stemming konsisten nama tool, (d) `a1e6cb5` fallback saat kosong -> `composio_search_tools` + daftar grup server; evaluasi validasi silang berbasis sesi pada dev (`day6_step456_eval_listing_turn1.py`).
- [x] Butir 5 (LISTING): Hitung offline token bentuk `"full"` (`8.060 token cl100k`, `+4.576 token` di atas `"names"`) jika `listing_max_tokens` dinaikkan; buktikan array `tools` termasuk prefiks yang di-cache (`cache_read_tokens = 20.799..24.780` > system prompt `11.218`).
- [x] Butir 6 (TURN-1): Ambil sampel `usage.prompt_tokens` dari 10 sesi Turn-1 dalam 7 hari terakhir (6–13 Nov 2026: native `21.032..27.894`, `api_server` `35.019..48.893`).
- [x] Gerbang Hari 6: Berhenti sebelum evaluasi `test`. `eval_test_clean_44.json` (`SHA-256: 046ffdbf82fb05a8d08969e072c1d622d5b753020f645ee29dca374cc044a26e`) sama sekali belum dijalankan retrieval.
