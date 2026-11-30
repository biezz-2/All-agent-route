# TECH STACK & ARSITEKTUR OMNIGATE (DRAFT v2.2)

> Dokumen Spesifikasi Teknis & Rencana Arsitektur Implementasi.  
> Status: **DRAFT v2.2 (Hasil Rekonsiliasi Sprint 0 Hari 1 & Hari 2 — JANGAN MULAI SPRINT 1 SEBELUM GERBANG LOLOS)**.  
> Target Host: Linux `/home/biezz` (RAM 9GB, 4 vCPU, 333 active tools: 314 MCP tools pada 15 server aktif + 19 native tools).

---

## 1. Executive Summary & Status Audit Awal (Koreksi Empiris Hari 1 & 2)

1. **Inventaris Tools Terindeks:**
   - Terindeks **515 tools** lintas 20 MCP server pada cache skema sistem (`mcp_schema_cache.json`).
   - Pada runtime aktif saat ini, terdapat **333 tools aktif** (314 MCP tools pada 15 server aktif + 19 native tools).
2. **Rekonsiliasi Angka Token (Empiris Sprint 0):**
   - **Token Tool per Turn Nyata:** Terukur **122.310 token** (118.710 token untuk 314 tool MCP aktif + ~3.600 token untuk 19 native tools, dihitung dengan `cl100k_base`). Catatan: Batasan margin estimasi adalah **$\pm 20\%$** karena tokenizer `cl100k_base`/`o200k_base` bukan tokenizer resmi milik model target (Claude/Hermes).
   - **Asal Angka 154.842 Token:** Itu adalah serialisasi seluruh **515 tools** di cache (termasuk 5 server nonaktif seperti `waha`, `davinci-resolve`, `termul`, `openrig`, dan duplikat `github-osissmaitfi`).
   - **Asal Angka UI ~685K:** **Dugaan telemetri kumulatif sesi** (field internal client akumulatif per turn), bukan payload wire HTTP satu turn; menunggu verifikasi independen manusia via tes 3-turn.
   - **System Instructions:** Prompt sistem aktif Hermes **11.218 token** + wrapper client (Copilot) **20.988 token** per turn. Angka 156.567 token adalah total seluruh 67 berkas `SKILL.md` **di disk**, bukan yang dimuat ke turn prompt. Porsi skill di dalam system prompt aktif (nama + deskripsi saja) hanya **1.735 token** (6.904 karakter).
3. **Pre-Registered Decision Rule (Ambang Batas Keputusan Lengan B vs Gateway):**
   > *"Jika profil B per kategori tugas menghasilkan token tool $\le 45\text{K}$ dengan success rate setara, arsitektur gateway dinilai **NO-GO** kecuali $\ge 30\%$ tugas nyata membutuhkan interoperabilitas lintas-domain secara simultan."*
4. **Koreksi Fatal Stack v1.0 (9 Container Compose):**
   - Host hanya memiliki sisa RAM **3.35 GB** (dari total 9.09 GB). Menjalankan Postgres 16, pgvector HNSW, Redis 7, BullMQ, Python FastAPI, TypeScript Fastify, Next.js Dashboard, Langfuse, dan Grafana akan mengonsumsi >3.5 GB RAM dan memicu Out-Of-Memory (OOM) serta swap thrashing.
5. **Keputusan Arsitektur v2.2:**
   - Pangkas seluruh stack 9-container menjadi **Single-Process TypeScript Runtime** (Node.js LTS) dengan embedded SQLite (`better-sqlite3`), in-memory lexical search (`minisearch`), in-process ONNX embeddings (`@huggingface/transformers`), dan embedded lightweight admin UI.
   - **Target Terukur (Bukan Klaim):** Target footprint RAM **< 180 MB**, target latensi routing **< 20 ms**. Semua angka ini berstatus target rekayasa yang wajib dibuktikan melalui pengukuran empiris pada Sprint 0.
   - Setiap angka benchmark dalam dokumen ini berstatus klaim awal hingga skrip benchmark dan log output mentahnya di-commit ke folder `benchmarks/`.

---

## 2. Resolusi Keputusan Teknis & Keamanan Ketat

### 2.1 Tool Invocation, Hierarki Tier & Enforcing Gate
- **Masalah Anotasi & Keamanan:** Meta-tool generik tunggal tidak dapat mengakomodasi anotasi resmi protokol MCP (`readOnlyHint`, `destructiveHint`) dan rentan terhadap bypass dialog izin host jika satu nama fungsi dipakai untuk aksi destruktif maupun pembacaan data. Anotasi dari upstream server tidak boleh dipercaya mentah-mentah (untrusted hint).
- **Kebijakan Default Fail-Closed:**
  - Anotasi upstream (`readOnlyHint`, `destructiveHint`) HANYA dianggap sebagai **petunjuk awal (untrusted hint)**, bukan penentu izin final.
  - **Tool tanpa anotasi otomatis diklasifikasikan sebagai `Tier 1: WRITE`**.
  - Default status tool baru: **`Tier 1: WRITE` / `UNCLASSIFIED_BLOCKED`** sampai diaudit dan di-approve oleh admin.
- **Tiga Meta-Tool Terpisah dengan Enforcing Gate:**
  1. **`invoke_read(server_id, tool_name, arguments)`**
     - Anotasi MCP: `{ "readOnlyHint": true, "destructiveHint": false }`
     - Batas Izin: **HANYA boleh mengeksekusi tool berstatus `Tier 0 (READ)`**.
     - Gate Enforcing: Jika dipanggil untuk tool dengan `tier > 0`, gateway **WAJIB MENOLAK** eksekusi seketika dengan kode error `E_TIER_VIOLATION_READ_ONLY`.
  2. **`invoke_write(server_id, tool_name, arguments)`**
     - Anotasi MCP: `{ "readOnlyHint": false, "destructiveHint": false }`
     - Batas Izin: Mengizinkan tool berstatus `Tier 0 (READ)` dan `Tier 1 (WRITE)`.
     - Gate Enforcing: Jika dipanggil untuk tool berstatus `Tier 2 (DESTRUCTIVE)`, gateway **WAJIB MENOLAK** eksekusi dengan error `E_TIER_VIOLATION_WRITE_ONLY`.
  3. **`invoke_destructive(server_id, tool_name, arguments)`**
     - Anotasi MCP: `{ "readOnlyHint": false, "destructiveHint": true }`
     - Batas Izin: Mengizinkan seluruh tier (`Tier 0`, `Tier 1`, `Tier 2`), memicu prompt peringatan risiko tinggi pada UI host.
- **Pinned Tools Passthrough:** 10–15 tool harian dengan frekuensi pemanggilan tinggi diekspos langsung menggunakan nama dan skema aslinya (direct passthrough).

### 2.2 Output Governor & Tool Pembaca Artefak
- **Masalah:** Output tool berukuran besar dapat membanjiri jendela konteks dan membatalkan seluruh penghematan token skema.
- **Solusi & Kebijakan Artefak:**
  1. **Batas Ukuran:** Default batas pemotongan output adalah **12.000 karakter (~3.000 token)**.
  2. **Format-Aware Truncation:**
     - *Teks biasa / log:* Format Head + Tail Window (2.000 karakter awal + 2.000 karakter akhir) + metadata token.
     - *JSON terstruktur:* Validasi integritas JSON; jika melebihi batas, simpan seluruh payload ke artefak dan kembalikan ringkasan kunci root beserta jumlah array tanpa memotong sintaks JSON di tengah.
     - *Konten Non-Teks / Binary (gambar, audio, PDF, file arsip):* Deteksi magic bytes / MIME type. Dilarang memotong biner mentah ke konteks LLM; simpan file utuh ke artefak disk, kembalikan deskripsi MIME type, hash file, ukuran byte, dan data-URI ringkas jika sesuai.
  3. **Keamanan & Penyimpanan Artefak:**
     - Lokasi penyimpanan: `~/.omnigate/artifacts/<artifact_id>`.
     - Izin berkas: **Wajib `chmod 600`** (hanya dapat dibaca/tulis oleh user/daemon OmniGate).
     - **Time To Live (TTL):** Masa simpan artefak dibatasi **24 jam**. Background cleaner secara berkala menghapus berkas yang melewati TTL.
  4. **Meta-Tool Pembaca Artefak:**
     - **`read_artifact(artifact_id, offset, limit)`**
     - **Batas Keras Parameter:** Nilai `limit` dibatasi maksimal **12.000 karakter** per pemanggilan untuk mencegah agen mengabaikan output governor.

### 2.3 Keamanan Skema: Canonical Hash Pinning & Audit Diff
- **Deteksi Rug-Pull:** Upstream MCP server dapat mengubah definisi tool atau menyisipkan prompt injection melalui `notifications/tools/list_changed`.
- **Mekanisme Canonical Hashing:**
  - Hash dihitung menggunakan **Canonical JSON (RFC 8785)** yang mengurutkan properti secara leksikografis deterministik:
    ```
    canonical_hash = sha256(canonical_json({
      name: tool.name,
      description: tool.description,
      inputSchema: tool.inputSchema,
      annotations: tool.annotations || {}
    }))
    ```
- **Manajemen Perubahan Skema:**
  - Setiap tool memiliki kolom `approved_hash`, `pending_hash`, dan `schema_diff_json`.
  - Jika upstream mengirim perubahan skema atau tool baru:
    1. Tool baru dari `list_changed` berstatus **DEFAULT NONAKTIF (`is_enabled = 0`, `status = 'PENDING_APPROVAL'`)**.
    2. Perubahan pada tool yang sudah ada membuat `pending_hash` terisi, diff disimpan ke `schema_diff_json`, dan status tool dikunci (`LOCKED_PENDING_REVIEW`). Pemanggilan tool ditolak sampai admin menyetujui diff melalui UI/CLI admin.

### 2.4 Sumber Rahasia & Isolasi Kredensial
- **Aturan Mutlak:** Kredensial, kunci API, dan token koneksi **DILARANG DISIMPAN DI DALAM TABEL DATABASE SQLITE**, bahkan dalam bentuk terenkripsi sekalipun (mencegah kebocoran saat backup/dump database).
- **Sumber Rahasia Resmi:**
  1. Environment variables sistem host (`process.env`) yang didefinisikan saat daemon start.
  2. Berkas konfigurasi rahasia terisolasi `~/.omnigate/secrets.env` dengan izin berkas ketat `chmod 600`.
  3. Integrasi OS Secret Service / Keyring lokal (opsional).
  - Database SQLite hanya mencatat nama referensi variabel (`env_var_names` misal: `["GITHUB_TOKEN", "SUPABASE_KEY"]`).

### 2.5 Sandboxing & Isolasi Proses Stdio
- **Transparansi Keamanan v1:** Gateway saat ini berjalan sebagai proses pengguna standar. Pembatasan environment variable dan proses `execa` **BUKAN sandbox keamanan tingkat OS**.
- **Mekanisme Pembatasan RAM Nyata:**
  - Pada Linux: Menjalankan proses stdio upstream melalui scope systemd:
    `systemd-run --user --scope -p MemoryMax=256M -p CPUQuota=50% <command>`
  - Fallback / Non-systemd: Background RSS Watcher aktif yang memeriksa `process.memoryUsage().rss` setiap 10 detik. Jika proses melebihi 256 MB, kirim peringatan dan lakukan graceful stop.
  - Batas total gabungan RAM seluruh proses anak stdio dibatasi maksimal **512 MB**.
- **Integritas Biner Saat Spawn:**
  - Sebelum menjalankan binary/skrip upstream (`command`), gateway menghitung hash SHA-256 dari executable file di filesystem untuk memastikan biner tidak dimodifikasi secara diam-diam sejak didaftarkan.
- **Lazy Spawn & Idle Reaping Berbasis Stateful Flag:**
  - Lazy spawn: Proses hanya di-spawn saat menerima panggilan tool pertama.
  - Idle reaping: Mematikan proses yang tidak aktif selama **15 menit** (`SIGTERM` -> timeout 5s -> `SIGKILL`).
  - **Flag Stateful:** Server yang memiliki koneksi database aktif, session holding, atau in-memory state ditandai dengan `is_stateful = 1` dan dikecualikan dari pematian agresif atau diberikan graceful drain timeout khusus.
- **Impor dari GitHub:** Fitur instalasi/impor otomatis MCP server dari GitHub **DITUNDA** hingga sandbox container sesungguhnya (Docker rootless / gVisor / bubblewrap) dan scanner keamanan statis (NVIDIA Spectator) diimplementasikan penuh.

### 2.6 Ekstraksi Deskripsi Kompak & Batas Input Embedding
- **Sumber `description_compact` Tanpa LLM Eksternal:**
  - Dilarang memanggil LLM eksternal untuk membuat ringkasan deskripsi tool.
  - Menggunakan algoritma deterministik:
    1. Ambil kalimat pertama dari `tool.description` (pemotongan pada tanda titik pertama `.` atau newline).
    2. Bersihkan karakter format markdown, link, dan spasi ganda berlebih.
    3. Potong keras maksimal 180 karakter dengan ellipsis.
- **Batas Konteks Input Embedder (Max Tokens):**
  - Model embedding yang dievaluasi (`MiniLM-L12` dan `multilingual-e5-small`) memiliki batas keras **512 input tokens**.
  - Teks representasi indeks (`tool.name + ": " + tool.description_compact`) wajib dipotong maksimal 512 subword tokens sebelum diumpankan ke model untuk mencegah silent truncation di ekor.

### 2.7 Kandidat Model Embedding Multibahasa
- Dua model kandidat yang akan diuji secara empiris pada Sprint 0:
  1. **`Xenova/paraphrase-multilingual-MiniLM-L12-v2`** (384 dimensi, ~117M parameter, seimbang untuk Bahasa Indonesia dan Inggris).
  2. **`intfloat/multilingual-e5-small`** (384 dimensi, ~117M parameter, menggunakan prefiks formal `query: ` dan `passage: `).
- Model akhir **diputuskan berdasarkan hasil evaluasi akurasi dan latensi pada Sprint 0**, bukan tebakan. Pustaka runtime: paket resmi **`@huggingface/transformers`** via ONNX Runtime Node.js.

### 2.8 Autentikasi Gateway & Audit Logging
- **Token per Klien:**
  - Gateway menerbitkan token autentikasi kriptografis terpisah untuk setiap host klien (misal: satu token untuk `hermes`, satu token untuk `claude-code`, satu token untuk `cursor`).
  - Token disimpan dalam tabel `client_tokens` (berisi token hash, bukan plain text).
- **Network Hardening:**
  - Wajib bind hanya ke `127.0.0.1`.
  - Validasi header `Origin` dan `Host` pada Fastify untuk memblokir DNS rebinding dan Cross-Site Hijacking dari browser lokal.
- **Pemisahan Endpoint:**
  - Endpoint Agent: `/mcp`, `/sse` (hanya mengekspos meta-tools).
  - Endpoint Admin: `/admin/*`, `/dashboard` (dilindungi token admin terpisah).
- **Audit Logging Berbasis Privasi:**
  - Simpan `args_hash` (SHA-256) untuk seluruh pemanggilan tool.
  - Untuk pemanggilan `Tier >= 1 (WRITE / DESTRUCTIVE)`: Simpan `masked_args_json` dengan penyaringan regex otomatis terhadap API keys, password, secret tokens, dan data sensitif PII.

### 2.9 Keputusan Pengelolaan Skill (Native vs Gateway) — [STATUS: DITUNDA MENUNGGU DATA]
- **Temuan Empiris Sprint 0 Hari 1 & 2:**
  - Angka "128K/156K token skill" adalah total seluruh 67 file `SKILL.md` **di disk host**, bukan yang dimuat ke system prompt turn.
  - Yang dimuat ke system prompt aktif per turn HANYA katalog ringkas (`<available_skills>`) berupa nama + deskripsi pendek, menyumbang **1.735 token** (6.904 karakter) dari total 11.218 token system prompt.
  - Mengalihkan skill ke gateway via `load_skill` hanya akan menghemat maksimal ~1.700 token, tetapi menambah kompleksitas arsitektur dan risiko halusinasi saat agent membutuhkan prosedur kerja.
- **Keputusan:**
  - **Status: DITUNDA.** Meta-tool `load_skill` ditunda dari implementasi aktif hingga evaluasi selesai. Jika profil B menghasilkan token yang sudah ramping, fitur offload skill diusulkan untuk **dihapus permanen dari scope**.
  - Seluruh skills tetap dikelola secara native oleh host agent.

---

## 3. Scope & Non-Goals

### Scope
1. Gateway lokal tunggal yang menghubungkan host AI (Hermes, Claude Code, Cursor, VS Code) ke puluhan server MCP upstream.
2. Dynamic tool context indexing: mereduksi ratusan skema tool menjadi 3 meta-tool invocations (`invoke_read`, `invoke_write`, `invoke_destructive`) + `search_tools` + `describe_tool` + `load_skill` + `read_artifact`.
3. Pinned tools passthrough untuk tool harian dengan latensi nol.
4. Output governor dengan batasan ukuran payload dan penyimpanan artefak.
5. Verifikasi integritas skema berbasis SHA-256 Canonical JSON.

### Non-Goals
1. **Bukan LLM Router:** Dilarang mengimplementasikan routing model bahasa atau proxy inferensi (sudah ditangani oleh 9Router).
2. **Bukan Multi-Tenant Cloud SaaS:** Tidak menyediakan billing, manajemen langganan, atau multi-user tenant isolation.
3. **Bukan Workflow Visual Builder:** Tidak membangun visual node canvas drag-and-drop.
4. **Bukan Unsandboxed Remote Installer:** Tidak menjalankan server biner sembarangan dari internet tanpa audit manual dan isolasi kontainer.

---

## 4. Topologi Arsitektur v2.1 (Single-Process TypeScript)

```
┌────────────────────────────────────────────────────────┐
│               AI Agent / Client Hosts                  │
│       (Hermes Agent / Claude Code / Cursor / Jules)    │
└──────────────────────────┬─────────────────────────────┘
                           │ Loopback HTTP (127.0.0.1:8640)
                           │ Header: Authorization: Bearer <per_client_token>
                           ▼
┌────────────────────────────────────────────────────────┐
│             OMNIGATE DAEMON (Port 8640)                │
│             (Single Node.js Process, LTS 22)           │
│                                                        │
│  ┌──────────────────────────────────────────────────┐  │
│  │ 1. MCP Protocol Facade                           │  │
│  │    - Pinned Core Tools (Direct Passthrough)      │  │
│  │    - Tiered Meta-Tools:                          │  │
│  │      * search_tools(query, limit)                │  │
│  │      * describe_tool(tool_id)                    │  │
│  │      * invoke_read (Tier 0 Only)                 │  │
│  │      * invoke_write (Tier 0 & 1 Only)            │  │
│  │      * invoke_destructive (All Tiers)            │  │
│  │      * load_skill(skill_id)                      │  │
│  │      * read_artifact(id, offset, limit<=12k)     │  │
│  └──────────────────────────┬───────────────────────┘  │
│                             │                          │
│  ┌──────────────────────────▼───────────────────────┐  │
│  │ 2. Hybrid Retrieval Engine (In-Process)          │  │
│  │    - Lexical: MiniSearch (BM25)                  │  │
│  │    - Semantic: @huggingface/transformers (ONNX)  │  │
│  │      (MiniLM-L12 vs E5-Small, Max 512 tokens)    │  │
│  │    - Fusion: Reciprocal Rank Fusion (RRF)        │  │
│  └──────────────────────────┬───────────────────────┘  │
│                             │                          │
│  ┌──────────────────────────▼───────────────────────┐  │
│  │ 3. Policy, Hash Pinning & Output Governor        │  │
│  │    - Tier Enforcing Gate (Block if tool > meta)  │  │
│  │    - Canonical JSON SHA-256 Hash Verifier        │  │
│  │    - Output Truncation & Binary MIME Detector    │  │
│  │    - Artifact Store (~/.omnigate/artifacts, 600) │  │
│  └──────────────────────────┬───────────────────────┘  │
│                             │                          │
│  ┌──────────────────────────▼───────────────────────┐  │
│  │ 4. Embedded Persistence & Lifecycle             │  │
│  │    - SQLite 3 (better-sqlite3)                   │  │
│  │    - Stdio Supervisor (systemd-run / RSS Watch)  │  │
│  │    - Hard Total Cap: 512MB RAM, Lazy Spawn       │  │
│  │    - Idle Reaping (15m, Stateful Safe)           │  │
│  └──────────────────────────┬───────────────────────┘  │
└─────────────────────────────┼──────────────────────────┘
                              │
       ┌──────────────────────┼──────────────────────┐
       ▼                      ▼                      ▼
┌──────────────┐       ┌──────────────┐       ┌──────────────┐
│ Upstream Stdio│      │ Upstream HTTP│      │ Local Skills │
│(SHA-256 Exec,│       │  Servers     │       │  Catalog     │
│ Lazy, Cgroup)│       │(Figma, Canva,│       │ (Offloaded)  │
│(GitHub, OMP) │       │ Supabase...) │       │              │
└──────────────┘       └──────────────┘       └──────────────┘
```

---

## 5. Skema Database SQLite (Embedded)

```sql
-- Client tokens table (autentikasi per klien)
CREATE TABLE IF NOT EXISTS client_tokens (
    id TEXT PRIMARY KEY,               -- e.g. 'client-hermes-01'
    client_name TEXT NOT NULL,         -- 'hermes' | 'claude-code' | 'cursor'
    token_hash TEXT NOT NULL,          -- SHA-256 dari bearer token
    permissions TEXT DEFAULT 'AGENT',  -- 'AGENT' | 'ADMIN'
    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
    last_used_at DATETIME
);

-- Upstream servers catalog
CREATE TABLE IF NOT EXISTS servers (
    id TEXT PRIMARY KEY,               -- e.g. 'github-biezz-2'
    display_name TEXT NOT NULL,
    transport TEXT NOT NULL,          -- 'stdio' | 'streamable-http'
    command TEXT,                     -- untuk stdio executable path
    command_hash TEXT,                -- SHA-256 dari biner/skrip di filesystem
    args TEXT,                        -- JSON array
    env_var_names TEXT,               -- JSON array referensi nama env (BUKAN isi secret)
    url TEXT,                         -- untuk HTTP/SSE
    status TEXT DEFAULT 'ACTIVE',     -- 'ACTIVE' | 'DEGRADED' | 'DISABLED'
    is_stateful INTEGER DEFAULT 0,    -- 1 = tunda idle reaping, 0 = stateless (15m reap)
    idle_timeout_seconds INTEGER DEFAULT 900,
    created_at DATETIME DEFAULT CURRENT_TIMESTAMP,
    updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
);

-- Tools catalog (fail-closed, canonical hash, diff review)
CREATE TABLE IF NOT EXISTS tools (
    id TEXT PRIMARY KEY,               -- 'server_id::tool_name'
    server_id TEXT NOT NULL REFERENCES servers(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    description_full TEXT NOT NULL,
    description_compact TEXT NOT NULL, -- Kalimat pertama, max 180 chars, deterministik
    schema_json TEXT NOT NULL,
    annotations_json TEXT,             -- Untrusted hint dari upstream
    approved_hash TEXT NOT NULL,       -- Canonical hash yang telah disetujui admin
    pending_hash TEXT,                 -- Canonical hash baru hasil list_changed
    schema_diff_json TEXT,             -- JSON patch perbandingan approved vs pending
    tier INTEGER DEFAULT 1,            -- Default 1: WRITE. (0: READ, 1: WRITE, 2: DESTRUCTIVE)
    is_pinned INTEGER DEFAULT 0,       -- 1 = direct passthrough, 0 = dynamic retrieval
    is_enabled INTEGER DEFAULT 0,      -- Default 0 (nonaktif) untuk tool baru hasil deteksi
    status TEXT DEFAULT 'PENDING_APPROVAL', -- 'ACTIVE' | 'PENDING_APPROVAL' | 'LOCKED_PENDING_REVIEW'
    embedding BLOB,                    -- Float32Array 384 dimensions
    updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
);

-- Skills catalog
CREATE TABLE IF NOT EXISTS skills (
    id TEXT PRIMARY KEY,               -- e.g. 'competitor-news-monitor'
    name TEXT NOT NULL,
    description TEXT NOT NULL,
    file_path TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    is_offloaded INTEGER DEFAULT 1,    -- 1 = via gateway, 0 = native client
    embedding BLOB,
    updated_at DATETIME DEFAULT CURRENT_TIMESTAMP
);

-- Artifacts storage (chmod 600, TTL 24h, support non-teks)
CREATE TABLE IF NOT EXISTS artifacts (
    id TEXT PRIMARY KEY,               -- UUID
    tool_id TEXT NOT NULL,
    session_id TEXT,
    content_path TEXT NOT NULL,        -- Path file mentah di disk (chmod 600)
    byte_size INTEGER NOT NULL,
    char_size INTEGER NOT NULL,
    mime_type TEXT NOT NULL,           -- 'text/plain' | 'application/json' | 'image/png' dsb.
    is_binary INTEGER DEFAULT 0,
    expires_at DATETIME NOT NULL,      -- TTL 24 jam dari waktu pembuatan
    created_at DATETIME DEFAULT CURRENT_TIMESTAMP
);

-- Audit log (privasi ketat & integritas argumen)
CREATE TABLE IF NOT EXISTS audit_logs (
    id TEXT PRIMARY KEY,
    session_id TEXT,
    client_id TEXT REFERENCES client_tokens(id),
    tool_id TEXT,
    action_tier TEXT NOT NULL,         -- 'READ' | 'WRITE' | 'DESTRUCTIVE'
    args_hash TEXT NOT NULL,           -- SHA-256 argumen mentah
    masked_args_json TEXT,             -- Argumen tersanitasi untuk Tier >= 1
    status TEXT NOT NULL,              -- 'SUCCESS' | 'ERROR' | 'TRUNCATED' | 'BLOCKED_TIER'
    latency_ms REAL NOT NULL,
    output_chars INTEGER,
    artifact_id TEXT REFERENCES artifacts(id),
    created_at DATETIME DEFAULT CURRENT_TIMESTAMP
);

CREATE INDEX IF NOT EXISTS idx_tools_server ON tools(server_id);
CREATE INDEX IF NOT EXISTS idx_tools_tier ON tools(tier);
CREATE INDEX IF NOT EXISTS idx_artifacts_expires ON artifacts(expires_at);
CREATE INDEX IF NOT EXISTS idx_audit_created ON audit_logs(created_at);
```

---

## 6. Protokol Evaluasi & Eksperimen Sprint 0 (Pintu Gerbang Implementasi)

> **Peringatan Keras:** Implementasi Sprint 1 DILARANG dimulai sebelum seluruh tahapan Sprint 0 selesai dan menghasilkan dokumen keputusan GO/NO-GO yang ditandatangani. Batas waktu pelaksanaan: **Maksimal 1 Minggu**.

### 6.1 Langkah 0.1 — Rekonsiliasi Angka Token & Dekonstruksi Payload
- Merekam payload HTTP mentah dari client melalui proxy log 9Router pada sesi interaksi aktual.
- Memvalidasi 3 hipotesis selisih token (skema 154K vs UI 685K):
  1. Serializer format overhead.
  2. Duplikasi registrasi tools di client.
  3. **Estimasi penghitungan token yang keliru pada UI host**.
- Membandingkan estimasi UI dengan endpoint resmi `count_tokens` penyedia LLM (Anthropic / OpenAI).

### 6.2 Langkah 0.2 — Audit System Instructions (128K Token)
- Menghitung komposisi token instruksi sistem: aturan default, profil memori, dan 52 berkas skills.
- Mengidentifikasi 5–10 Core Skills yang wajib tetap di native host, dan 40+ domain skills yang dialihkan ke gateway.

### 6.3 Langkah 0.3 — Kurasi Ground Truth & Ambang Batas Pre-Registered
- Menyusun **150 query uji berlabel** (50 Bahasa Indonesia, 70 Bahasa Inggris, 30 multi-tool ambigu).
- **Ambang Batas Wajib (Pre-registered Thresholds — Ditetapkan Sebelum Pengujian):**
  - **Recall@5:** $\ge 0.85$ (85%).
  - **MRR (Mean Reciprocal Rank):** $\ge 0.70$.
  - **Latensi Embedding Query CPU (p95):** $\le 40\text{ ms}$.

### 6.4 Langkah 0.4 — Evaluasi Model Embedder Kandidat
- Menguji dua model pada ground truth 150 query:
  1. `Xenova/paraphrase-multilingual-MiniLM-L12-v2`
  2. `intfloat/multilingual-e5-small`
- Memilih satu pemenang definitif berdasarkan skor Recall@5 dan latensi CPU inferensi INT8.

### 6.5 Langkah 0.5 — Spike Retrieval & Benchmark 3 Lengan (Three-Arm Benchmark)
- **Implementasi Spike:** Prototipe script minimalis (`spike_retrieval.ts`) yang menjalankan in-process MiniSearch BM25 + ONNX Embeddings + RRF fusion.
- **Desain Eksperimen 20 Tugas Nyata:**
  - 20 tugas end-to-end (kategori: coding, debugging, database query, release, devops).
  - Diuji pada **3 Lengan**:
    - **Lengan A (Baseline Penuh):** Seluruh 333 tool dimuat serentak ke context window.
    - **Lengan B (Static Profiling):** Server yang tidak relevan dinonaktifkan per proyek (hanya 2–3 server aktif).
    - **Lengan C (Dynamic Gateway):** Menggunakan pipeline retrieval nyata dari prototype spike.
  - Setiap tugas dijalankan **3 kali (3 runs)** dengan model LLM yang sama, urutan tugas diacak (randomized order). Total 180 run percobaan.
  - **Pelaporan Metrik:** Wajib melaporkan **Median dan Rentang Sebaran (P25, P75, IQR/min-max)**, bukan rata-rata tunggal.
  - **Kalkulasi Biaya:** Memperhitungkan struktur **Prompt Caching** (diskon cache read vs cache write).

### 6.6 Kill Criteria & Ambang Keputusan (GO / NO-GO)
Proyek OmniGate dinyatakan **GAGAL / DIBATALKAN** dan pengembangan dialihkan permanen ke **Lengan B (Static Profiling)** jika terjadi salah satu dari kondisi berikut:
1. **Task Success Rate Lengan C turun > 10%** dibandingkan Lengan B.
2. Latensi tambahan round-trip gateway menambah total waktu penyelesaian tugas > 35%.
3. Konsumsi token turn tambahan (`search_tools` + `describe_tool`) melebihi total penghematan token skema pada sesi kerja tipikal (15–30 turns) setelah memperhitungkan prompt caching.
4. Recall@5 pada ground truth evaluasi < 0.85 atau MRR < 0.70.

**Deliverable Akhir Sprint 0:** Dokumen resmi `SPRINT0_EVAL_REPORT_GO_NOGO.md` yang memuat seluruh tabel data mentah, skrip yang dapat direproduksi, dan vonis keputusan.

---

## 7. Rencana Sprint Implementasi (Hanya Dimulai Jika Verdict GO)

- **Sprint 1 (Fondasi, SQLite & Stdio Supervisor):**
  - Setup Fastify di Node.js 22 LTS, bind `127.0.0.1`, skema SQLite `better-sqlite3`.
  - Process supervisor: `systemd-run` MemoryMax 256M / RSS watcher, lazy spawn, idle reaping 15m (stateful safe).
  - Verifikasi hash biner upstream saat spawn.
  - Verifikasi token per klien dan audit logging bertopeng (`masked_args`).
- **Sprint 2 (Hybrid Retrieval & Meta-Tools Facade):**
  - Integrasi embedder pemenang Sprint 0 via `@huggingface/transformers` (Max 512 tokens input).
  - MiniSearch BM25 + RRF rank fusion.
  - Implementasi 7 meta-tools dengan enforcing tier gate: `search_tools`, `describe_tool`, `invoke_read`, `invoke_write`, `invoke_destructive`, `load_skill`, `read_artifact`.
  - Pinned tools passthrough.
- **Sprint 3 (Output Governor & Canonical Hash Pinning):**
  - Output truncation (12k chars), deteksi MIME biner, penyimpanan artefak berizin `chmod 600` dengan TTL 24 jam.
  - Verifikasi Canonical JSON SHA-256 dan deteksi diff skema.
- **Sprint 4 (Dashboard Monitoring & Production Packaging):**
  - UI statis Vite disajikan Fastify di port 8640 untuk review skema pending dan monitoring status proses.
  - Packaging binary / PM2 daemon configuration.

---

## 8. Backlog Fitur Masa Depan

### 8.1 Admin MCP Server & Tools (Dedicated Control Plane)
- **Deskripsi:** Server MCP terpisah atau endpoint terisolasi untuk memungkinkan agen berhak tinggi (orchestrator) memantau dan mengonfigurasi gateway.
- **Persyaratan Keamanan Wajib:**
  1. Hanya dapat diakses menggunakan token bertipe `permissions = 'ADMIN'`. Token klien biasa dilarang memanggil tool admin.
  2. Terikat hanya pada loopback lokal `127.0.0.1`.
  3. Seluruh tindakan admin (tambah server, ubah status tool, setujui skema diff) wajib dicatat dalam audit log yang bersifat append-only dan immutable.
  4. Role Segregation: Agen pekerja (coding agent / subagent) tidak menerima tool admin untuk mencegah eskalasi hak akses.

### 8.2 Containerized Sandboxing untuk Impor GitHub Publik
- Integrasi runner kontainer rootless (Docker / Podman / bubblewrap) untuk menjalankan server MCP asing dari repositori GitHub publik.
- Pipeline pemindaian statis AST dan model scanner keamanan NVIDIA Spectator sebelum instalasi diizinkan.

---
*Dokumen ini berstatus DRAFT v2.1. Seluruh angka benchmark dan klaim efisiensi wajib dibuktikan secara empiris dalam Sprint 0 sebelum kode gateway Sprint 1 ditulis.*