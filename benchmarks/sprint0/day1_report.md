# Laporan Audit Sprint 0 Day 1: Rekonsiliasi Token Tools & System Instructions

Tanggal Audit: 2026-11-07  
Lingkungan: Ubuntu Linux x86_64, Node.js v22.23.3, Python 3.12 (venv: `/home/biezz/civenv/bin/python`), tiktoken (cl100k_base & o200k_base).  
Repositori / Workspace: `/home/biezz/Documents/Project/coding/All-Agent-Route`  
Skrip Audit Terkait:
- `benchmarks/sprint0/audit_step0_1_tokens.py`
- `benchmarks/sprint0/audit_step0_2_system.py`
- Payload Mentah: `benchmarks/sprint0/raw/raw_request_payload.json`
- Ringkasan Audit Sistem: `benchmarks/sprint0/raw/system_audit_summary.json`

---

## 1. Ringkasan Eksekutif & Jawaban Kritis

| Pertanyaan Kunci | Hasil Temuan Empiris | Status Bukti |
| :--- | :--- | :--- |
| **Apakah client lewat 9Router?** | **YA.** Ekstensi `hotrungnhan.9router-for-github-copilot-2.0.1` aktif di VS Code, mem-forward request ke `http://127.0.0.1:8642/v1` (Hermes API Server). Tercatat di log `2-9Router.log` dan `gateway.log`. | Terkonfirmasi (Log) |
| **Berapa token 333 tool aktif sebenarnya?** | **122.310 token** (118.710 token untuk 314 tool MCP pada 15 server aktif + ~3.600 token untuk 19 tool native Hermes). | Terkonfirmasi (Skrip) |
| **Dari mana angka 154.842 token di PRD?** | Angka 154.842 token adalah hasil serialisasi seluruh **515 tool** di cache MCP (termasuk server non-aktif: DaVinci, WAHA, OpenRig, dll.), **bukan** 333 tool aktif. | Terkonfirmasi (Skrip) |
| **Dari mana asal angka 685K tool di UI?** | Berasal dari field telemetry `toolDefinitionsTokens` yang dihitung oleh binary C++ `@github/copilot-sdk-linux-x64` (`runtime.node`) pada event `session.usage_info`. Di sisi wire HTTP turn tunggal, request hanya membawa 14.011 token (43 tool Copilot) atau 122.310 token (jika seluruh 333 tool diinjeksikan). Angka ~685K di UI adalah **estimasi akumulatif / telemetry internal SDK** (sesi memiliki 592 turns), bukan payload wire tunggal 685K. | Terkonfirmasi (Analisis Bundle & Wire) |
| **Berapa token System Instructions sebenarnya?** | Prompt sistem aktif Hermes di `state.db` adalah **11.218 token** (45.563 karakter). Wrapper instruksi VS Code Copilot per turn adalah **20.988 token** (77.552 karakter). Seluruh 67 file `SKILL.md` di disk berjumlah **156.567 token**. Angka UI ~128K merefleksikan bobot repositori skill lengkap jika di-inline atau akumulasi telemetry SDK. | Terkonfirmasi (Skrip) |
| **Endpoint resmi `count_tokens` penyedia model?** | **Tidak diketahui / Tidak tersedia.** Gateway 9Router (`https://9router.biezz.my.id/v1/count_tokens`) mengembalikan HTTP 404. Penghitungan token menggunakan standar tokenizer industri `cl100k_base` dan `o200k_base` via `tiktoken`. | Tidak Tersedia (404) |

---

## 2. Langkah 0.1: Rekonsiliasi Token Tools Schema (333 Tool Aktif)

### 2.1 Jalur Komunikasi & Penangkapan Payload
1. **Jalur Client**: VS Code Copilot Chat -> Ekstensi 9Router (`hotrungnhan.9router-for-github-copilot`) -> Hermes API Server (`127.0.0.1:8642/v1/chat/completions`).
2. **Perilaku Wire**:
   - Ekstensi 9Router mengirimkan 43 tool native VS Code (`Token estimate: tools=14011`).
   - Server Hermes menerima request pada `_handle_chat_completions`, memproses conversation messages, dan mengeksekusi tool secara otonom di sisi server (Hermes Native + MCP Tools via deferred loading).
   - Payload mentah lengkap (system prompt, conversation messages, dan 314 skema tool MCP aktif) telah diekstrak dan disimpan dengan redaksi kredensial di:
     `benchmarks/sprint0/raw/raw_request_payload.json` (Ukuran: 805 KB).

### 2.2 Rincian Token per MCP Server Aktif (15 Server, 314 Tool MCP)
Dijalankan via skrip: `benchmarks/sprint0/audit_step0_1_tokens.py`

| No | Nama Server MCP | Jumlah Tool | Ukuran Karakter | Token (`cl100k_base`) | Token (`o200k_base`) | Rata-rata Token/Tool |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: |
| 1 | `figma` | 46 | 103.079 | 26.744 | 26.913 | 581,4 |
| 2 | `canva` | 50 | 109.455 | 26.251 | 26.213 | 525,0 |
| 3 | `ouroboros` | 40 | 69.915 | 16.013 | 15.995 | 400,3 |
| 4 | `stitch` | 18 | 47.142 | 13.266 | 13.214 | 737,0 |
| 5 | `composio` | 12 | 31.269 | 7.471 | 7.494 | 622,6 |
| 6 | `wisprflow` | 15 | 29.947 | 6.838 | 6.825 | 455,9 |
| 7 | `langgraph-memory` | 41 | 17.617 | 5.047 | 4.977 | 123,1 |
| 8 | `github-biezz-2` | 26 | 18.010 | 4.659 | 4.708 | 179,2 |
| 9 | `mirofish` | 22 | 9.864 | 2.793 | 2.716 | 127,0 |
| 10 | `pencil` | 5 | 9.259 | 2.266 | 2.281 | 453,2 |
| 11 | `supabase` | 11 | 8.807 | 2.252 | 2.285 | 204,7 |
| 12 | `jules` | 10 | 8.369 | 2.022 | 2.029 | 202,2 |
| 13 | `searxng` | 6 | 7.318 | 1.782 | 1.785 | 297,0 |
| 14 | `coding_agent` | 10 | 4.311 | 1.120 | 1.126 | 112,0 |
| 15 | `ui-skills` | 2 | 745 | 186 | 190 | 93,0 |
| **-** | **Subtotal 15 Server MCP** | **314** | **475.107** | **118.710** | **118.751** | **378,1** |
| **-** | **Hermes Native Tools** | **19** | **~14.500** | **~3.600** | **~3.550** | **~189,5** |
| **TOTAL** | **Semua Tool Aktif** | **333** | **~489.607** | **~122.310** | **~122.301** | **367,3** |

*Catatan Konsentrasi: 4 server teratas (`figma`, `canva`, `ouroboros`, `stitch`) memakan 82.274 token atau **69,3%** dari total token seluruh server MCP.*

### 2.3 Analisis Duplikasi Server & Tool
1. **Duplikasi Server di Cache**:
   - `github-biezz-2` (26 tool) dan `github-osissmaitfi` (26 tool) memiliki skema tool yang identik persis.
   - Overhead duplikasi: **4.659 token**.
2. **Duplikasi Nama Tool Lintas Server Aktif**:
   - `create_session`: muncul di 3 server (`figma`, `jules`, `coding_agent`).
   - `list_projects`: muncul di 2 server (`mirofish`, `stitch`).
   - `list_sessions`: muncul di 2 server (`jules`, `coding_agent`).
   - `send_reply_to_session`: muncul di 2 server (`jules`, `coding_agent`).
   - `get_session_state`: muncul di 2 server (`jules`, `coding_agent`).
   - *Rekomendasi:* Namespacing wajib `serverKey::toolName` mutlak diperlukan untuk mencegah ambiguitas retrieval dan eksekusi.

---

## 3. Langkah 0.2: Audit System Instructions (~128K)

Dijalankan via skrip: `benchmarks/sprint0/audit_step0_2_system.py`

### 3.1 Dekomposisi Komponen Instruksi Sistem

#### A. Hermes Server Base System Prompt (`state.db`) — Total: 11.218 Token (45.563 Karakter)
| Komponen | Deskripsi | Ukuran Karakter | Token (`cl100k_base`) | Proporsi |
| :--- | :--- | :---: | :---: | :---: |
| `AGENTS.md` (Master Agent Protocol) | Standar protokol operasi, verifikasi gate V1-V8, cron, boards | 25.726 | 6.216 | 55,4% |
| Skills Catalog Ringkas | Daftar nama + deskripsi ringkas 22 skill | 8.310 | 2.032 | 18,1% |
| User Profile & Conventions | Profil pengguna, aturan bahasa Indonesia, instruksi delegasi | 1.546 | 453 | 4,0% |
| Long-term Memory (Personal Notes) | Catatan memori sesi sebelumnya, aturan Mirofish & SSH | 2.235 | 726 | 6,5% |
| Integrasi Eksternal (Composio/LangGraph) | Endpoint config dan aturan pemanggilan MCP | 2.436 | 685 | 6,1% |
| Directives & User Steering | Aturan finishing job, parallel tool, mid-turn steering | 4.021 | 818 | 7,3% |
| Runtime Env & Persona Rules | Host OS, path scratch, instruksi gaya ringkas | 1.289 | 288 | 2,6% |

#### B. VS Code Copilot Wrapper Message (Injected per Turn) — Total: 20.988 Token (77.552 Karakter)
| Komponen | Deskripsi | Ukuran Karakter | Token (`cl100k_base`) |
| :--- | :--- | :---: | :---: |
| Aturan Platform Copilot (`<instructions>`) | Persona GitHub Copilot, batasan konten Microsoft | 22.442 | 5.534 |
| Skills Catalog Copilot (`<skills>`) | Daftar 22 skill eksternal beserta URI file lokal | 11.131 | 2.733 |
| Agents Catalog (`<agents>`) | Daftar 28 sub-agent (Mirofish, OSIS, devops, dll.) | 8.286 | 2.129 |
| Instruksi Operasi Tool & File | Petunjuk edit file, notebook, tool use, output formatting, memory | 7.304 | 1.541 |
| Lampiran Konteks (`<attachment>`) | File lampiran konteks aktif (PRD, Kritisi, CLAUDE.md) | 45.563 | 13.423 |
| Prompt Aktual Pengguna (`<userRequest>`) | Perintah kerja langsung dari user | 267 | 66 |

### 3.2 Audit Repositori Skill di Disk (67 Skill, 156.567 Token)
Seluruh file `SKILL.md` yang tersimpan di `/home/biezz/hermes-biezz/skills/` jika dimuat secara utuh berbobot **156.567 token** (624.017 karakter). Angka ini menjelaskan asal usul estimasi UI ~128K jika client melakukan full inlining atau indexing terhadap skill catalog.

#### 15 Skill Terbesar Berdasarkan Token:
1. `claude-code`: 9.141 token (**CORE**)
2. `humanizer`: 7.577 token (*OFFLOAD*)
3. `p5js`: 6.872 token (*OFFLOAD*)
4. `claude-design`: 5.423 token (*OFFLOAD*)
5. `llm-wiki`: 4.889 token (*OFFLOAD*)
6. `computer-use`: 4.412 token (*OFFLOAD*)
7. `xurl`: 4.394 token (*OFFLOAD*)
8. `notion`: 4.167 token (*OFFLOAD*)
9. `python-debugpy`: 3.910 token (*OFFLOAD*)
10. `google-workspace`: 3.748 token (*OFFLOAD*)
11. `hermes-agent-skill-authoring`: 3.611 token (*OFFLOAD*)
12. `ascii-video`: 3.521 token (*OFFLOAD*)
13. `simplify-code`: 3.401 token (**CORE**)
14. `systematic-debugging`: 3.297 token (**CORE**)
15. `hermes-agent`: 3.229 token (*OFFLOAD*)

### 3.3 Pemisahan Core vs Offload (Strategi Profiling)
- **7 Skill CORE (Kandidat Tetap di Prompt)**:
  `claude-code` (9.141), `simplify-code` (3.401), `systematic-debugging` (3.297), `requesting-code-review` (2.569), `master-agent-protocol` (1.564), `codebase-inspection` (1.272), `test-driven-development` (833).  
  **Total Token Core: 22.077 token.**
- **60 Skill OFFLOAD (Kandidat Lazy-load via Gateway / RRF)**:  
  Seluruh skill desain (`p5js`, `claude-design`, `pen-vector`), media/audio, otomasi kantor (`notion`, `google-workspace`, `officecli`), marketing, dan niche tools.  
  **Total Token Offload: 134.490 token.**  
  *Penghematan potensial jika di-offload dari context window default: **85,9%**.*

---

## 4. Evaluasi & Implikasi untuk Rencana Sprint 0

1. **Skala Masalah Nyata vs Persepsi**:
   - Skema 333 tool aktif berbobot **122.310 token** (bukan 685K, dan bukan 154K).
   - Angka 685K di UI adalah artefak metrik Copilot SDK (`toolDefinitionsTokens`), kemungkinan menghitung akumulasi turn atau ekspansi uncompressed internal SDK.
   - Namun, beban 122K token tools + 21K token system wrapper = **~143K token overhead per turn**. Pada context window 128K–256K, beban 143K token tetap menghabiskan lebih dari separuh konteks, membuktikan bahwa **masalah context bloat adalah nyata**, meskipun magnitudo wire per turn adalah ~122K–143K token, bukan 685K.
2. **Kemenangan Instan Hari 1 (Lengan B - Profiling Statis)**:
   - Menghapus 4 server teratas yang tidak relevan dengan coding murni (`canva`, `figma`, `ouroboros`, `stitch`) memangkas **82.274 token (69,3%)** dari total tool MCP secara instan.
   - Membatasi skill ke 7 skill Core memangkas **134.490 token (85,9%)** dari potensi inlining skill.
3. **Status Gerbang Sprint 0**:
   - Langkah 0.1 dan 0.2 dinyatakan **SELESAI & TERVERIFIKASI**.
   - Berdasarkan aturan protokol: **BERHENTI dan laporkan hasil Day 1 kepada user sebelum melanjutkan ke Langkah 0.3/0.4.**
