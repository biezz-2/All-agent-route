# A6 — Ablation Flag `consistent_stemming` vs `camel_split` (dev-only)

**Scope:** `benchmarks/sprint0/eval_dev_clean_100.json` (91 items, 47 sessions). `eval_test_clean_50.json` untouched; `~/.hermes` read-only. Raw metrics: `benchmarks/sprint0/raw/ablation_flags_report.json`.

## 1. The confound (documented)

"Mechanism 4(c)" was implemented as **two always-on index-time pieces** plus **one gated query-time piece**:

| Piece | Location | Gate before this change |
|---|---|---|
| camelCase boundary splitting in `_tokenize` (`_CAMEL_RE.sub`) | `hermes_search_fix/tools/tool_search_catalog.py:54-62` | **none — always on** |
| `_propagate_server_domain_tokens` in `build_catalog` | `tool_search_catalog.py` (~line 184) | **none — always on** |
| gate-bearing fallback pass (admit docs carrying `gate` + ≥2 answerable tokens when `required_terms > 2`) | `search_catalog`, ~line 417-424 | `consistent_stemming` |

Consequence: the Day-6 staged ablation (`benchmarks/sprint0/day6_step456_eval_listing_turn1.py`, stages 3→4) toggled only the third piece. Stages 0–3 labelled `consistent_stemming=False` still ran the camelCase split and server-domain propagation, so **stage 3 vs stage 4 never measured mechanism 4(c) as a whole** — only its small fallback pass. Verified: this run's `stage3_measured_confounded` reproduces day6 stage 3 exactly (same_turn R@5 = 0.6154, MRR = 0.4143) and `stage4_measured_confounded` reproduces stage 4 (0.6044 / 0.4112).

## 2. What was changed (dev-only gate)

- `tool_search_catalog.py`: `_tokenize(text, split_camel=True)`; `CatalogEntry._server_tokens` precomputed field; `build_catalog(tool_defs, camel_split=True)` gates both camelCase splitting **and** `_propagate_server_domain_tokens`; `search_catalog(..., camel_split=True)` applies the same flag to query tokenization and `_is_exact_name_match` action-token comparison. Default `True` = byte-identical current behaviour.
- `tool_search.py`: new `ToolSearchConfig.camel_split` (config key `tools.tool_search.camel_split`, default `True`), wired into `build_catalog` and `search_catalog`. `consistent_stemming` now documented as the query-time fallback pass only.
- `scripts/ablation_flags.py`: rebuilds the 534-tool catalog twice (`camel_split` on/off) and crosses it with `consistent_stemming`/`empty_fallback` at stages 3/4/5.

## 3. Results — `same_turn` label mode (primary metric), n=91

| Variant | catalog | consistent_stemming | empty_fallback | R@5 | MRR | ΔR@5 vs prev |
|---|---|---|---|---|---|---|
| stage3 measured (confounded) | split ON | off | off | 0.6154 | 0.4143 | — |
| **stage3 true baseline** | **split OFF** | off | off | **0.6374** | **0.4463** | **+0.0220** |
| stage4 measured (confounded) | split ON | on | off | 0.6044 | 0.4112 | −0.0110 |
| stage4 fallback only (no 4c index) | split OFF | on | off | 0.6264 | 0.4427 | −0.0110 |
| stage5 full, camel ON | split ON | on | on | 0.6264 | 0.4332 | — |
| stage5 full, camel OFF | split OFF | on | on | 0.6484 | 0.4647 | +0.0220 |

Full per-label metrics (`primary_strict`, `same_turn`, `secondary_session`) for all six variants are in the JSON report.

## 4. Findings

1. **The confound is real and material.** Isolating the index-time half shows `camel_split` **hurts** on this dev set: stage-3 R@5 drops 0.6374 → 0.6154 (−0.022) and MRR 0.4463 → 0.4143 (−0.032) when it is enabled. The direction is consistent across all three label modes.
2. **`consistent_stemming` (the gated fallback pass) is also slightly negative**: −0.011 R@5 / −0.003 MRR at stage 4 under both tokenizations.
3. **Full mechanism 4(c) (both halves) nets −0.033 R@5 / −0.035 MRR** vs the true pre-4(c) baseline at stage 4 — i.e. on `eval_dev_clean_100.json`, mechanism 4(c) as a whole is a small regression, and the day6 report's stage-3→4 delta (−0.011) understated it because the baseline already contained half the mechanism.
4. The empty-fallback pass (4d) partially compensates (+0.022 R@5 when enabled under split-OFF), but stage5 split-OFF (0.6484) still only matches stage3 split-OFF minus the 4(c) cost.

## 5. Caveats

- `camel_split=False` also disables `_propagate_server_domain_tokens` (they ship as one mechanism); the two sub-pieces are not further separated here.
- Dev set is small (91 items) and noisy-labelled (the day6 report's `is_unrelated_post_empty_noise` diagnostic applies); deltas of ~0.01–0.03 R@5 are within noise. Direction, however, is consistent across label modes.
- `search_catalog`'s `camel_split` must match the catalog's build flag; `tool_search.py` wires both from the same config key.
