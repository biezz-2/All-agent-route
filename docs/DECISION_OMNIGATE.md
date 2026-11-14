# DECISION MEMO — OmniGate Raison d'être untuk Klien NON-Hermes

**Status variabel: `KEPUTUSAN_OMNIGATE = BELUM_DIPUTUSKAN`**

Memo ini menyajikan evidence, model biaya, dan opsi keputusan. **Tidak ada vonis di dokumen ini.**

Tanggal: 2026-11-13 (selaras dengan checkpoint Hari 6 Sprint 0).
Sumber utama: `benchmarks/sprint0/SPRINT0_STATE.md`, `benchmarks/sprint0/raw/day5_stepAB_report.json`, `docs/TECH_STACK_FINAL.md` §6.6, `docs/Kritisi-oleh-claude.md` §1.3 & §2.1.

---

## 1. Kasus Hermes: NO-GO — FINAL

Keputusan NO-GO untuk klien Hermes sudah final dan pre-registered, bukan hasil retrospektif:

- **Aturan pre-registered** (`SPRINT0_STATE.md` §1): `Hop 2 <= 25K token` DAN `Recall@5 < 0.85` → "NO-GO OmniGate gateway". Kondisi ini **TERPENUHI**.
- **Hop 2 terukur**: `12.817 token cl100k` pada wire dump nyata (`request_dump_local-e8bded31...json`, 13 Nov 2026), `9.921 token` pada capture tanpa MCP — jauh di bawah ambang 25K (`day5_stepAB_report.json`, field `runtime_hop2_tokens_cl100k`).
- **Skema deferred yang tidak dikirim**: ~**120.607 token** untuk 313 deferred tools (6 built-in + 307 MCP lintas 14 server); sampai **~144.017 token** saat `waha` aktif (`day5_stepAB_report.json`, `agent_log_activation_frequencies`).
- **Recall**: Patch Hari 6 mencapai Primary `R@5 = 59,3%` / Session `R@5 = 64,8%` pada dev-91 — di bawah ambang 0.85, sehingga jalur "NO-GO gateway, alihkan ke perbaikan search Hermes" yang berlaku. Perbaikan search (`hermes_search_fix/`) adalah hasil proyek, bukan OmniGate.
- Commit `c1a67d8` yang melanggar NO-GO sudah di-revert (`fd12ee6`) — lihat `SPRINT0_STATE.md` §3.

**Implikasi**: untuk klien yang punya lazy tool-loading native (Hermes `tool_search` tier-1), gateway facade menambah turn tanpa menambah penghematan yang belum dimiliki klien.

## 2. Kasus tersisa: klien yang mengirim FULL tool schema

### 2.1 Kuantifikasi peluang

| Skenario | Token tool per turn (prefix) |
| :--- | :--- |
| Full schema (~313–463 tools, setup Hermes-like) | **~120K–144K** (`~120.607` untuk 313 deferred; `~144.017` untuk 463) |
| Lazy facade (20 tool aktif) | **~12.8K** (`12.817` cl100k terukur) |
| Potensi penghematan per turn | **~107K–131K token** |

Catatan: angka "~122K" dalam brief selaras dengan rentang deferred ~120,6K–144K token di atas; gunakan angka terukur dari `day5_stepAB_report.json` sebagai canonical.

### 2.2 Prasyarat yang BELUM terbukti — pertanyaan riset

Penghematan di atas **hanya bernilai jika klien target tidak punya mekanisme lazy-loading sendiri**. Reviewer (`Kritisi-oleh-claude.md` §1.3) menandai bahwa ini belum diverifikasi:

- **Claude Code**: diduga me-lazy-load tool MCP otomatis saat definisi tool membengkak. **Belum diverifikasi.**
- **Cursor**: diduga punya mekanisme serupa. **Belum diverifikasi.**
- **Claude API / Anthropic tool search**: diklaim punya tool search dengan `defer_loading`. **Belum diverifikasi.**

**Status: PERTANYAAN RISET TERBUKA.** Tanpa jawaban ini, riset OmniGate untuk klien non-Hermes tidak punya dasar — klien yang sudah lazy tidak butuh gateway.

Evidence tambahan yang dibutuhkan:
- Dump `tools` array aktual dari request Claude Code / Cursor / klien kandidat (mirip `hop2_hermes_to_llm.json`).
- Cek apakah klien mendukung `instructions` MCP / `list_changed` untuk mendiscover meta-tools.

## 3. Model biaya sederhana — breakeven turn

Facade OmniGate mengubah 1 langkah menjadi minimal 3 LLM turn: `search_tools` → `describe_tool` → `call_tool` (PRD Mode A; `Kritisi-oleh-claude.md` §2.1).

**Model breakeven (sederhana):**

```
Net saving/turn ≈ (skema_full − skema_lazy) × cache_factor − (extra_turns × marginal_cost_per_turn)
```

Asumsi:
- `skema_full ≈ 122K`, `skema_lazy ≈ 13K` → gross saving ≈ **109K token/turn**.
- Dengan prompt caching, prefix tool yang sama di-cache → saving aktual lebih kecil pada turn berikutnya tapi tetap besar (cache read biasanya didiskon, tapi write pertama mahal).
- Setiap extra turn menambah: output token (~500–2K) + re-send konteks (mayoritas cache-read) + latensi beberapa detik.
- `TECH_STACK_FINAL.md` §6.6 butir 3 menetapkan kill criterion: jika konsumsi turn tambahan melebihi penghematan skema pada sesi 15–30 turns → GAGAL.

**Skenario:**

| Pola pemakaian | Extra turn per tool-call | Estimasi net |
| :--- | :--- | :--- |
| Klien full-schema, tool dipakai jarang (1–2 call/sesi) | +2 turn per call | Hemat ~109K×turns vs +4–6 turn overhead → **kemungkinan NET POSITIF besar** |
| Klien full-schema, tool dipakai tiap turn (15–30 turns) | +2 turn per call | Overhead turn berlipat; marginal context per turn tetap membawa 13K lazy + riwayat — **breakeven tipis, tergantung cache & harga output** |
| Klien sudah punya lazy-loading | +2 turn per call, saving ≈ 0 | **NET NEGATIF murni** |

**Kesimpulan model**: breakeven bergantung pada (a) apakah klien sudah lazy, dan (b) rasio call-tool per turn. Jika gateway menambah >1 LLM turn per call DAN klien sudah lazy, overhead menghapus seluruh hemat token. Angka presisi butuh benchmark 3-lengan (`TECH_STACK_FINAL.md` §6.5: baseline penuh vs static profiling vs gateway, 180 run).

## 4. Opsi keputusan

| Opsi | Deskripsi | Pro | Kontra / evidence yang dibutuhkan |
| :--- | :--- | :--- | :--- |
| **A. Tutup total** | Bekukan OmniGate; arsipkan PRD/stack; pertahankan hanya perbaikan `hermes_search_fix` | Hemat maintenance; NO-GO Hermes sudah final; risiko klien non-Hermes belum terbukti | Kehilangan opsi jika ternyata ada klien full-schema tanpa lazy-loading |
| **B. Pivot "thin gateway untuk klien full-schema"** | Gateway minimalis (bukan 9-service stack): proxy MCP yang expose `search/describe/call` untuk klien tanpa lazy-loading | Menjawab kasus riil (full schema ~122K); scope kecil sesuai kritik `Kritisi-oleh-claude.md` §3 (satu proses, satu storage) | Wajib bukti dulu: dump tools array klien kandidat + verifikasi ketiadaan lazy-loading (§2.2) + benchmark 3-lengan (§3) |
| **C. Bekukan (freeze)** | Pertahankan kode/docs apa adanya, tandai `BELUM_DIPUTUSKAN`, revisit jika ada klien baru | Nol biaya; keputusan reversible | Risiko scope creep berulang (preseden commit `c1a67d8` pasca-NO-GO) |

## 5. Evidence yang dibutuhkan sebelum memutuskan

1. **Verifikasi lazy-loading klien** (blocker utama): dump `tools` payload dari Claude Code, Cursor, dan minimal 1 klien full-schema lain; cek docs resmi masing-masing. *Tanpa ini, opsi B tidak punya use case.*
2. **Baseline biaya klien**: berapa token tool-schema aktual per turn di klien target (bukan asumsi 122K — itu angka setup Hermes).
3. **Benchmark 3-lengan** (`TECH_STACK_FINAL.md` §6.5): task success, jumlah turn, total token dengan/tanpa gateway pada klien target.
4. **Cost model**: harga input/output model klien target + diskon prompt caching → hitung breakeven turn secara empiris, bukan skenario di §3.
5. **Keputusan produk**: OmniGate untuk siapa? `Kritisi-oleh-claude.md` §9 pertanyaan 1–3 (jumlah tool, pengguna, scope routing model) masih belum terjawab.

---

*Memo disusun oleh subagent E4. Tidak ada file lain yang diubah. `eval_test_clean_50.json` tidak disentuh.*
