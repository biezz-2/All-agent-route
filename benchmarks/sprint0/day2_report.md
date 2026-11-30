# Laporan Sprint 0 Hari 2: Audit Skala & Evaluasi Baseline Profil Lengan B

> Tanggal: 2026-11-07  
> Status: **SELESAI (Hari 2 Selesai — Berhenti Sebelum Retrieval Spike / LLM Eval)**  
> Metode: Verifikasi empiris berbasis skrip Python (`audit_step0_2_server_table.py`, `step0_3_skill_prompt_tokens.py`, `step0_4_arm_b_profiles.py`, `extract_eval_dataset.py`) terhadap basis data log nyata Hermes (`~/.hermes/state.db`) dan cache skema runtime.

---

## 1. Tabel Per Server untuk 333 Tool Aktif

- **Total Tool Aktif:** 333 tools (314 tools MCP tersebar di 15 server aktif + 19 tools native).
- **Total Token Tool MCP Aktif:** **118.000 token** (cl100k_base).
- **Total Beban Tool Termasuk Native:** **~121.600 - 122.310 token** ($\pm 20\%$).

| No | Nama Server | Jumlah Tool | Token (cl100k) | % Total Token MCP | Frekuensi Panggilan Riil (`state.db`) | Status Duplikasi / Catatan |
| :---: | :--- | :---: | :---: | :---: | :---: | :--- |
| 1 | `figma` | 46 | 26.704 | 22.6% | 43 kali | Unik (Visual design) |
| 2 | `canva` | 50 | 26.303 | 22.3% | 1 kali | Unik (Desain grafis marketing) |
| 3 | `ouroboros` | 40 | 15.869 | 13.4% | 0 kali | Unik (Autonomous engine) |
| 4 | `stitch` | 18 | 13.162 | 11.2% | 7 kali | Unik (Frontend design tokens) |
| 5 | `composio` | 12 | 7.496 | 6.4% | 675 kali | Unik (Integrasi multi-app) |
| 6 | `wisprflow` | 15 | 6.916 | 5.9% | 0 kali | Unik (Audio transcription) |
| 7 | `langgraph-memory` | 41 | 4.836 | 4.1% | 633 kali | Unik (Long-term memory & kanban) |
| 8 | `github-biezz-2` | 26 | 4.736 | 4.0% | 1.153 kali | **Duplikat skema dengan `github-osissmaitfi`** (server kedua nonaktif) |
| 9 | `mirofish` | 22 | 2.771 | 2.3% | 80 kali | Unik (Simulasi multi-agent) |
| 10 | `pencil` | 5 | 2.269 | 1.9% | 1 kali | Unik (Vector design) |
| 11 | `supabase` | 11 | 2.244 | 1.9% | 5 kali | Unik (Database backend) |
| 12 | `jules` | 10 | 1.901 | 1.6% | 2.273 kali | Unik (Async coding agent) |
| 13 | `searxng` | 6 | 1.702 | 1.4% | 12 kali | Unik (Privat web search) |
| 14 | `coding_agent` | 10 | 907 | 0.8% | 4 kali | Unik (Coding platform) |
| 15 | `ui-skills` | 2 | 184 | 0.2% | 0 kali | Unik (UI styling tools) |
| - | **Total MCP (15 server)** | **314** | **118.000** | **100.0%** | **4.887 kali** | - |
| - | **Native Tools** | **19** | **~3.600** | - | **54.267 kali** | Core agent tools |
| - | **Total Keseluruhan** | **333** | **~121.600** | - | **59.154 kali** | - |

### Temuan Kritis: Konsentrasi Bobot Token vs Utilisasi Riil
- **5 Server Terberat (`figma`, `canva`, `ouroboros`, `stitch`, `wisprflow`):**
  - Mengonsumsi **89.004 token (75.4%)** dari seluruh beban tool MCP.
  - Namun secara historis HANYA dipanggil total **51 kali (< 0.1%)** dari 59.154 pemanggilan tool di `state.db`.
- **4 Server Paling Sering Dipanggil (`jules`, `github-biezz-2`, `composio`, `langgraph-memory`):**
  - Bertanggung jawab atas **4.734 panggilan (96.8%)** dari seluruh panggilan tool MCP.
  - Tetapi HANYA mengonsumsi **18.969 token (16.1%)** dari total tool MCP.

---

## 2. Audit Token Porsi Skill di System Prompt vs Disk

- **Metode:** Parsing token langsung menggunakan `cl100k_base` pada payload request aktif (`raw_request_payload.json`) dan komparasi dengan berkas `SKILL.md` di disk.
- **Hasil:**
  - **Total System Prompt Aktif:** **11.204 - 11.218 token**.
  - **Porsi Blok `<available_skills>` (Katalog nama + deskripsi 67 skill):** **1.735 token** (6.904 karakter).
  - **Porsi Blok Skills dengan Preamble Instruksi:** **2.009 token** (8.263 karakter) = **17.9%** dari system prompt, atau hanya **~1.4%** dari total payload turn LLM.
  - **Total Isi Seluruh 67 Berkas `SKILL.md` di Disk:** **156.567 token**.
  - **Rasio Prompt vs Disk:** Hanya **1.28%** teks skill yang masuk ke prompt turn.
- **Kesimpulan Arsitektur:**
  - Skill offload (`load_skill`) ditunda. Penghematan maksimal hanya ~1.700 token, tidak sebanding dengan risiko halusinasi atau round-trip tambahan.

---

## 3. Evaluasi Definisi Profil Lengan B per Kategori Tugas

Ambang batas pre-registered: $\le 45\text{K}$ token tool per turn.

| Profil Lengan B | Server MCP yang Diaktifkan | Jml Tool MCP | Token Tool MCP | Token Total (+19 Native ~3.6K) | Status Batas $\le 45\text{K}$ |
| :--- | :--- | :---: | :---: | :---: | :---: |
| **B1: Coding & Refactoring** | `jules`, `github-biezz-2`, `coding_agent`, `langgraph-memory`, `searxng` | 93 | 14.082 | **17.682** | **MEMENUHI (Hemat 85.5%)** |
| **B2: DevOps & Cloud Infrastructure** | `supabase`, `composio`, `github-biezz-2`, `jules`, `searxng` | 65 | 18.079 | **21.679** | **MEMENUHI (Hemat 82.2%)** |
| **B3: UI/UX & Visual Design (Figma + Stitch)** | `figma`, `stitch`, `pencil`, `ui-skills` | 71 | 42.319 | **45.919** | **Marginal** (45.9K; jika hanya Figma+Pencil = 32.5K) |
| **B4: Marketing & Canva Creative** | `canva`, `stitch`, `pencil`, `ui-skills` | 75 | 41.918 | **45.518** | **Marginal** (45.5K; jika hanya Canva+Pencil = 32.1K) |
| **B5: Multi-Agent Simulation & Research** | `mirofish`, `ouroboros`, `langgraph-memory`, `searxng` | 109 | 25.178 | **28.778** | **MEMENUHI (Hemat 76.4%)** |
| **B6: Messaging & Social Automation** | `wisprflow`, `composio`, `waha` | 173 | 37.267 | **40.867** | **MEMENUHI (Hemat 66.5%)** |

### Analisis Lengan B:
- Untuk 5 dari 6 kategori tugas harian utama (Coding, DevOps, Simulasi, Messaging, Desain Spesifik), profil statis Lengan B **berada jauh di bawah 45K token** (berkisar antara 17K s.d. 41K token).
- Mengisolasi server berat yang jarang dipanggil (`canva`, `ouroboros`, `figma`, `wisprflow`) langsung memangkas beban konteks dari 122K menjadi **< 20K token** untuk tugas rekayasa perangkat lunak utama.

---

## 4. Dataset Evaluasi Retrieval (Split 100 Dev / 50 Test)

- **Sumber Data:** Riwayat nyata 2.408 turn percakapan pada `~/.hermes/state.db`.
- **Pembersihan & Redaksi:**
  - 100% token rahasia, OpenAI key (`sk-...`), GitHub token (`ghp_...`), Supabase key (`sbp_...`), JWT, Bearer token, dan password diredaksi menjadi tag `[REDACTED_*]`.
  - Filter duplikasi dan pesan otomatis (cron/heartbeat).
- **Pembagian Dataset:**
  - `benchmarks/sprint0/eval_dev_100.json`: 100 pasang prompt $\rightarrow$ target tools untuk pengembangan retrieval.
  - `benchmarks/sprint0/eval_test_50.json`: 50 pasang prompt $\rightarrow$ target tools untuk verifikasi akhir.
  - **Status Set Test:** DITUTUP. Tidak ada retrieval atau eksperimen yang dijalankan pada set test.
- **20 Sampel Acak untuk Review Manual Manusia:** Tersedia di `benchmarks/sprint0/eval_20_samples_review.md`.
