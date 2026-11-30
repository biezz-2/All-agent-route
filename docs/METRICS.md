# METRICS.md — Kebijakan Angka yang Boleh vs Dilarang Dikutip

Dokumen ini mendefinisikan angka mana yang *defensible* (boleh dikutip apa
adanya) dan angka mana yang **dilarang dikutip tanpa label konteks** karena
mudah menyesatkan / inflasi. Ditegakkan oleh `scripts/claims_lint.py`
yang men-scan `docs/*.md` dan `benchmarks/**/*.md`.

## Angka Defensible (boleh dikutip langsung)

| Metrik | Nilai | Konteks |
|---|---|---|
| Recall@5 (primary evaluation) | **59,3%** | Eval utama, satu-satunya angka headline yang boleh dipakai tanpa label tambahan. |
| Recall@5 (session-level) | **64,8%** | Di atas primary eval; wajib disebut *bersama* R@5 59,3% atau diberi label "session-level". |
| MRR | **0,419** | Mean reciprocal rank pada primary eval. |
| Hop-2 token cost | **12.817 token** | Biaya token untuk hop kedua pada eval. |

## Angka yang DILARANG dikutip tanpa label

Mencetak angka-angka berikut tanpa kata kunci yang disyaratkan akan ditandai
oleh claims linter.

| Angka | Kenapa misleading | Label wajib yang disyaratkan |
|---|---|---|
| **0,56% empty** | Ini adalah empty rate *by-construction*: fallback `empty_fallback` memang dirancang mengembalikan hasil kosong pada kasus tertentu. Bukan bukti kualitas retrieval. | `by-construction`, `empty_fallback`, atau sebutkan "by design". |
| **85,3% subset** | Post-hoc diagnostic pada subset **n=68** saja, bukan angka eval penuh. Sangat mudah dibaca sebagai akurasi utama. | `post-hoc`, `diagnostic`, `subset`, atau `n=68`. |
| **86,36% (dev-44 Day-5)** | Dinilai pada **dev-44 Day-5** dengan **label lama yang noisy** — bukan ground truth bersih. | `dev-44`, `Day-5`, `label noisy`/`noisy label`, atau `historis`. |
| **31,11% empty historis** | Angka empty dari **runtime historis** pada konteks berbeda (state.db lama), bukan eval harness saat ini. | `historis`, `runtime`, atau sebutkan sumbernya (`state.db`). |

## Aturan ringkas

1. Satu-satunya headline tanpa label: **R@5 59,3%**, **MRR 0,419**, **Hop-2
   12.817 token**. R@5 64,8% wajib berlabel "session-level".
2. Semua angka lain di tabel "dilarang" **wajib** membawa minimal satu label
   konteks pada baris yang sama atau baris tetangganya.
3. Saat ragu, kutip angka defensible + bandingkan dengan angka diagnostik
   dalam satu kalimat, jangan pernah memisahkan angka diagnostik sebagai
   klaim standalone.

## Penegakan

```bash
python3 scripts/claims_lint.py            # scan docs/*.md + benchmarks/**/*.md
python3 scripts/claims_lint.py --strict   # exit code 1 jika ada pelanggaran
```
