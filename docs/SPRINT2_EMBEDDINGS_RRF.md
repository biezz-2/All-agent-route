# Sprint 2 — Plan: Semantic Embeddings + Reciprocal Rank Fusion (RRF)

> Status: **Rencana** (belum ada implementasi model). Ditulis untuk track F3, branch `agent/F3`.
> Sumber spec: `docs/TECH_STACK_FINAL.md` §2.6, §2.7, §6.3–6.6, Sprint 2 (§7).

## 1. Tujuan & Scope Sprint 2

Integrasikan semantic retrieval arm ke `HybridRetrievalEngine` (`src/retrieval/engine.ts`) yang saat ini hanya BM25 via MiniSearch:

- **Arm lexical (sudah ada):** MiniSearch BM25, target < 5–20 ms.
- **Arm semantic (baru):** embedder ONNX in-process via `@huggingface/transformers`, embedding disimpan di kolom `tools.embedding BLOB` yang sudah ada di skema SQLite v2.1 (`src/db/schema.ts:80`).
- **Fusion:** Reciprocal Rank Fusion (RRF) atas ranking kedua arm — model-agnostik terhadap skala skor (BM25 skor vs cosine similarity tidak kompatibel langsung).

Output akhir Sprint 2 tetap meta-tools facade (`search_tools` dsb.); dokumen ini hanya mencakup retrieval.

## 2. Kandidat Embedder (diputuskan empiris, bukan tebakan)

| Kriteria | `Xenova/paraphrase-multilingual-MiniLM-L12-v2` | `intfloat/multilingual-e5-small` |
|---|---|---|
| Dimensi output | 384 | 384 |
| Parameter | ~117M | ~118M |
| Kelas model | Sentence-transformers (paraphrase) | E5 family — **wajib** prefiks `query: ` / `passage: ` |
| Multibahasa | 50+ bahasa, kuat ID↔EN | 100 bahasa, dirancang untuk retrieval-asymmetric |
| Distribusi ONNX | Sudah tersedia (Xenova ONNX port) | Perlu konversi ONNX quant INT8 |
| Risiko utama | Kualitas ID vs EN belum diukur di dataset kita | Wajib benar prefiks; salah prefiks = skor anjlok diam-diam |

**Keputusan:** dua-duanya diuji pada ground truth Sprint 0 (150 query berlabel: 50 ID, 70 EN, 30 ambigu) sesuai §6.4. Pemenang = Recall@5 tertinggi dengan latensi p95 ≤ 40 ms; jika selisih Recall@5 < 2 poin, pilih yang lebih cepat/lebih kecil footprint.

Runtime: `@huggingface/transformers` (transformers.js v3) memakai ONNX Runtime Node — **belum terpasang di `package.json`**; instalasi adalah langkah pertama Sprint 2. Quantization: **INT8** untuk memenuhi budget latensi & RAM.

## 3. Batas Input & Representasi Teks

- Batas keras model: **512 input tokens** (§2.6). Representasi indeks = `` `${tool.name}: ${tool.description_compact}` `` — `description_compact` sudah deterministik ≤180 chars (§2.6).
- Skeleton `src/retrieval/semantic.ts` mengekspos `MAX_EMBEDDING_TOKENS = 512` dan `EMBEDDING_DIM = 384`. Truncasi dilakukan pada level subword token via tokenizer model (bukan karakter); fallback karakter hanya untuk estimator kasar.
- Prefiks per model: E5 wajib `query: ` saat embed query dan `passage: ` saat embed dokumen; MiniLM tanpa prefiks. Skeleton menyediakan `buildQueryText()` / `buildDocumentText()` yang menerapkan ini via `EmbedderCandidate` config — salah satu bug paling mudah terjadi, jadi wajib terpusat di satu tempat.

## 4. Penyimpanan Embedding

- Kolom `tools.embedding BLOB` dan `skills.embedding BLOB` **sudah ada** di skema — tidak perlu migrasi DDL untuk kolom itu sendiri.
- Format: **Float32 little-endian** (`Float32Array` → `Buffer`), 384 dimensi = 1536 byte/tool. Untuk 333 tools ≈ **~511 KB** total — dapat dimuat penuh ke RAM in-memory index tanpa paging.
- **Catatan spec-gap:** tidak ada kolom `embedding_model`/versi di tabel `tools`. Mengganti model embedder berarti re-embed seluruh corpus dan hash BLOB lama jadi tidak kompatibel. Rekomendasi (di luar scope F3, flag untuk integrator): simpan identitas model di tabel meta/kunci config, atau encode versi di byte header BLOB. Sampai diputuskan, skeleton menolak decode blob yang panjangnya bukan kelipatan 4 atau dimensi ≠ 384.
- Vektor disimpan mentah (bukan index ANN): brute-force cosine atas ~300–500 vektor 384-dim hanya ~150–200k FLOPs/query — jauh di bawah budget 40 ms; HNSW/pgvector tidak diperlukan pada skala ini.

## 5. Reciprocal Rank Fusion (RRF)

Formula standar Cormack et al. 2009:

```
score(d) = Σ_lists  weight_list / ( k + rank_list(d) )
```

- `rank` = posisi 1-based dalam list arm tersebut; dokumen yang tidak muncul di suatu list menyumbang 0 dari list itu.
- **Pilihan `k = 60`:** nilai canonical dari paper RRF; spec (§6/TECH_STACK_FINAL) menyebut RRF tanpa menentukan k. Alternatif umum k∈{20,30,60,100}; k=60 dipilih sebagai default konservatif yang tidak terlalu menghukum peringkat rendah di list panjang. Nilai ini diekspos sebagai parameter `RRF_K` agar bisa di-tune pada eval tanpa ubah kode.
- Bobot list: default 1.0/1.0 (BM25 & semantic setara). Jika eval menunjukkan BM25 jauh lebih akurat untuk exact-name match, weight bisa dinaikkan — keputusan pasca-eval, bukan asumsi.
- Kandidat fusion = union top-N dari tiap arm (misal top-20 per arm) untuk membatasi komputasi.
- Implementasi murni ada di `src/retrieval/semantic.ts` → `reciprocalRankFusion()` — **tidak butuh model**, bisa ditest langsung (lihat `tests/semantic.test.ts`).

## 6. Kriteria Bukti — Kapan Semantic Arm "Menang" vs BM25-only

NO-GO saat ini (Sprint 0 §6.6 butir 4): proyek batal ke Static Profiling jika **Recall@5 < 0.85 atau MRR < 0.70** pada ground truth. Untuk membalik NO-GO / GO-kan semantic arm, hybrid (BM25+semantic+RRF) harus memenuhi **semua**:

| Metrik | Ambang | Cara ukur |
|---|---|---|
| Recall@5 (hybrid) | ≥ 0.85 pada 150-query ground truth | eval harness Sprint 0, dataset sama, tanpa sentuh `eval_test_clean_50.json` |
| Recall@5 delta vs BM25-only | ≥ +0 | Hybrid tidak boleh lebih buruk dari BM25-only; target ideal ≥ +3 poin pada subset query bahasa Indonesia/ambigu |
| MRR | ≥ 0.70 | sama, ground truth yang sama |
| Latensi embedding query p95 | ≤ 40 ms (CPU, INT8) | benchmark `benchmarks/` terpisah, ≥200 iterasi warm-up + measured |
| Latensi routing total p95 | < 20 ms target (§1) / tidak boleh > +35% vs baseline (§6.6 butir 2) | ukur end-to-end `search_tools` |
| RAM proses gateway | < 180 MB total (§1 target terukur) | RSS proses Node setelah model loaded + index resident |
| Determinisme | embedding sama untuk input sama (tolerance float) | hash/array compare pada fixture |

**Aturan kill:** jika setelah tuning k/weight dan pilihan embedder, Recall@5 hybrid tetap < 0.85 atau p95 embedding > 40 ms pada CPU target → NO-GO dipertahankan, fallback BM25-only (Lengan B-ish retrieval) dan semantic arm tidak di-ship.

## 7. Skeleton & Test

- `src/retrieval/semantic.ts`:
  - Konstanta & tipe (`EmbedderCandidate`, `EMBEDDING_DIM`, `MAX_EMBEDDING_TOKENS`).
  - Fungsi murni: `reciprocalRankFusion`, `cosineSimilarity`, `encodeEmbedding`/`decodeEmbedding` (BLOB), `buildQueryText`/`buildDocumentText`, `truncateToTokenBudget` (estimasi).
  - `OnnxEmbedder` + `SemanticIndex`: **stub** — `load()` melempar `E_SEMANTIC_NOT_IMPLEMENTED`; dependensi `@huggingface/transformers` di-load lazy via dynamic import agar `tsc`/test tetap jalan tanpa paket itu.
- `tests/semantic.test.ts`: test murni untuk RRF (urutan, k effect, tie-break, list kosong, weights), encode/decode BLOB round-trip, dan guard dimensi/token — semuanya hijau tanpa model; test integrasi model ditandai skip sampai embedder terpilih.
