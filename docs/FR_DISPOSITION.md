# Disposisi Functional Requirements — PRD v1.0 vs Realita Audit 2026-11-15

> Sumber FR: `docs/prd-&-tech-stack-omnigate-gateway-terpadu-mcp-skill-&-tools.md` §9.5 (FR-01..FR-12).
> Acuan evolusi: `docs/TECH_STACK_FINAL.md` v2.2 + hasil verifikasi kode di `src/` pada audit 2026-11-15.
> **Konteks penentu:** Sprint 0 menghasilkan vonis **NO-GO OmniGate** (`benchmarks/sprint0/SPRINT0_STATE.md` §1).
> Artinya hampir semua FR di bawah berstatus "ditunda menunggu keputusan manusia", bukan sekadar backlog teknis.

Legenda status: **implemented** = kode ada & teruji · **partial** = sebagian jalan · **deferred** = ditunda menunggu data/keputusan · **dropped** = diusulkan keluar scope.

| FR | Kebutuhan (PRD v1.0) | Status Audit 2026-11-15 | Alasan / Bukti | Butuh Keputusan Manusia? |
| :--- | :--- | :--- | :--- | :--- |
| **FR-01** | Gateway MCP tunggal (Streamable HTTP) dengan meta-tools `search_tools`, `describe_tool`, `call_tool` | **Partial** | Facade MCP ada via **stdio** (`src/mcp/server.ts`, `src/index.ts`) dengan 6 meta-tools — tetapi `call_tool` generik **digantikan** 3 meta-tool bervonis tier (`invoke_read/write/destructive`) + `read_artifact` sesuai spec v2.2 §2.1. Transport HTTP/Streamable HTTP belum ada; Fastify terinstall tapi tak dipakai. Upstream executor masih mock. | Ya — transport HTTP diperlukan hanya jika klien non-stdio (claude.ai remote dsb.) jadi target; pertimbangkan drop HTTP untuk scope Hermes-lokal. |
| **FR-02** | Konektor upstream: MCP stdio, MCP remote (HTTP/SSE), skill filesystem, REST kustom | **Deferred** | Tidak ada koneksi upstream nyata sama sekali (`index.ts:11-19` mock). Sprint 0 membuktikan native Hermes sudah menyelesaikan discovery tool dengan baik (NO-GO). | **Ya — blocker utama.** Melanjutkan FR-02 berarti membangun ulang apa yang terbukti redundan vs perbaikan `tool_search` Hermes. |
| **FR-03** | Registry + indeks semantik otomatis; reindex saat `tools/list_changed` | **Partial** | Skema `tools`/`servers`/`skills` + index MiniSearch in-memory ada (`schema.ts`, `engine.ts`, `reloadIndex()` di `gateway.ts:42`). Tidak ada koneksi upstream → `list_changed` tidak mungkin; embedding belum ada → indeks belum "semantik". | Ya — bergantung FR-02; embedding model hanya layak dibangun jika GO. |
| **FR-04** | Hybrid retrieval BM25 + vektor + RRF; K default 5 | **Deferred** | Hanya lexical MiniSearch (BM25-ish) yang ada. Vector store, RRF fusion, dan konfigurasi K per sesi belum diimplementasikan; spec v2.2 menaruhnya di Sprint 2 yang digerbang Sprint 0 — dan Sprint 0 = NO-GO. | Ya — kalau NO-GO final, seluruh FR-04 di-drop bersama gateway. |
| **FR-05** | REST `POST /v1/route` (Mode B) LLM router + fallback hybrid | **Dropped (usulan)** | Tidak ada endpoint HTTP; spec v2.2 §3 Non-Goals eksplisit: "Bukan LLM Router: Dilarang mengimplementasikan routing model bahasa (sudah ditangani 9Router)". Review `Kritisi-oleh-claude.md` §2.8 juga membongkar kontradiksi Mode B. | **Ya — konfirmasi drop.** PRD menandai P1; v2.2 menghapusnya. Perlu tanda tangan manusia untuk mencoret resmi dari PRD. |
| **FR-06** | Credential vault terenkripsi per server, rotasi + alarm kedaluwarsa | **Deferred** | Spec v2.2 §2.4 justru **melarang** simpan kredensial di SQLite (bahkan terenkripsi); sumber rahasia resmi = env vars + `~/.omnigate/secrets.env` chmod 600 + keyring opsional. Tidak ada satupun yang diimplementasikan; `env_var_names` di skema hanya referensi nama. | **Ya — pendekatan berubah.** Keputusan: (a) secrets.env sederhana, (b) OS keyring, (c) HashiCorp Vault — PRD vault AES-GCM sudah tidak applicable. |
| **FR-07** | Policy engine: allow/deny per agent per tool, rate limit, deny-by-default | **Deferred (model berubah)** | Tidak ada policy engine. Spec v2.2 menggantinya dengan model berbeda: tier gate fail-closed + approval workflow (`approved_hash`/`pending_hash`) + auth per-klien. RBAC per-agent-per-tool dan rate limit tidak ada padanannya di v2.2. | **Ya — gap nyata.** Kalau proyek lanjut, perlu keputusan: apakah tier+approval cukup, atau RBAC per-agent tetap diperlukan (kolom `permissions` di `client_tokens` sudah disiapkan). |
| **FR-08** | Audit log setiap panggilan tool: siapa, tool apa, status, latensi | **Implemented (parsial)** | `audit_logs` + `logAudit()` menulis `args_hash` SHA-256 + `masked_args_json` (regex redaksi key & value pola secret, `security.ts:68`) untuk SEMUA tier — lebih ketat dari spec (spec hanya Tier ≥1). Tercakup: status `SUCCESS/ERROR/TRUNCATED/BLOCKED_TIER`, `latency_ms`, `artifact_id`. Belum: `session_id` tidak pernah diisi, tidak ada query/export audit. | Tidak untuk inti; endpoint query audit masuk FR-10. |
| **FR-09** | Savings tracker: estimasi token tidak terkirim + biaya, agregasi harian | **Deferred / kandidat drop** | Tidak ada implementasi. Kritik review §7: counterfactual "token yang tidak jadi dikirim" tidak terukur, hanya estimasi — vanity metric. Sprint 0 menunjukkan masalah token sudah diselesaikan native (Hop 2 = 12.8K token). | **Ya — usulan drop** kecuali ada use-case nyata melacak penghematan vs baseline Hermes. |
| **FR-10** | Dashboard admin: kelola server/tool/skill, policy, audit, grafik penghematan | **Deferred** | Tidak ada UI sama sekali. Spec v2.2 Sprint 4 merencanakan UI statis Vite yang disajikan Fastify di :8640 — terbatas pada review skema pending & status proses, BUKAN dashboard penuh ala PRD. | Ya — scope dashboard perlu dipangkas ke "review pending approval" saja, atau drop sampai GO. |
| **FR-11** | SDK TypeScript + panduan integrasi | **Deferred** | Tidak ada `packages/sdk`, tidak ada panduan integrasi. Codebase adalah single package tanpa monorepo (bukan struktur `apps/`+`packages/` ala PRD §7). | Ya — SDK hanya masuk akal jika ada konsumen kedua; untuk self-host single-user bisa di-drop. |
| **FR-12** | Ekspor audit CSV/JSON | **Deferred / kandidat drop** | Tidak ada ekspor sama apa pun; audit hanya bisa dibaca langsung dari SQLite. Prioritas P2 di PRD. | Ya — murahan untuk diimplementasikan nanti (query SQL → CSV), tapi tidak mendesak; drop jika scope dipangkas. |

## Ringkasan Eksekutif Disposisi

- **Implemented:** FR-08 (audit log, parsial).
- **Partial:** FR-01 (facade MCP stdio, transport & upstream belum), FR-03 (registry+lexical index, belum semantik/otomatis).
- **Deferred menunggu keputusan GO/NO-GO:** FR-02, FR-04, FR-06, FR-07, FR-10, FR-11, FR-12.
- **Usulan dropped (perlu konfirmasi manusia):** FR-05 (Mode B LLM router — sudah non-goal v2.2), FR-09 (savings tracker — counterfactual tak terukur + masalah sudah terpecahkan native).
- **Keputusan kunci untuk manusia:** (1) Finalisasi vonis NO-GO OmniGate dari Sprint 0 — jika final, FR-02..FR-07, FR-10..FR-12 gugur bersama gateway; (2) jika ada pengecualian (mis. klien non-Hermes), prioritas rebuild adalah FR-02 (konektor upstream nyata) + perbaikan bug tier gate; (3) formalkan drop FR-05 & FR-09 di PRD v1.1.

---

## Addendum Wave-1 (update pasca-audit — tanpa mengubah vonis Sprint 0)

Tabel di atas adalah snapshot audit 2026-11-15. Wave-1 mengubah beberapa sel
tanpa menyentuh keputusan GO/NO-GO:

- **Schema v8:** migrasi baru menambah `pending_approvals` + `client_grants`
  (`SCHEMA_VERSION = 8`), fondasi Tier-2 human approval flow dan client grants.
- **P2-1 Tier-2 human approval:** `invoke_destructive` kini punya jalur
  approval manusia (persist `pending_approvals` + endpoint HTTP terkait).
  Ini menggeser FR-07 dari "deferred — tidak ada padanan" menjadi **partial**:
  approval per-insiden ada, RBAC per-agent-per-tool tetap belum.
- **P2-2 Client grants:** grant/scope per-klien (tabel `client_grants` +
  endpoint HTTP) — juga memperkuat sisi FR-07 menjadi partial.
- **P1-3 secrets.env loader:** `~/.omnigate/secrets.env` (chmod 600) kini
  loader resmi untuk rahasia — FR-06 naik dari "deferred — tidak ada yang
  diimplementasikan" menjadi **partial** (loader env-file ada; rotasi + alarm
  kedaluwarsa masih belum).
- **P1-2 CI/CD:** `.github/workflows/ci.yml` — job `verify` (typecheck, test,
  gitleaks, `npm audit --omit=dev`, build) + job `deploy` self-hosted
  `[biezz-4]` terbatas push ke `main`/`master`.
- **P1-4 Observability & backup:** `scripts/backup-db.sh` (sqlite3 `.backup` +
  `integrity_check` + retensi 14 hari) dan `scripts/deploy.sh` (build →
  `pm2 restart` → smoke test `/health`,`/mcp`,`/register`,Host-guard →
  rollback `dist/` otomatis bila gagal).
- **P0-2 Wave-1:** hardening P0-2 (DCR off, consent gate, PKCE S256,
  fail-closed server-ops, rate limiter) tetap berlaku; tidak ada pelonggaran.

Status FR-01..FR-12 di tabel utama tetap mengacu audit 2026-11-15; baris di
atas adalah delta Wave-1, bukan re-audit penuh.
