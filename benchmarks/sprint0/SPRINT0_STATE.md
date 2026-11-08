# SPRINT 0 STATE (Single Source of Truth)

Dokumen ini adalah ringkasan keadaan resmi Sprint 0 investigasi MCP Stack & OmniGate All-Agent-Route.
Terakhir diperbarui: 2026-11-08 (Hari 4).

---

## 1. Aturan Keputusan Pre-Registered (Status Akhir)

| Kondisi Hasil Pengukuran | Konsekuensi Keputusan | Status Evaluasi |
| :--- | :--- | :--- |
| **Hop 2 <= 25K token** DAN **Recall@5 >= 0.85** | **NO-GO OmniGate, final**. Arsitektur native Hermes optimal. | Tidak terpenuhi (Recall@5 = 0.2500 < 0.85). |
| **Hop 2 <= 25K token**, TAPI **Recall@5 < 0.85** | **NO-GO OmniGate gateway**. Proyek berubah menjadi **perbaikan search Hermes** (sinonim ID, stemmer/BM25 gate fix, embedding plugin). | **TERPENUHI (Hop 2 = 4.385 token, Recall@5 = 25.0%).** |
| **Hop 2 > 45K token** karena mode lazy non-aktif | Perbaiki config Hermes (`disabled_toolsets` atau aktifkan `tool_search`). | Tidak terpenuhi (Hop 2 terbukti hanya 4.385 token). |
| **Klien luar (Claude Code/Cursor)** kirim skema penuh | Pertimbangkan gateway tipis khusus klien tersebut. | Opsional bila klien CLI di masa depan membutuhkan. |

---

## 2. Angka Terverifikasi vs Dugaan

| Metrik / Parameter | Klaim Awal (Hari 1) | Hasil Pengukuran Riil (Hari 4) | Status / Bukti |
| :--- | :--- | :--- | :--- |
| **Tool Definitions Hop 1 (Copilot/9Router -> Hermes)** | ~122.310 token | **0 token (`tools: []` / None)** | Terverifikasi runtime via `ide-gateway.js` & `api_server.py`. Copilot mengirim prompt teks tanpa skema tool. |
| **Tool Definitions Hop 2 (Hermes -> Provider LLM)** | 122.310 token / turn | **4.385 token cl100k (4.098 o200k)** | Terverifikasi runtime via dump `raw/hop2_hermes_to_llm.json`. Hanya 22 tool aktif yang dikirim. |
| **Asal Angka 122K Token Hari 1** | Payload aktif per turn | **Offline Registry Footprint** | Dihitung dari 314 tool MCP registri offline (118.000 token) + 19 tool native (~3.600 token). Bukan payload LLM. |
| **Jumlah Tool Aktif di LLM** | 314 tool MCP + native | **22 tool aktif** | 19 native tools + 3 bridge tools (`tool_search`, `tool_describe`, `tool_call`). 415 tool MCP didefer. |
| **Listing Catalog Tokens** | ~4.000 token | **3.018 karakter (~650 token)** | Katalog diringkas per server (nama server + daftar tool) di sistem prompt Hermes. |
| **Panggilan Tool Ekor (5 server berat)** | Diasumsikan tinggi | **1,04% (51 dari 4.887 panggilan)** | Dianalisis dari 129 sesi aktif di `~/.hermes/state.db`. 4 server utama menangani 96,87% panggilan. |
| **Sesi Lintas Server Ekor (>=2 server)** | Diasumsikan sering | **1,55% sesi (2 dari 129 sesi)** | SQLite query agregasi lintas sesi. |
| **Sesi Lintas Profil B** | Diasumsikan sering | **4,65% sesi (6 dari 129 sesi)** | SQLite query agregasi profil B. |
| **Subset 95% Panggilan Tool Ekor** | - | **4 tool (1.295 token cl100k)** | Menutup 96,08% panggilan ekor hanya dengan 1.295 token. |
| **Subset 99% Panggilan Tool Ekor** | - | **6 tool (2.052 token cl100k)** | Menutup 100,00% panggilan ekor dengan 2.052 token. |
| **Recall@5 Tool Search Native (Dev 100)** | Tidak diketahui | **25.00% (Overall), 37.88% (EN), 0.00% (ID)** | BM25 gate token mechanism menolak query kata Indonesia (IDF gating drop). |
| **MRR Tool Search Native (Dev 100)** | Tidak diketahui | **0.2033 (Overall), 0.3081 (EN), 0.0000 (ID)** | Evaluasi offline 100 dev clean pairs. |

---

## 3. Butir Selesai vs Belum

### Selesai:
- [x] Butir 0: Dokumen `SPRINT0_STATE.md` dibuat sebagai single source of truth.
- [x] Butir 1: Pengukuran payload RUNTIME di 2 hop (Hop 1: 0 tool, Hop 2: 22 tool, 4.385 token cl100k).
- [x] Butir 1: Verifikasi konfigurasi efektif `tools.tool_search.enabled: "auto"`, `listing: "names"`, `listing_max_tokens: 4000`.
- [x] Butir 2: Verifikasi kutipan kode dengan nomor baris dan cuplikan 5-10 baris kode sumber asli.
- [x] Butir 3a: Analisis lintas-domain per sesi pada database SQLite `~/.hermes/state.db`.
- [x] Butir 3b: Analisis frekuensi per tool untuk server ekor dan penghitungan subset 95% & 99% token.
- [x] Butir 3c: Pembersihan dataset evaluasi (100 Dev clean / 50 Test clean). Test set tidak disentuh.
- [x] Butir 4: Pengukuran offline Recall@1/3/5 dan MRR untuk leksikal `tool_search` pada Dev set (ID vs EN + 10 kegagalan).

### Belum / Ditahan (Sesuai Batasan):
- [ ] Evaluasi pada test set (50 pasangan): DITAHAN (tidak disentuh sebelum instruksi eksplisit).
- [ ] Pembuatan kode gateway OmniGate baru: DILARANG & TIDAK DILAKUKAN.
- [ ] Pengubahan konfigurasi/kode Hermes internal: TIDAK DILAKUKAN.
