# A4 — Dev-only tool-search metrics (cluster bootstrap CI)

- Catalog entries: **534** (built like `day6_step3_shadow_replay.build_full_catalog`: `raw_request_payload.json` + `~/.hermes/cache/mcp_schema_cache.json` + 7 core tools)
- Bootstrap: **1000** resamples clustered by `session_id`, seed=42, percentile 95% CI
- Flags — baseline: all False; full Day-6 patch: relaxed_gate+name_weight+server_routing+consistent_stemming+empty_fallback=True
- `eval_test_clean_50.json` was NOT read.
- `data/eval_dev_dedup.json` (A3) was not present at run time; used `eval_dev_clean_100.json` (91 items / 47 sessions) and `eval_dev_clean_44.json` (44 items / 28 sessions, disjoint ids).
- Schema note: `eval_dev_clean_44.json` has only `target_tools`/`session_after_tools` (no `primary_target`/`same_turn_tools`); there `same_turn` maps to `target_tools` and `primary_strict` approximates the primary target as `target_tools[0]` — treat its primary_strict row as indicative only.

Cell format: point estimate (95% CI). R@k = Recall@k, MRR = mean reciprocal rank.

## eval_dev_clean_100 — 91 items / 47 sessions

| stage | label | R@1 | R@3 | R@5 | MRR |
|---|---|---|---|---|---|
| baseline | same_turn | 0.220 ([0.133, 0.304]) | 0.396 ([0.284, 0.506]) | 0.407 ([0.293, 0.517]) | 0.303 ([0.216, 0.386]) |
| baseline | primary_strict | 0.187 ([0.107, 0.276]) | 0.330 ([0.221, 0.436]) | 0.374 ([0.258, 0.489]) | 0.264 ([0.174, 0.355]) |
| full_day6_patch | same_turn | 0.286 ([0.182, 0.393]) | 0.571 ([0.451, 0.690]) | 0.626 ([0.494, 0.750]) | 0.433 ([0.328, 0.530]) |
| full_day6_patch | primary_strict | 0.286 ([0.182, 0.393]) | 0.549 ([0.423, 0.678]) | 0.593 ([0.455, 0.723]) | 0.419 ([0.314, 0.515]) |

## eval_dev_clean_44 — 44 items / 28 sessions

| stage | label | R@1 | R@3 | R@5 | MRR |
|---|---|---|---|---|---|
| baseline | same_turn | 0.409 ([0.262, 0.578]) | 0.636 ([0.472, 0.821]) | 0.636 ([0.472, 0.821]) | 0.519 ([0.377, 0.671]) |
| baseline | primary_strict | 0.023 ([0.000, 0.075]) | 0.204 ([0.075, 0.378]) | 0.204 ([0.075, 0.378]) | 0.110 ([0.040, 0.204]) |
| full_day6_patch | same_turn | 0.545 ([0.359, 0.707]) | 0.818 ([0.649, 0.949]) | 0.841 ([0.684, 0.963]) | 0.676 ([0.519, 0.814]) |
| full_day6_patch | primary_strict | 0.091 ([0.023, 0.175]) | 0.318 ([0.130, 0.523]) | 0.386 ([0.217, 0.568]) | 0.202 ([0.096, 0.319]) |

## dev_combined — 135 items / 56 sessions

| stage | label | R@1 | R@3 | R@5 | MRR |
|---|---|---|---|---|---|
| baseline | same_turn | 0.281 ([0.185, 0.376]) | 0.474 ([0.360, 0.581]) | 0.481 ([0.366, 0.586]) | 0.373 ([0.284, 0.459]) |
| baseline | primary_strict | 0.133 ([0.075, 0.196]) | 0.289 ([0.190, 0.388]) | 0.319 ([0.215, 0.424]) | 0.214 ([0.138, 0.287]) |
| full_day6_patch | same_turn | 0.370 ([0.260, 0.481]) | 0.652 ([0.531, 0.753]) | 0.696 ([0.572, 0.803]) | 0.512 ([0.409, 0.608]) |
| full_day6_patch | primary_strict | 0.222 ([0.145, 0.308]) | 0.474 ([0.352, 0.591]) | 0.526 ([0.404, 0.647]) | 0.348 ([0.256, 0.435]) |
