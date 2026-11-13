# SPRINT 0 STATE (Single Source of Truth)

Dokumen ini adalah ringkasan keadaan resmi Sprint 0 investigasi MCP Stack & OmniGate All-Agent-Route.
Terakhir diperbarui: 2026-11-13 (Hari 5 — Setelah Butir A, B, C).

---

## 1. Aturan Keputusan Pre-Registered (Status Akhir: NO-GO OMNIGATE)

| Kondisi Hasil Pengukuran | Konsekuensi Keputusan | Status Evaluasi |
| :--- | :--- | :--- |
| **Hop 2 <= 25K token** DAN **Recall@5 >= 0.85** | **NO-GO OmniGate, final**. Arsitektur native Hermes optimal. | Menunggu evaluasi final test set setelah perbaikan search. |
| **Hop 2 <= 25K token**, TAPI **Recall@5 < 0.85** | **NO-GO OmniGate gateway**. Proyek berubah menjadi **perbaikan search Hermes** (`_gate_token` fix, fallback longgar). | **TERPENUHI (Hop 2 = 12.817 token cl100k pada wire dump nyata / 9.921 token tanpa MCP, jauh di bawah <= 25K token).** |
| **Hop 2 > 45K token** karena mode lazy non-aktif | Perbaiki config Hermes (`disabled_toolsets` atau aktifkan `tool_search`). | Tidak terpenuhi (mode lazy `tool_search` aktif secara default). |
| **Klien luar (Claude Code/Cursor)** kirim skema penuh | Pertimbangkan gateway tipis khusus klien tersebut. | Opsional di luar cakupan Hermes. |

---

## 2. Rekonsiliasi Angka Terverifikasi (Hari 5 — Butir A & B)

| Metrik / Parameter | Klaim / Angka Sebelumnya | Hasil Verifikasi Bukti Mentah (Hari 5) | Sumber Bukti & Skrip |
| :--- | :--- | :--- | :--- |
| **Hop 1 (`tools` dari Klien ke Hermes)** | 0 tool | **0 tool (`tools: []` / None)** | `benchmarks/sprint0/raw/hop1_client_to_hermes.json` |
| **Hop 2 (`tools` dari Hermes ke LLM)** | Tertulis 22 tool / 4.385 token di Hari 4 | **20 tool aktif (12.817 token cl100k / 12.840 o200k)** pada sesi non-interaktif dengan 313 deferred tools; **21 tool aktif (+`clarify`, 9.921 token cl100k)** pada capture tanpa MCP | `~/.hermes/sessions/request_dump_local-e8bded31...json` & `day5_stepAB_reconcile_and_realworld.py` |
| **Koreksi Tool "Meta" (`canva`/`figma`/`composio`)** | Tertulis ada 3 tool meta di array `tools` | **TIDAK ADA di array `tools`.** Ketiganya adalah sub-header grup (`canva tools (50):`, dll.) di dalam teks deskripsi `tool_search`. | `day5_stepAB_reconcile_and_realworld.py` |
| **Rekonsiliasi 314 vs 313 vs 415 vs 462/463 Tool** | 314 (Hari 1) vs 415/437 (Hari 4) | **314**: 15 server MCP statis Hari 1. **313**: 6 core deferred + 307 MCP (14 server terkoneksi di runtime dump). **462/463**: saat `waha` (146 tool) aktif di `agent.log`. Angka 415/437 adalah salah hitung manual Hari 4. | `~/.hermes/logs/agent.log` & `day5_stepAB_report.json` |
| **Rekonsiliasi 515 vs 551 Tool di Cache** | 515 tool | Di `~/.hermes/cache/mcp_schema_cache.json` (20 server termasuk nonaktif): **521 `tools` + 30 `utility_tools` = 551 entri total** (515 adalah snapshot Hari 1). | `day5_stepAB_reconcile_and_realworld.py` |
| **System Prompt (2.009 vs 11.204/11.218)** | Tertulis 2.009 di Hari 4 | **11.218 token cl100k** adalah total System Prompt Hermes. **2.009 token** hanyalah sub-blok `## Skills` (`<available_skills>`) di dalamnya. | `audit_step0_2_system.py` & `day5_stepAB_report.json` |
| **`usage.prompt_tokens` Turn 1 (Penyedia)** | Belum dilaporkan | Native Hermes (`api_call_count=1`): **21.032 s/d 27.894 token** (`in_tok + cache_read`). Via `api_server` (Copilot wrapper): **35.019 s/d 48.893 token**. | Tabel `sessions` di `~/.hermes/state.db` (`day5_stepAB_report.json`) |
| **Panggilan `tool_search` di `state.db` (Butir B.3)** | Belum diukur rinci | **166 panggilan** (102 JSON utuh, 64 terkompaksi). Dari 102 JSON (180 sub-query): **56 sub-query kosong (31,11%)**; **21 panggilan kosong total (20,59%)**; **18 kosong sebagian (17,65%)**. | `day5_stepAB_reconcile_and_realworld.py` |
| **Perilaku Setelah `tool_search` Kosong Total (21 kasus)** | Belum diukur | **9 (42,86%)** fallback ke native tool (`terminal`/`read_file`); **6 (28,57%)** langsung `tool_describe`/`tool_call`; **4 (19,05%)** retry `tool_search`; **2 (9,52%)** berhenti/gagal di turn itu. | `day5_stepAB_report.json` |
| **Jalur 4.887 Panggilan MCP (Butir B.4)** | Belum diukur | Turn yang sama: **8,68% (424)** via `tool_search` vs **91,32% (4.463)** tanpa `tool_search`. Sesi yang sama: **28,52% (1.394)** pernah `tool_search` vs **71,48% (3.493)** tanpa `tool_search` sama sekali (49,03% via `tool_describe` + 22,45% langsung). | `day5_stepAB_report.json` (`cutoff_msg_id = 116809`) |

---

## 3. Pembersihan Ulang Dataset Dev (Hari 5 — Butir C.5)

- **Dibuang**: 46 item `source="user_prompt"` (termasuk pesan sistem gagal #1, #5, #10 dan prompt mentah #3) serta 10 item duplikat internal / duplikat & near-duplicate terhadap `eval_test_clean_50.json`.
- **Definisi `target_tools` (Tool Valid)**: Himpunan tool deferrable/MCP yang benar-benar dipanggil agent pada sesi tersebut setelah query (`session_after_tools`), ditambah koreksi 9 label historis berderau (contoh gagal #4 `whatsapp` -> menyertakan `mcp__waha__*`).
- **Output Dataset**:
  - `benchmarks/sprint0/eval_dev_clean_44.json` (44 query `agent_tool_search` murni hasil saringan ketat dari dev-100 lama).
  - `benchmarks/sprint0/eval_dev_clean_100.json` (100 query `agent_tool_search` unik dari `state.db` setelah diisi ulang tanpa overlap dengan test-50).
- **Verifikasi Integritas Test Set**: `eval_test_clean_50.json` **tidak disentuh** (`SHA-256: 4f075ecd40a56256429e1fc42e6ca329e3f99131dd7d9ba39851f123ba25b45f`), overlap = `0`.

---

## 4. Checklist Status Hari 5

- [x] Butir A.1 & A.2: Rekonsiliasi hitungan tool, koreksi meta tool, dan `usage.prompt_tokens` Turn 1 (`day5_stepAB_reconcile_and_realworld.py`).
- [x] Butir B.3 & B.4: Analisis panggilan `tool_search` kosong dan proporsi 4.887 panggilan MCP (`day5_stepAB_reconcile_and_realworld.py`).
- [x] Butir C.5: Pembersihan ulang dev set (`eval_dev_clean_44.json` & `eval_dev_clean_100.json`), bebas pesan sistem & bebas duplikat dengan test-50 (`day5_stepC_clean_dataset.py`).
- [x] Butir D.6: Tulis tes gagal untuk query dengan satu kata `df=0` (`hermes_search_fix/tests/test_gate_token_df0.py`, output gagal disimpan di `benchmarks/sprint0/raw/day5_stepD6_failing_test_output.txt`).
- [ ] Butir D.7: Perbaiki `_gate_token` (abaikan `df=0` + fallback longgar) di fork/branch terpisah dengan flag & versi di-pin; ukur Recall@1/3/5 dan MRR sebelum/sesudah + 10 sisa kegagalan.
- [ ] Butir D.8: Cek dan laporkan nilai yang didukung oleh pengaturan `listing`.
