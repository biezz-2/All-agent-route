# PRD & Tech Stack: OmniGate, Gateway Terpadu MCP, Skill & Tools

> Nama produk bersifat placeholder dan bisa diganti. Versi dokumen: 1.0, 7 November 2026.

## 1. Pertanyaan Riset

Bagaimana merancang dan membangun sebuah platform gateway yang menyatukan semua MCP server, skill, dan tools ke dalam satu endpoint tunggal (pola serupa Composio), dengan mekanisme pemilihan tool dinamis (dynamic tool routing) agar AI utama tidak membakar token untuk membaca skema tool yang tidak dibutuhkan? Deliverable: PRD lengkap berisi arsitektur, pilihan bahasa pemrograman beserta kegunaannya, framework, struktur codebase, desain prompt, database, dan roadmap.

## 2. Ringkasan Eksekutif

1. **Masalahnya nyata dan terukur.** Menyuntikkan seluruh katalog tool ke konteks LLM menyebabkan pemborosan token, biaya, dan penurunan akurasi karena "choice overload"; riset yang mengutip temuan Anthropic menunjukkan akurasi model menurun saat 50+ deskripsi tool dimuat bersamaan ([Zylos Research](https://zylos.ai/research/2026-03-03-ai-agent-tool-use-optimization/)).
2. **Solusi terbukti: semantic tool discovery.** Paper arXiv Maret 2026 membuktikan pendekatan indeks vektor atas deskripsi MCP tools mampu memangkas konsumsi token terkait tool hingga 99,6% dengan hit rate 97,1% pada K=3 dan latensi retrieval di bawah 100 ms ([arXiv 2603.20313](https://arxiv.org/html/2603.20313v1)). Ini menjadi inti platform, bukan sekadar LLM router.
3. **Pola arsitektur sudah tervalidasi industri.** Composio, ToolHive (Stacklok), dan Microsoft mcp-gateway semuanya konvergen pada pola yang sama: satu endpoint gateway, agregasi banyak MCP server di belakangnya, kebijakan akses terpusat, dan audit log per panggilan ([Composio](https://composio.dev/mcp-gateway), [ToolHive](https://github.com/stacklok/toolhive), [Microsoft mcp-gateway](https://github.com/microsoft/mcp-gateway)).
4. **Rekomendasi stack utama: TypeScript + Python + PostgreSQL/pgvector.** TypeScript untuk gateway core (SDK MCP resmi versi stabil mengimplementasikan spec 2026-07-28 dan sudah punya OpenTelemetry bawaan), Python untuk layanan router AI (ekosistem embedding dan eval terkaya), PostgreSQL + pgvector untuk registry, embeddings, dan audit dalam satu database.
5. **Strategi hemat token terbaik: facade dengan 3 meta-tools.** AI utama hanya melihat `search_tools`, `describe_tool`, dan `call_tool`. Skema penuh ratusan tool tidak pernah masuk konteks; skema diambil on-demand. Ini pola yang dipakai gateway open source lain dan konsisten dengan temuan paper semantic discovery.
6. **Differentiator dibanding Composio: self-hosted, token-first, dan polyglot terhadap skill.** Composio adalah SaaS dengan fokus compliance enterprise; celah pasar Anda adalah gateway lokal/self-hosted yang menghitung penghematan token secara eksplisit dan menyatukan MCP + skill + REST tools dalam satu indeks semantik.

## 3. Metodologi

- **Sudut pencarian:** (1) arsitektur dan fitur platform pembanding (Composio, ToolHive, Microsoft mcp-gateway, eznix86/mcp-gateway, LiteLLM), (2) riset akademik tentang dynamic tool selection dan tool retrieval, (3) spesifikasi resmi MCP dan SDK resmi, (4) perbandingan database vektor.
- **Jenis sumber:** spesifikasi protokol resmi, repo GitHub proyek aktif, paper arXiv, dokumentasi produk, artikel perbandingan teknis.
- **Limitasi:** angka performa paper akademik berasal dari benchmark penulisnya (140 query, 121 tools, 5 MCP server), belum tentu identik dengan kondisi produksi Anda; fitur Composio berdasarkan dokumentasi publik, bukan pengujian langsung; tidak ada akses ke data internal pengguna saat riset ini.

## 4. Brainstorm & Positioning

### 4.1 Konsep produk

Platform gateway yang:

- Menampung semua MCP server (stdio maupun remote), skill (deskripsi SKILL.md), dan REST/tools kustom dalam satu registry.
- Mengindeks setiap tool secara semantik (embedding atas nama + deskripsi + parameter).
- Hanya mengekspos segelintir meta-tools ke AI utama sehingga konteks tetap ramping.
- Mengukur dan menampilkan penghematan token sebagai metrik kelas satu (token saved dashboard).
- Bisa dipakai AI apa pun yang mendukung MCP: Claude, Cursor, VS Code Copilot, atau agent buatan sendiri.

### 4.2 Lanskap kompetitif

| Platform | Model | Bahasa | Poin kuat | Celah yang bisa Anda isi |
| --- | --- | --- | --- | --- |
| [Composio MCP Gateway](https://composio.dev/mcp-gateway) | SaaS (1.500+ apps, 1 miliar+ tool call terproses, audit per panggilan, SOC 2) | Closed source | Managed auth, routing layer, audit, enterprise | Self-hosted, tanpa vendor lock-in, kontrol data penuh |
| [ToolHive (Stacklok)](https://github.com/stacklok/toolhive) | Open source | Go | Isolasi container per MCP server, vMCP agregasi, registry, K8s operator | Fokus ke operasi/sekuritas, bukan optimasi token semantik |
| [Microsoft mcp-gateway](https://github.com/microsoft/mcp-gateway) | Open source | .NET | Reverse proxy, routing stateful per sesi, K8s | Tidak ada semantic retrieval atau dashboard hemat token |
| [eznix86/mcp-gateway](https://github.com/eznix86/mcp-gateway) | Open source | TypeScript | BM25 search (MiniSearch), format `serverKey::toolName`, facade ringan | Pencarian leksikal saja, tanpa embedding semantik multibahasa |
| [LiteLLM](https://docs.litellm.ai/) | Open source | Python | Gateway LLM OpenAI-compatible, mendukung MCP tools | Gateway untuk model, bukan registry tool dengan routing semantik |

**Kesimpulan positioning:** gabungan "facade hemat token ala eznix86 + semantic discovery ala paper arXiv + agregasi multi-server ala ToolHive + UX dashboard ala Composio" dalam paket self-hosted.

## 5. Arsitektur Platform

### 5.1 Diagram arsitektur

```mermaid
flowchart TD
  A["AI Agent (Claude, Cursor, custom)"] --> B["Gateway Core (TypeScript + Fastify)"]
  B --> C["Semantic Router (Python + FastAPI)"]
  C --> D[("PostgreSQL + pgvector")]
  C --> E[("Redis (cache routing & sesi)")]
  B --> F["Policy Engine & Credential Vault"]
  B --> G["MCP Server 1"]
  B --> H["MCP Server 2"]
  B --> I["Skill Registry"]
  B --> J["REST Tool Adapters"]
  F --> D
```

### 5.2 Alur permintaan (hemat token)

```mermaid
sequenceDiagram
  participant A as AI Agent
  participant G as Gateway Core
  participant R as Semantic Router
  participant D as Postgres + pgvector
  participant M as MCP Server upstream
  A->>G: search_tools("buat jadwal meeting besok")
  G->>R: query + konteks sesi
  R->>D: hybrid search (BM25 + vektor, fusi RRF)
  D-->>R: top-K tools (nama + deskripsi 1 baris)
  R-->>G: manifest ringkas (3-5 tools)
  G-->>A: manifest hemat token (skema penuh TIDAK dikirim)
  A->>G: describe_tool("gcal_create_event")
  G-->>A: JSON schema lengkap on-demand
  A->>G: call_tool("gcal_create_event", args)
  G->>M: tools/call (JSON-RPC)
  G->>G: cek policy + tulis audit log
  M-->>G: hasil eksekusi
  G-->>A: hasil ke agent
```

### 5.3 Komponen utama

1. **Gateway Core (facade MCP):** satu endpoint Streamable HTTP yang jadi satu-satunya koneksi bagi AI agent. Menerjemahkan meta-tools menjadi panggilan ke server upstream, menangani version negotiation MCP, dan menyimpan audit log per panggilan (pola yang sama dipakai Composio untuk chain of custody, lihat [dokumentasi MCP Composio](https://composio.dev/content/how-mcp-works)).
2. **Registry & Indexer:** terhubung ke setiap MCP server (stdio/HTTP/SSE), memanggil `tools/list`, menyimpan metadata ke PostgreSQL, membuat embedding deskripsi tool, dan me-refresh saat `tools/list_changed` tiba. Registry juga mengindeks skill: SKILL.md diperlakukan sebagai "tool" dengan deskripsi semantik.
3. **Semantic Router (hybrid retrieval):** gabungan pencarian leksikal BM25 dan pencarian vektor (cosine similarity) yang difusi dengan Reciprocal Rank Fusion. BM25 menangkap kecocokan nama tool yang eksak (pola MiniSearch pada gateway open source lain), vektor menangkap maksud user berbahasa natural, termasuk bahasa Indonesia (gunakan embedding model multibahasa).
4. **Policy Engine & Credential Vault:** RBAC per tool (least privilege), enkripsi kredensial OAuth/API key per server, rotasi token. Spesifikasi MCP sendiri tidak menegakkan isolasi kredensial, sehingga lapisan ini wajib ditambahkan ([Composio, enterprise MCP patterns](https://composio.dev/content/enterprise-mcp-deployment-patterns)).
5. **Usage & Savings Tracker:** menghitung estimasi token skema tool yang "tidak jadi dikirim" per sesi, basis dari dashboard penghematan.
6. **Admin Dashboard:** kelola server, lihat indeks, atur policy, pantau audit dan penghematan.

### 5.4 Dua mode pemakaian

- **Mode A (MCP native, disarankan):** agent memakai meta-tools `search_tools` / `describe_tool` / `call_tool`. Nol dependensi pada LLM router, latensi rendah.
- **Mode B (REST routing API):** endpoint `POST /v1/route` menerima `user_input`, lalu router menjalankan LLM kecil (Haiku / GPT-4o-mini class) yang memilih tool maksimal K buah dan mengembalikan skema penuhnya untuk disuntikkan ke AI utama. Ini mengimplementasikan pola prompt 2-tahap dari brainstorm awal Anda, berguna untuk agent yang tidak bisa memanggil MCP secara dinamis. Biaya LLM router bisa ditekan karena input router hanya daftar nama tool ringkas, bukan skema penuh.

## 6. Tech Stack

### 6.1 Bahasa pemrograman dan kegunaannya

| Bahasa | Peran di platform | Alasan |
| --- | --- | --- |
| **TypeScript** | Gateway core, facade MCP, SDK client, Admin dashboard, tipe bersama | SDK MCP TypeScript resmi adalah implementasi stabil spec 2026-07-28 dan kini punya OpenTelemetry bawaan ([modelcontextprotocol/typescript-sdk](https://github.com/modelcontextprotocol/typescript-sdk)); tipe JSON schema end-to-end mencegah bug kontrak tool; ekosistem Node kuat untuk I/O concurrency tinggi |
| **Python** | Semantic Router, pipeline embedding, evaluasi (hit rate, MRR), integrasi LiteLLM | Ekosistem AI terkaya: sentence-transformers, fastembed, LiteLLM; mudah ganti model embedding tanpa menulis ulang gateway ([LiteLLM](https://docs.litellm.ai/)) |
| **Go (opsional, fase lanjut)** | CLI operator, proxy plane berperforma tinggi | Mengikuti pola ToolHive (Go) untuk distribusi single-binary CLI dan K8s operator ([ToolHive](https://github.com/stacklok/toolhive)) |
| **SQL (PostgreSQL dialect)** | Skema registry, kebijakan, audit, query analitik penghematan | Satu database untuk data relasional dan vektor lewat pgvector; transaksi dan join antara metadata tool dan log pemakaian |
| **Bash + YAML** | CI/CD, Docker Compose, K8s manifests | Otomasi deploy self-hosted |

**Prinsip: dua bahasa inti saja (TS + Python).** Jangan menambah bahasa ketiga sebelum MVP terbukti; Go hanya jika nanti butuh CLI terdistribusi.

### 6.2 Framework dan library

| Layer | Pilihan | Alternatif | Catatan |
| --- | --- | --- | --- |
| Gateway API | **Fastify (Node.js)** | Hono, Express | Overhead rendah, validasi JSON schema bawaan, cocok untuk proxy |
| MCP protocol | **MCP TypeScript SDK v2** | Python SDK (jika gateway ditulis Python) | Spec 2026-07-28; dukungan stdio, Streamable HTTP, otel |
| Router service | **FastAPI + Pydantic + uv** | Litestar | Standar de facto layanan AI Python; validasi request/response ketat |
| LLM abstraction | **LiteLLM** | langsung openai sdk | Satu API untuk router LLM dari vendor mana pun; ada pencatatan biaya |
| Embedding | **bge-m3 (self-host)** atau text-embedding-3-small (API) | Cohere embed, voyage | bge-m3 multibahasa: penting karena query Anda bisa dalam bahasa Indonesia |
| Hybrid search | **Postgres FTS (BM25-ish) + pgvector HNSW + RRF** | MiniSearch, Meilisearch | Cukup untuk <1 juta tools; MiniSearch cukup untuk prototipe in-memory |
| Dashboard | **Next.js + Tailwind + shadcn/ui** | Remix, Vite+React | SSR, routing, dan komponen tabel/dashboard cepat dibangun |
| Cache & antrean | **Redis + BullMQ** | Celery | Cache hasil routing per (query-hash, sesi); antrean reindex tool |
| Observability | **OpenTelemetry + Langfuse + Grafana** | LangSmith, Jaeger | Trace per panggilan tool; latensi p95 router dan gateway |
| Testing | **Vitest (TS) + pytest (Python) + Playwright (E2E)** | Jest | Kontrak meta-tools wajib ada test integrasi terhadap MCP server asli |
| Monorepo | **pnpm + Turborepo, uv untuk Python** | Nx | Build cache lintas paket |

### 6.3 Database dan penyimpanan

| Kebutuhan | Pilihan | Justifikasi |
| --- | --- | --- |
| Registry tool, user, policy, audit | **PostgreSQL 16** | Satu sumber kebenaran relasional; audit per tool call seperti pola Composio |
| Embedding deskripsi tool & query | **pgvector (ekstensi PostgreSQL) dengan indeks HNSW** | Menjaga vektor di samping metadata: satu backup, satu transaksi, join langsung ke data tool. Literatur perbandingan 2026 menyarankan mulai dari pgvector saat baris dan embedding masih di Postgres yang sama, dan pindah ke Qdrant saat skala/pemfilteran berat menuntutnya ([Encore](https://encore.dev/articles/pgvector-vs-qdrant), [Layerbase](https://layerbase.com/blog/pgvector-vs-qdrant)) |
| Cache sesi, rate limit, hasil routing | **Redis 7** | TTL alami untuk cache routing; pub/sub untuk `tools/list_changed` |
| File skill & dokumen | Volume filesystem / S3-compatible (MinIO) | SKILL.md dan aset skill tidak masuk database |
| Secret / kredensial | Enkripsi AES-256-GCM di vault tabel, kunci via env/KMS; HashiCorp Vault opsional | Composio menempatkan managed auth sebagai lapisan terpisah karena MCP tidak menegakkannya |

**Skema inti (ringkas):**

- `servers` (id, name, transport, endpoint, status, owner)
- `tools` (id, server_id, name, display_name, description_full, description_compact, schema_json, auth_scope, token_estimate, enabled)
- `skills` (id, name, path, description, embedding_source, enabled)
- `embeddings` (tool_id / skill_id, model, vector, tsv leksikal) atau kolom `vector` langsung di tabel tools/skills
- `policies` (principal, tool_id / pattern, effect: allow|deny, max_calls)
- `credentials` (server_id, type, ciphertext, expires_at)
- `sessions` (id, agent, user, model, context)
- `routing_decisions` (session_id, query, retrieved_tools, hit, latency_ms, method: hybrid|llm)
- `tool_calls` (id, session_id, tool_id, args_hash, status, latency_ms, tokens_out_estimate, created_at)
- `savings_daily` (date, session_id, schema_tokens_not_sent, llm_tokens_saved, est_cost_saved)

### 6.4 Infrastruktur

- **Dev:** Docker Compose (gateway, router, postgres+pgvector, redis, dashboard, Langfuse).
- **Produksi awal:** satu VPS/Fly.io/Railway dengan Compose; skala lanjut: Kubernetes (pola yang sama dengan [Microsoft mcp-gateway](https://github.com/microsoft/mcp-gateway)).
- **CI/CD:** GitHub Actions: lint, typecheck, unit, test integrasi MCP, build image, deploy.
- **Keamanan:** API key per agent, HTTPS wajib, deny-by-default pada policy.

## 7. Codebase (struktur monorepo)

```text
omnigate/
├── apps/
│   ├── gateway/            # Fastify + MCP TS SDK: facade, policy, audit (TS)
│   │   ├── src/
│   │   │   ├── server/        # bootstrap Fastify, Streamable HTTP endpoint
│   │   │   ├── facade/        # meta-tools: search_tools, describe_tool, call_tool
│   │   │   ├── upstream/      # manajemen koneksi MCP server (stdio + remote)
│   │   │   ├── policy/        # RBAC, rate limit, credential vault
│   │   │   └── audit/          # penulisan tool_calls, savings tracker
│   │   └── test/
│   ├── router/             # FastAPI: hybrid retrieval + LLM rerank (Python)
│   │   ├── app/
│   │   │   ├── api/           # POST /v1/route, /v1/index/refresh
│   │   │   ├── retrieval/     # BM25 + pgvector + RRF
│   │   │   ├── embedder/      # bge-m3 / OpenAI embeddings, fallback chain
│   │   │   └── llm_router/    # prompt 2-tahap, JSON parse + retry
│   │   └── tests/
│   ├── dashboard/          # Next.js: registry, policy, audit, savings (TS)
│   └── eval/               # benchmark hit rate & MRR (Python)
├── packages/
│   ├── sdk/                # SDK client TypeScript untuk integrasi agent kustom
│   └── shared-types/       # kontrak JSON lintas service (OpenAPI + zod)
├── infra/
│   ├── docker-compose.yml
│   ├── k8s/
│   └── migrations/         # SQL migrasi (servers, tools, embeddings, ...)
├── docs/
│   ├── prd.md              # dokumen ini
│   └── prompts/
└── turbo.json, pnpm-workspace.yaml, pyproject.toml, .github/workflows/
```

Aturan kontrak: `packages/shared-types` adalah satu-satunya tempat mendefinisikan bentuk `ToolManifest`, `RouteDecision`, dan `CallResult`; gateway dan router mengimpor dari sana supaya tidak ada drift.

## 8. Desain Prompt

### 8.1 Prompt Router (Mode B, LLM selection) — disempurnakan dari draft Anda

```text
Anda adalah Tool Router untuk OmniGate. Tugas Anda HANYA memilih tools, bukan menjawab.

KONTEKS:
[AVAILABLE_TOOLS_COMPACT] daftar: name | deskripsi satu baris | server
(Tidak ada skema parameter di tahap ini; hanya baris ringkas untuk hemat token.)

ATURAN:
1. Pilih MAKSIMAL {K} tools yang benar-benar diperlukan untuk USER_INPUT.
2. Jika tidak ada yang relevan, kembalikan {"selected_tools": [], "reason": "no_match"}.
3. Utamakan tool yang secara eksplisit dibutuhkan; tool yang "mungkin berguna nanti" TIDAK dipilih.
4. Self-check sebelum output: untuk setiap tool terpilih, tulis satu kalimat bukti
   dari USER_INPUT. Hapus tool yang buktinya tidak bisa dipertahankan
   (anti-fallacy check terhadap bias popularitas).
5. Output HANYA JSON murni, tanpa markdown fence.

OUTPUT:
{"selected_tools": ["..."], "confidence": 0.0-1.0, "reason": "..."}

Jika confidence < 0.5, tambahkan "needs_clarification": true.

USER_INPUT: {user_input}
```

Perbaikan penting dibanding draft awal: (a) input router hanya baris ringkas, bukan skema penuh, sehingga biaya router jauh lebih murah; (b) ada skor confidence agar sistem bisa fallback ke hybrid retrieval ketika router ragu; (c) langkah self-check memaksa justifikasi per tool, mengurangi pemilihan tool karena nama populer saja. Riset menyebut model cenderung reflexive tool-calling; framework alignment menekankan pentingnya model tahu batas pengetahuannya ([Zylos Research](https://zylos.ai/research/2026-03-03-ai-agent-tool-use-optimization/), [AutoTool](https://ar5iv.labs.arxiv.org/html/2512.13278)).

### 8.2 Prompt Executor (AI utama)

```text
Anda adalah AI Eksekutor. Anda terhubung ke OmniGate Gateway.

ALUR KERJA WAJIB:
1. Untuk setiap kebutuhan aksi/eksternal, panggil `search_tools` dengan query
   natural language yang menjelaskan MAKSUD Anda (bukan nama tool).
2. Baca manifest hasil. Jika perlu detail parameter, panggil `describe_tool`
   untuk tool yang kandidat kuat saja (jangan describe semuanya).
3. Eksekusikan lewat `call_tool` dengan argumen valid sesuai skema.
4. Jika hasil `search_tools` tidak ada yang cocok, JANGAN menebak nama tool.
   Sampaikan ke user informasi apa yang Anda butuhkan.

BATASAN:
- Jangan mengulang `search_tools` dengan query identik.
- Setelah maksimal 3 iterasi pencarian tanpa hasil, hentikan dan minta klarifikasi.
```

### 8.3 Prompt Kompresi Deskripsi (pipeline indexing, dijalankan offline)

```text
Ringkas deskripsi tool MCP berikut menjadi SATU baris maksimal 20 kata yang:
1. Menyebut AKSI utama + OBJEK utama (misal: "membuat event Google Calendar").
2. Tetap dapat dicocokkan secara semantik dengan permintaan user berbahasa natural.
3. Tidak menyebut detail parameter, error, atau catatan implementasi.

Name: {tool_name}
Full description: {description_full}
Output: hanya satu baris teks.
```

Pipeline indexing menyimpan dua versi deskripsi: `description_full` untuk `describe_tool`, `description_compact` untuk manifest dan sumber embedding. Inilah yang membuat manifest 3-5 tools hanya puluhan token, bukan ribuan.

## 9. PRD Inti

### 9.1 Masalah

- AI dengan banyak MCP/skill/tools terpasang membaca seluruh skema di setiap sesi, memboroskan token dan menurunkan akurasi pemilihan tool.
- Kredensial tersebar di banyak file konfigurasi; tidak ada audit terpusat.
- Menambah tool baru berarti mengedit konfigurasi tiap agent.

### 9.2 Tujuan

- G1: mengurangi token terkait tool per sesi >= 90% dibanding memuat semua skema.
- G2: hit rate pemilihan tool >= 95% pada K=5 (benchmark internal, target konservatif di bawah 97,1% yang dilaporkan paper pada K=3).
- G3: latensi tambahan end-to-end karena gateway < 300 ms (p95) di Mode A.
- G4: satu URL untuk semua tools; menambah/mematikan tool tanpa menyentuh agent.

### 9.3 Persona

- **Power user AI (Anda):** memiliki 20-200 tools lintas MCP, skill, dan API; butuh kontrol penuh; self-host.
- **Agent builder:** membangun agent kustom; ingin satu SDK dan satu endpoint.
- (Fase lanjut) **Tim kecil:** butuh RBAC, audit, dan berbagi koneksi.

### 9.4 User stories terpilih

- Sebagai user, saya ingin menghubungkan agent mana pun ke satu endpoint MCP dan langsung hemat token tanpa mengubah agent.
- Sebagai user, saya ingin mencari tool dengan bahasa sehari-hari (termasuk Indonesia) dan mendapatkan manifest <= 5 tools relevan.
- Sebagai user, saya ingin skema penuh tool hanya dikirim saat tool itu benar-benar akan dipakai.
- Sebagai user, saya ingin dashboard yang menampilkan estimasi token dan biaya yang dihemat.
- Sebagai admin, saya ingin menonaktifkan satu tool untuk satu agent tanpa memutus koneksi server lain.

### 9.5 Functional requirements

| ID | Kebutuhan | Prioritas |
| --- | --- | --- |
| FR-01 | Gateway MCP tunggal (Streamable HTTP) dengan meta-tools `search_tools`, `describe_tool`, `call_tool` | P0 |
| FR-02 | Konektor upstream: MCP stdio, MCP remote (HTTP/SSE), skill filesystem, REST tool kustom | P0 |
| FR-03 | Registry + indeks semantik otomatis; reindex saat `tools/list_changed` | P0 |
| FR-04 | Hybrid retrieval BM25 + vektor + RRF; K default 5, dikonfigurasi per sesi | P0 |
| FR-05 | REST `POST /v1/route` (Mode B) dengan LLM router + fallback hybrid | P1 |
| FR-06 | Credential vault terenkripsi per server, rotasi manual + alarm kedaluwarsa | P0 |
| FR-07 | Policy engine: allow/deny per agent per tool, rate limit, deny-by-default | P1 |
| FR-08 | Audit log setiap panggilan tool: siapa, tool apa, status, latensi | P0 |
| FR-09 | Savings tracker: estimasi token tidak terkirim + biaya dihemat, agregasi harian | P1 |
| FR-10 | Dashboard admin: kelola server/tool/skill, policy, audit, grafik penghematan | P1 |
| FR-11 | SDK TypeScript + panduan integrasi Claude/Cursor/agent kustom | P1 |
| FR-12 | Ekspor audit CSV/JSON | P2 |

### 9.6 Non-functional requirements

- Latensi routing p95 < 300 ms (hybrid, tanpa LLM); paper acuan menunjukkan retrieval semantik bisa < 100 ms ([arXiv 2603.20313](https://arxiv.org/html/2603.20313v1)).
- Gateway stateless di depan Redis/Postgres agar bisa direplikasi.
- Kontrak tervalidasi: seluruh skema tool divalidasi JSON schema sebelum diindeks.
- Observability: trace OTel per request; setiap routing decision tercatat dengan metode dan hasil.
- Keamanan: kredensial tidak pernah masuk log; masking args sensitif di audit.

### 9.7 Metrik sukses (KPI)

| Metrik | Definisi | Target |
| --- | --- | --- |
| Token reduction | 1 - (token tool yang dikirim / token jika semua skema dikirim) | >= 90% |
| Hit rate @K=5 | % query di mana tool yang benar masuk hasil | >= 95% |
| MRR | Mean reciprocal rank hasil routing | >= 0.85 |
| Latensi p95 routing | search_tools end-to-end | < 300 ms |
| Call success rate | call_tool non-error / total | >= 99% |

### 9.8 Roadmap

- **Fase 0 (MVP, 2-3 minggu):** gateway Fastify + registry + pgvector + 3 meta-tools; uji dengan Claude/Cursor; docker compose. Definisi selesai: 3 MCP server nyata, 50+ tools, manifest < 200 token.
- **Fase 1 (bulan 2):** dashboard dasar, audit log, credential vault, savings tracker.
- **Fase 2 (bulan 3-4):** Mode B LLM router, skill registry penuh, policy RBAC, eval harness (hit rate/MRR) berjalan di CI.
- **Fase 3 (opsional):** multi-tenant, sharing connection antar agent, CLI Go/K8s operator, opsi SaaS.

### 9.9 Risiko

| Risiko | Dampak | Mitigasi |
| --- | --- | --- |
| Retrieval salah kaprah untuk query berbahasa Indonesia | Hit rate turun | Embedding multibahasa (bge-m3); benchmark eval dengan query bahasa Indonesia sejak Fase 0 |
| Nama tool duplikat antar server | Konflik routing | Namespaced ID `serverKey::toolName` (pola gateway open source lain) |
| Upstream server mati | Tool gagal dipanggil | Health check per server, status di manifest, circuit breaker |
| Kebocoran kredensial | Kerentanan serius | Enkripsi at-rest, masking log, deny-by-default |
| Biaya LLM router (Mode B) | Margin biaya | Default hybrid tanpa LLM; LLM hanya saat confidence rendah |
| Overload pilihan saat hasil K besar | Akurasi turun | K default kecil (3-5), manifest satu baris per tool |

## 10. Catatan Sumber

| Sumber | Kredibilitas | Terakhir diperbarui |
| --- | --- | --- |
| [Semantic Tool Discovery for LLMs (arXiv 2603.20313)](https://arxiv.org/html/2603.20313v1) | 5/5 | 2026-03-19 |
| [MCP Specification 2026-07-28](https://modelcontextprotocol.io/specification/2026-07-28) | 5/5 | 2026-07-28 |
| [MCP TypeScript SDK (GitHub)](https://github.com/modelcontextprotocol/typescript-sdk) | 5/5 | - |
| [Composio MCP Gateway](https://composio.dev/mcp-gateway) | 4/5 | - |
| [Composio: How MCP works](https://composio.dev/content/how-mcp-works) | 4/5 | 2026-09-04 |
| [Composio: Enterprise MCP deployment patterns](https://composio.dev/content/enterprise-mcp-deployment-patterns) | 4/5 | - |
| [ToolHive (Stacklok, GitHub)](https://github.com/stacklok/toolhive) | 4/5 | - |
| [ToolHive: Virtual MCP Server Architecture](https://github.com/stacklok/toolhive/blob/main/docs/arch/10-virtual-mcp-architecture.md) | 4/5 | - |
| [Microsoft MCP Gateway (GitHub)](https://github.com/microsoft/mcp-gateway) | 4/5 | - |
| [eznix86/mcp-gateway (GitHub)](https://github.com/eznix86/mcp-gateway) | 3/5 | - |
| [Zylos Research: AI Agent Tool-Use Optimization](https://zylos.ai/research/2026-03-03-ai-agent-tool-use-optimization/) | 3/5 | 2026-03-03 |
| [AutoTool: Dynamic Tool Selection (arXiv 2512.13278)](https://ar5iv.labs.arxiv.org/html/2512.13278) | 4/5 | 2025-12 |
| [Dynamic Tool Dependency Retrieval (arXiv 2512.17052)](https://arxiv.org/html/2512.17052v1) | 4/5 | 2025-12 |
| [LiteLLM Documentation](https://docs.litellm.ai/) | 4/5 | 2026-11-05 |
| [Encore: pgvector vs Qdrant (2026)](https://encore.dev/articles/pgvector-vs-qdrant) | 3/5 | 2026-10-10 |
| [Layerbase: pgvector vs Qdrant](https://layerbase.com/blog/pgvector-vs-qdrant) | 3/5 | 2026-09-11 |

**Konflik dan catatan:** angka 99,6% penghematan token berasal dari benchmark penulis paper (121 tools, 5 server); skala dan bahasa query Anda berbeda, jadi target PRD diturunkan konservatif ke 90% dan perlu eval sendiri. Composio adalah vendor komersial sehingga klaim fiturnya bersifat marketing-facing; dipakai hanya sebagai referensi pola, bukan bukti teknis independen.

## 11. Pertanyaan Terbuka

1. Berapa jumlah aktual MCP/skill/tools Anda hari ini? Kalau hanya < 30 tools total dan jarang berubah, penghematan via semantic routing mungkin kecil dibanding biaya operasinya; opsi lebih murah: manifest kategori statis.
2. Mode mana yang jadi prioritas: Mode A (agent memanggil meta-tools, umum untuk Claude/Cursor) atau Mode B (API routing untuk agent kustom Anda sendiri)?
3. Apakah self-host murni (data sensitif tidak keluar VPS) atau boleh pakai API embedding eksternal? Ini menentukan pilihan bge-m3 lokal vs OpenAI embeddings.
4. Apakah skill perlu dievaluasi (skrip persiapan, hooks) di gateway, atau cukup diperlakukan sebagai tool deskriptif read-only?
5. Apakah platform ini niatnya jadi produk publik/SaaS atau alat internal pribadi? Jawabannya mengubah prioritas Fase 3 (multi-tenant, billing).

## 12. Rekomendasi & Langkah Berikutnya

1. **Mulai dari Mode A + hybrid retrieval, bukan LLM router.** Tanpa biaya LLM tambahan, latensi rendah, dan sudah terbukti di literatur. Mode B disusulkan belakangan untuk agent yang tidak fleksibel.
2. **Mulai dari 3 MCP server asli milik Anda.** Uji nyata mengalahkan benchmark sintetis: ukur token manifest vs skema penuh di sesi Claude/Cursor nyata pada minggu pertama.
3. **Bangun eval harness sejak Fase 0.** Simpan 30-50 query nyata Anda (campuran Indonesia + Inggris), ukur hit rate @K setiap perubahan indeks; ini mencegah regresi kualitas routing.
4. **Kunci stack:** TypeScript (Fastify + MCP SDK resmi) untuk gateway, Python (FastAPI + LiteLLM) untuk router, PostgreSQL + pgvector untuk registry/embedding/audit, Redis untuk cache, Next.js untuk dashboard, Docker Compose untuk self-host.
5. **Baca pembanding sebelum menulis kode:** desain vMCP ToolHive (agregasi + resolusi konflik nama) dan skema `serverKey::toolName` gateway TS agar tidak mengulang kesalahan desain yang sudah dipecahi orang lain.
6. **Ukur penghematan dari hari pertama.** Savings tracker bukan fitur kosmetik; itu angka yang menjual platform (ke diri sendiri maupun calon pengguna).