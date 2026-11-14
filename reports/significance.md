# Significance Tests — Eval Dev (A5)

Dataset: `benchmarks/sprint0/eval_dev_clean_100.json` (91 item, label `primary_strict`). `eval_test_clean_50.json` TIDAK disentuh (SHA256 terverifikasi). Metode: paired sign-flip permutation test (B=20000) + paired bootstrap percentile 95% CI (B=20000), seed=20261113; hit@5 juga diuji McNemar exact. Dengan n=91 dan std fold ~10pp, hanya delta yang cukup besar yang signifikan.

## Ringkasan hit@5 per tahap

| Tahap | hit@1 | hit@5 | MRR |
|---|---|---|---|
| baseline | 0.187 | 0.374 | 0.264 |
| +relaxed_gate | 0.209 | 0.472 | 0.314 |
| +name_weight | 0.264 | 0.527 | 0.377 |
| +server_routing | 0.264 | 0.582 | 0.401 |
| +consistent_stemming | 0.264 | 0.571 | 0.397 |
| +empty_fallback | 0.286 | 0.593 | 0.419 |

## Transisi berurutan (tiap flag baru) — hit5

| Perbandingan | mean_a | mean_b | Δ (pp) | CI95 Δ (pp) | improved | regressed | p (perm) | McNemar p | Kesimpulan |
|---|---|---|---|---|---|---|---|---|---|
| baseline -> +relaxed_gate | 0.374 | 0.472 | +9.89 | [+4.40, +16.48] | 9 | 0 | 0.0045 | 0.003906 | signifikan (positif) |
| +relaxed_gate -> +name_weight | 0.472 | 0.527 | +5.49 | [+0.00, +10.99] | 6 | 1 | 0.1295 | 0.125 | noise (tidak signifikan) |
| +name_weight -> +server_routing | 0.527 | 0.582 | +5.49 | [+1.10, +10.99] | 5 | 0 | 0.0641 | 0.0625 | noise (tidak signifikan) |
| +server_routing -> +consistent_stemming | 0.582 | 0.571 | -1.10 | [-3.30, +0.00] | 0 | 1 | 1.0000 | 1 | noise (tidak signifikan) |
| +consistent_stemming -> +empty_fallback | 0.571 | 0.593 | +2.20 | [+0.00, +5.49] | 2 | 0 | 0.4943 | 0.5 | noise (tidak signifikan) |

## Transisi berurutan (tiap flag baru) — mrr

| Perbandingan | mean_a | mean_b | Δ (pp) | CI95 Δ (pp) | improved | regressed | p (perm) | McNemar p | Kesimpulan |
|---|---|---|---|---|---|---|---|---|---|
| baseline -> +relaxed_gate | 0.264 | 0.314 | +4.98 | [+1.87, +9.01] | 9 | 0 | 0.0039 | — | signifikan (positif) |
| +relaxed_gate -> +name_weight | 0.314 | 0.377 | +6.34 | [+1.89, +11.48] | 12 | 4 | 0.0089 | — | signifikan (positif) |
| +name_weight -> +server_routing | 0.377 | 0.401 | +2.34 | [+0.73, +4.32] | 7 | 0 | 0.0151 | — | signifikan (positif) |
| +server_routing -> +consistent_stemming | 0.401 | 0.397 | -0.31 | [-0.84, +0.00] | 0 | 2 | 0.4979 | — | noise (tidak signifikan) |
| +consistent_stemming -> +empty_fallback | 0.397 | 0.419 | +2.20 | [+0.00, +5.49] | 2 | 0 | 0.4956 | 0.5 | noise (tidak signifikan) |

## Setiap tahap vs baseline — hit5

| Perbandingan | mean_a | mean_b | Δ (pp) | CI95 Δ (pp) | improved | regressed | p (perm) | McNemar p | Kesimpulan |
|---|---|---|---|---|---|---|---|---|---|
| +relaxed_gate | 0.374 | 0.472 | +9.89 | [+4.40, +16.48] | 9 | 0 | 0.0030 | 0.003906 | signifikan (positif) |
| +name_weight | 0.374 | 0.527 | +15.38 | [+7.69, +23.08] | 15 | 1 | 0.0003 | 0.0005188 | signifikan (positif) |
| +server_routing | 0.374 | 0.582 | +20.88 | [+12.09, +29.67] | 20 | 1 | 0.0001 | 2.098e-05 | signifikan (positif) |
| +consistent_stemming | 0.374 | 0.571 | +19.78 | [+10.99, +28.57] | 19 | 1 | 0.0001 | 4.005e-05 | signifikan (positif) |
| +empty_fallback | 0.374 | 0.593 | +21.98 | [+13.19, +30.77] | 21 | 1 | 0.0001 | 1.097e-05 | signifikan (positif) |

## Kesimpulan

Flag/transisi yang **signifikan positif** (hit@5 naik, p<0.05):
- `baseline -> +relaxed_gate`: Δ=+9.89pp, p=0.0045

Catatan: dengan n=91 dan std fold ~10pp, delta hit@5 di bawah ~±7–10pp umumnya tidak signifikan; CI bootstrap yang memuat 0 mengonfirmasi noise. Interpretasi '5-fold CV' pada laporan sebelumnya tidak didukung uji hipotesis apa pun.
