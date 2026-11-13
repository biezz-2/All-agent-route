# SPRINT 0 STATE (Single Source of Truth)

Dokumen ini adalah ringkasan keadaan resmi Sprint 0 investigasi MCP Stack & OmniGate All-Agent-Route.
Terakhir diperbarui: 2026-11-13 (Hari 6 — Butir 1, 2, 3 Selesai).

---

## 1. Aturan Keputusan Pre-Registered (Status Akhir: NO-GO OMNIGATE)

| Kondisi Hasil Pengukuran | Konsekuensi Keputusan | Status Evaluasi |
| :--- | :--- | :--- |
| **Hop 2 <= 25K token** DAN **Recall@5 >= 0.85** | **NO-GO OmniGate, final**. Arsitektur native Hermes optimal. | Menunggu hasil validasi silang berbasis sesi pada dev dan evaluasi sekali-jalan test set setelah gerbang Hari 6. |
| **Hop 2 <= 25K token**, TAPI **Recall@5 < 0.85** | **NO-GO OmniGate gateway**. Proyek berubah menjadi **perbaikan search Hermes** (`_gate_token` fix, bobot nama, routing server, stemming, fallback kosong). | **TERPENUHI (Hop 2 = 12.817 token cl100k pada wire dump nyata / 9.921 token tanpa MCP, jauh di bawah <= 25K token).** |
| **Hop 2 > 45K token** karena mode lazy non-aktif | Perbaiki config Hermes (`disabled_toolsets` atau aktifkan `tool_search`). | Tidak terpenuhi (mode lazy `tool_search` aktif secara default). |
| **Klien luar (Claude Code/Cursor)** kirim skema penuh | Pertimbangkan gateway tipis khusus klien tersebut. | Opsional di luar cakupan Hermes. |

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
  - `benchmarks/sprint0/eval_test_clean_50.json`: `phone_62`: **1**, `slack_user_id`: **3**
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
  - **Dev Set (`benchmarks/sprint0/eval_dev_clean_100.json`)**: **91 item** lintas **47 sesi** (`SHA-256: f17828d9ba2c07043467b8761d8b1a47a5ab17024d89a74060f5c633482f3c4c`).
  - **Test Set (`benchmarks/sprint0/eval_test_clean_50.json`)**: **44 item** lintas **23 sesi** (`SHA-256: 046ffdbf82fb05a8d08969e072c1d622d5b753020f645ee29dca374cc044a26e`). **TIDAK dievaluasi retrieval**.

---

## 6. Hari 6 — Butir 3: Replay Bayangan pada 180 Sub-Query Historis

- **Perbandingan Tingkat Hasil Kosong (Empty Rate)**:
  - **Runtime Historis di `state.db`**: **56 / 180 (`31,11%`)** kosong.
  - **Pencarian Lama (`relaxed_gate=False`, Katalog 445 Tool)**: **67 / 180 (`37,22%`)** kosong.
  - **Patch Hari 5 (`relaxed_gate=True`, Katalog 445 Tool)**: **20 / 180 (`11,11%`)** kosong (**47 sub-query membaik dari kosong menjadi berisi hasil**).
- **Analisis 20 Sub-Query yang Masih Kosong di Patch Hari 5 & Kasus Memburuk/Bising**:
  - **13 dari 20 sub-query kosong** adalah variasi query 5–6 kata seperti `"agent board update card status"` dan `"github security vulnerability scan code"`, di mana `required_terms = ceil(5 * 0.7) = 4` membuat `min_loose = max(2, required_terms) = 4` tetap menolak tool Kanban/GitHub yang cocok 2–3 kata.
  - **7 dari 20 sub-query kosong** adalah query kata tunggal/eksternal dengan seluruh token `df=0` (`"whatsapp"`, `"discord"`, `"discord bot"`, `"scraper creator"`, `"minecraft"`, `"chunky"`).
  - **Contoh Memburuk/Bising (20 kasus)**: Ketika query berawalan server seperti `"composio social media"` atau `"composio tiktok"` memakai fallback longgar tanpa *server prefix routing*, kandidat dari server lain (`canva`, `figma`) masuk ke top-5, atau `composio_search_tools` terdorong keluar dari top-5 (rank 6) akibat penalti panjang dokumen BM25.

---

## 7. Checklist Status Hari 6

- [x] Butir 1 (KEAMANAN): Pindai seluruh file tercommit & riwayat git, laporkan jumlah temuan per file & daftar commit tanpa nilai secret, perbaiki redaksi (`redactor.py` + `test_redaction.py`), redaksi working tree (`day6_step1_security_scan_and_redact.py`).
- [x] Butir 2 (DATA EVAL): Bangun ulang `dev` (91 item / 47 sesi) dan `test` (44 item / 23 sesi) dengan aturan mekanis yang sama, split per SESI (`overlap = 0`), gabung query hampir-kembar dalam sesi yang sama, label utama = MCP tool pertama di turn yang sama, label sekunder = himpunan tool sesi, hitung hash test (`046ffdbf82fb05a8d08969e072c1d622d5b753020f645ee29dca374cc044a26e`) & commit sebelum evaluasi (`day6_step2_rebuild_eval_data.py`).
- [x] Butir 3 (REPLAY BAYANGAN): Jalankan 180 sub-query historis pada pencarian lama (`37,22%` kosong / runtime `31,11%` kosong) vs patch Hari 5 (`11,11%` kosong); laporkan contoh membaik & memburuk (`day6_step3_shadow_replay.py`).
- [ ] Butir 4 (PERBAIKAN): Satu commit per mekanisme di `hermes_search_fix/` dengan tes gagal dulu: (a) bobot field nama / nama persis, (b) routing awalan server, (c) stemming konsisten nama tool, (d) fallback saat kosong -> `composio_search_tools` + daftar grup server; evaluasi validasi silang berbasis sesi pada dev.
- [ ] Butir 5 (LISTING): Hitung offline token bentuk `"full"` jika `listing_max_tokens` dinaikkan; periksa apakah array `tools` termasuk prefiks yang di-cache (`cache_read`).
- [ ] Butir 6 (TURN-1): Ambil sampel `usage.prompt_tokens` dari sesi 7 hari terakhir (bukan April).
