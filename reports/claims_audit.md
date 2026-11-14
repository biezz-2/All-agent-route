# Audit Klaim Dokumen — E6

Tanggal audit: run paralel E6. Cakupan: `README.md`, `STATUS.md`, `docs/*.md`.
Referensi angka defensible: R@5 **59,3% / 64,8%**, MRR **0,419**, Hop2 **12.817 / 9.921 token**, empty **31,11% historis** (56 sub-query kosong dari 180; `benchmarks/sprint0/raw/day5_stepAB_report.json` & `SPRINT0_STATE.md`).
Aturan label wajib: `0,56%` empty = **by-construction**; `85,3%` = **post-hoc n=68**; `86,36%` = **dev-44 lama**; `"<5ms"` = **sudah diretract**; `"diverifikasi spesifikasi v2.1"` = **klaim, bukan status terverifikasi**.

Catatan cakupan: angka defensible di atas **tidak muncul di README/STATUS/docs** — mereka hidup di `benchmarks/sprint0/`. Temuan utama audit justru klaim yang **sudah basi** terhadap hasil Sprint 0 (verdict NO-GO OmniGate).

## Tabel audit

| File:Line | Klaim | Status | Usulan perbaikan teks |
|---|---|---|---|
| README.md:3 | "KODE ... SCAFFOLDING ... BELUM DIVALIDASI ... JANGAN PRODUKSI" | OK | Pertahankan. |
| README.md:5 | Repo dibekukan pada tag `scaffold-pre-sprint0` | OK | Tambahkan rujukan: verdict Sprint 0 = NO-GO (lihat `benchmarks/sprint0/SPRINT0_STATE.md`). |
| README.md:8 | "perincian status komponen spesifikasi v2.1" | OK | Frasa "spesifikasi v2.1" di sini rujukan dokumen, bukan klaim "diverifikasi" — aman. |
| README.md:9 | Rujukan `benchmarks/sprint0/day1_report.md` | OK | File ada. Disarankan tambah rujukan `SPRINT0_STATE.md` (single source of truth). |
| STATUS.md:11 | MiniSearch "belum pernah dievaluasi pada dataset query nyata (Recall/MRR belum diketahui)" | **BASI** | Eval sudah ada: `eval_test_clean_50.json` dkk → R@5 59,3%/64,8%, MRR 0,419. Usul: "Sudah dievaluasi Sprint 0: R@5 59,3%/64,8% (dua split), MRR 0,419 — di bawah ambang pre-registered (R@5 ≥0,85, MRR ≥0,70)." |
| STATUS.md:21 | "Dashboard, Eval Harness & Automated Benchmarks — Belum Ada, Menunggu Sprint 0" | **BASI** | Eval harness + skrip benchmark + laporan sudah ada di `benchmarks/sprint0/` (day1–day6, `eval_dev_clean_*.json`, `eval_test_clean_50.json`). Usul: "Eval harness & benchmark Sprint 0 sudah ada; dashboard admin belum." |
| STATUS.md:23 | Retraksi "<5 ms", "<15-20 ms routing", "diverifikasi spesifikasi v2.1" | OK | Retraksi valid & wajib dipertahankan. Tambahkan catatan bahwa benchmark kini ada tetapi hasilnya di bawah ambang → label "<5ms" tetap SALAH jika muncul lagi. |
| STATUS.md:1-22 (umum) | Tabel status komponen vs spec v2.1 | **PERLU LABEL** | Tidak ada penyebutan verdict NO-GO Sprint 0; arsitektur v2.1 (gateway OmniGate) dinyatakan NO-GO final oleh `SPRINT0_STATE.md` (Hop2 12.817/9.921 token ≤25K, Recall <0,85). Usul: tambah banner "Verdict Sprint 0: NO-GO untuk gateway; pivot ke perbaikan search Hermes". |
| docs/TECH_STACK_FINAL.md:5 | "333 active tools: 314 MCP tools pada 15 server aktif + 19 native tools" | **BASI** | Snapshot Hari 1. Koreksi di `SPRINT0_STATE.md`: runtime dump 313 deferred (6 core + 307 MCP, 14 server); dengan `waha` aktif 462/463; cache 20 server = 551 entri (521 tools + 30 utility). Usul: beri label "snapshot Hari 1" atau perbarui ke angka terkini. |
| docs/TECH_STACK_FINAL.md:12 | "Terindeks 515 tools lintas 20 MCP server pada cache" | **BASI** | `SPRINT0_STATE.md` mengoreksi: 515 adalah snapshot Hari 1; cache saat ini 551 entri (521 `tools` + 30 `utility_tools`). Usul: "515 tools (snapshot Hari 1; saat ini 551 entri cache)". |
| docs/TECH_STACK_FINAL.md:15 | "122.310 token tool per turn (118.710 untuk 314 MCP + ~3.600 native, cl100k), ±20%" | OK | Sudah berlabel estimasi ±20%. Catatan: Hop2 wire nyata terukur 12.817/9.921 token — metrik berbeda (skema vs payload turn), jangan dikonflasikan. |
| docs/TECH_STACK_FINAL.md:16 | "154.842 token = serialisasi 515 tools cache" | OK | Konsisten internal dengan baris 12 (keduanya snapshot Hari 1). |
| docs/TECH_STACK_FINAL.md:17 | "~685K = dugaan telemetri kumulatif sesi ... menunggu verifikasi" | OK | Sudah berlabel dugaan. |
| docs/TECH_STACK_FINAL.md:18 | "System prompt Hermes 11.218 + Copilot 20.988; skill aktif 1.735 token (6.904 char)" | **PERLU LABEL** | `SPRINT0_STATE.md` menyebut sub-blok `## Skills` = **2.009 token**; angka 1.735 token perlu dirujuk ke skrip (`audit_step0_2_system.py`) atau dikoreksi. Usul: sitir sumber pengukuran eksplisit. |
| docs/TECH_STACK_FINAL.md:20 | "Pre-Registered Decision Rule: B ≤45K token & success setara → NO-GO" | OK | Aturan, bukan klaim hasil. |
| docs/TECH_STACK_FINAL.md:22 | "sisa RAM 3.35 GB ... 9 container OOM" | OK | Klaim empiris host; sudah menjadi dasar keputusan v2.2. |
| docs/TECH_STACK_FINAL.md:25 | "Target RAM <180 MB, latensi routing <20 ms — TARGET, wajib dibuktikan" | OK | Sudah dilabeli target rekayasa. Ingat: ini BUKAN hasil; jangan pernah dikutip sebagai pencapaian. |
| docs/TECH_STACK_FINAL.md:26 | "Setiap angka benchmark berstatus klaim awal hingga log di-commit" | OK | Kebijakan yang benar; log memang ada di `benchmarks/sprint0/raw/`. |
| docs/TECH_STACK_FINAL.md:117-118 | "MiniLM-L12 & e5-small batas keras 512 input tokens" | OK | Fakta model; label "kandidat" sudah tepat. |
| docs/TECH_STACK_FINAL.md:122-124 | Kandidat embedder + `@huggingface/transformers` | OK | Desain; pemenang ditentukan eval (lihat baris 351-359). |
| docs/TECH_STACK_FINAL.md:143 | "skill aktif 1.735 token (6.904 karakter) dari 11.218" | **PERLU LABEL** | Sama dengan baris 18 — konflik dengan 2.009 token di `SPRINT0_STATE.md`. |
| docs/TECH_STACK_FINAL.md:144 | "offload skill hanya hemat ~1.700 token" | OK | Konsekuensi angka di atas; ikut label yang sama. |
| docs/TECH_STACK_FINAL.md:345, 349-353 | Ground truth 150 query; ambang Recall@5 ≥0,85, MRR ≥0,70, latensi ≤40 ms | OK (tapi lihat baris 374-378) | Ambang pre-registered — sah. Namun hasil aktual (R@5 59,3%/64,8%, MRR 0,419) di bawah ambang; dokumen belum melaporkan hasil → dokumen BASI secara keseluruhan. |
| docs/TECH_STACK_FINAL.md:361-371 | Desain benchmark 3 lengan, 20 tugas × 3 run | OK | Desain eksperimen; lengan mana yang dieksekusi/dibatalkan perlu diperbarui sesuai `SPRINT0_STATE.md`. |
| docs/TECH_STACK_FINAL.md:374-378 | Kill criteria: Recall@5 <0,85 atau MRR <0,70 → GAGAL/NO-GO | **BASI** | Kriteria #4 **terpenuhi secara empiris** (59,3%/64,8% < 0,85; 0,419 < 0,70). `SPRINT0_STATE.md` sudah memvonis NO-GO. Usul: tambahkan hasil eval + vonis di bagian ini, atau pointer ke `SPRINT0_EVAL_REPORT_GO_NOGO.md`. |
| docs/TECH_STACK_FINAL.md:394 | Sprint 2: "7 meta-tools" | OK | Desain; tidak relevan karena NO-GO. |
| docs/TECH_STACK_FINAL.md:420 | Footer "Dokumen ini berstatus DRAFT v2.1" | **SALAH** | Header baris 1-4 menyatakan **v2.2**. Usul: samakan footer menjadi v2.2 (atau hapus footer usang). |
| docs/prd-...-tools.md:3 | "Versi dokumen: 1.0, 7 November 2026" | **PERLU LABEL** | PRD v1.0 sudah digantikan arsitektur oleh TECH_STACK_FINAL v2.2 (Postgres+pgvector+Python+Next.js → single-process TS+SQLite, dan kini NO-GO). Usul: banner "SUPERSEDED oleh TECH_STACK_FINAL v2.2 / verdict NO-GO Sprint 0". |
| docs/prd-...-tools.md:11-12, 22, 368 | Angka 99,6% token / 97,1% hit rate paper arXiv; 140 query/121 tools | OK | Sudah ada disclaimer "benchmark penulis" + catatan konflik. Pertahankan; jangan angkat jadi headline tanpa konteks. |
| docs/prd-...-tools.md:276 | G2 "hit rate >=95% pada K=5" | OK | Target produk, bukan klaim hasil. Bandingkan: hasil aktual jauh di bawah. |
| docs/prd-...-tools.md:313, 324-326 | NFR/KPI: p95 <300 ms, hit rate ≥95%, MRR ≥0,85 | OK | Target; belum pernah diukur → jangan dianggap tercapai. |
| docs/prd-...-tools.md:331 | Fase 0 roadmap (gateway+pgvector+meta-tools) | **BASI** | Roadmap Fase 0 arsitektur lama; v2.2 memangkas stack dan verdict = NO-GO. Ikut label superseded di baris 3. |
| docs/Kritisi-oleh-claude.md:7, 11, 17 | Kritik angka 99,6%, sumber sekunder, strawman baseline | OK | Dokumen review/opini; klaimnya argumen, bukan fakta empiris repo. |
| docs/Kritisi-oleh-claude.md:147-157 | Breakdown "857,7K token" (tool defs 257,7%≈685K, system 48,3%≈128K, dst.) | **PERLU LABEL** | Angka dari screenshot/telemetri UI yang tidak terverifikasi; `TECH_STACK_FINAL.md:17` sendiri menandainya "dugaan ... menunggu verifikasi". Usul: beri catatan "estimasi UI, belum diverifikasi wire". |
| docs/Kritisi-oleh-claude.md:157 | "mungkin memangkas 80%+ dalam sehari" | OK | Spekulasi wajar dari audit 1 jam; tidak ada klaim hasil. |
| docs/Kritisi-oleh-claude.md:89 | "30-50 query → CI ±6-8 poin" | OK | Penalaran statistik benar; justru mendukung kritik ukuran eval. |

## Ringkasan temuan

1. **Tidak ada file audit yang mengklaim R@5 59,3%/64,8%, MRR 0,419, Hop2 12.817/9.921, atau empty 31,11%** — angka defensible hanya ada di `benchmarks/`; docs seharusnya merujuknya, bukan mengarang.
2. **BASI utama:** `STATUS.md:11` & `:21` menyatakan eval/benchmark "belum ada" padahal Sprint 0 sudah menghasilkan eval + verdict NO-GO; `TECH_STACK_FINAL.md` masih snapshot Hari 1 (515/333 tools) dan kill-criteria yang sudah terpenuhi belum dilaporkan.
3. **SALAH:** `TECH_STACK_FINAL.md:420` footer "DRAFT v2.1" vs header v2.2.
4. **PERLU LABEL:** klaim 1.735 token skill (konflik 2.009 di SPRINT0_STATE), PRD v1.0 tanpa banner superseded, breakdown 857,7K di dokumen kritisi.
5. **Label wajib:** `"<5ms"` dan `"diverifikasi spesifikasi v2.1"` sudah diretract dengan benar di `STATUS.md:23`; `0,56%`/`85,3%`/`86,36%`/`31,11%` tidak muncul di file yang diaudit — jika nanti ditulis, wajib pakai label by-construction / post-hoc n=68 / dev-44 lama / historis.
