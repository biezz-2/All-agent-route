# B4 — Honest tool-search metrics (empty_fallback tagged as by-construction)

## What is being corrected

`search_catalog(..., empty_fallback=True)` — the production default (`ToolSearchConfig.empty_fallback`, Mechanism 4d) — returns meta-discovery stubs (`composio_search_tools`, `composio_get_tool_schemas`, `composio_multi_execute_tool`, `composio_manage_connections`, `search_tools`, `list_tools`) whenever lexical retrieval admits **zero** documents and the query contains an out-of-vocabulary term (`hermes_search_fix/tools/tool_search_catalog.py:444-447`, stubs built by `_empty_fallback_entries` at `:311-332`). Because the fallback fires only on an empty result set, every hit it produces is **by construction**: it does not measure retrieval quality and it hides the true empty rate.

Method: every dev query is run twice — once with the stage flags as-is (as measured) and once with `empty_fallback=False` (honest). A dev item whose label hit exists only in the fallback run is tagged `fallback_hit` and counted as a **miss** in the honest columns; it is also listed by id.

- Dev set: `benchmarks/sprint0/eval_dev_clean_100.json` — 91 items / 47 sessions (dev split only; test set untouched).
- Catalog: 534 entries (raw_request_payload + mcp_schema_cache + 7 core defs).
- Limit per query: 5.

## Stage: `0_baseline_unmodified`

Empty rate (item queries): **27.47%** as measured vs **27.47%** honest (25/91 vs 25/91 empty; 0 queries non-empty only via fallback).

### Label mode: `primary_strict` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 18.68% | 18.68% |
| recall_at_3 | 32.97% | 32.97% |
| recall_at_5 | 37.36% | 37.36% |
| mrr | 0.2639 | 0.2639 |

Fallback-dependent hits: **0** (0.00% of items).

### Label mode: `same_turn` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 21.98% | 21.98% |
| recall_at_3 | 39.56% | 39.56% |
| recall_at_5 | 40.66% | 40.66% |
| mrr | 0.3031 | 0.3031 |

Fallback-dependent hits: **0** (0.00% of items).

### Label mode: `secondary_session` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 24.18% | 24.18% |
| recall_at_3 | 41.76% | 41.76% |
| recall_at_5 | 42.86% | 42.86% |
| mrr | 0.3251 | 0.3251 |

Fallback-dependent hits: **0** (0.00% of items).

## Stage: `1_day5_relaxed_gate_only`

Empty rate (item queries): **5.49%** as measured vs **5.49%** honest (5/91 vs 5/91 empty; 0 queries non-empty only via fallback).

### Label mode: `primary_strict` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 20.88% | 20.88% |
| recall_at_3 | 39.56% | 39.56% |
| recall_at_5 | 47.25% | 47.25% |
| mrr | 0.3137 | 0.3137 |

Fallback-dependent hits: **0** (0.00% of items).

### Label mode: `same_turn` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 24.18% | 24.18% |
| recall_at_3 | 46.15% | 46.15% |
| recall_at_5 | 50.55% | 50.55% |
| mrr | 0.3529 | 0.3529 |

Fallback-dependent hits: **0** (0.00% of items).

### Label mode: `secondary_session` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 26.37% | 26.37% |
| recall_at_3 | 48.35% | 48.35% |
| recall_at_5 | 51.65% | 51.65% |
| mrr | 0.3727 | 0.3727 |

Fallback-dependent hits: **0** (0.00% of items).

## Stage: `2_plus_4a_name_weight`

Empty rate (item queries): **5.49%** as measured vs **5.49%** honest (5/91 vs 5/91 empty; 0 queries non-empty only via fallback).

### Label mode: `primary_strict` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 26.37% | 26.37% |
| recall_at_3 | 47.25% | 47.25% |
| recall_at_5 | 52.75% | 52.75% |
| mrr | 0.3771 | 0.3771 |

Fallback-dependent hits: **0** (0.00% of items).

### Label mode: `same_turn` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 27.47% | 27.47% |
| recall_at_3 | 49.45% | 49.45% |
| recall_at_5 | 57.14% | 57.14% |
| mrr | 0.3991 | 0.3991 |

Fallback-dependent hits: **0** (0.00% of items).

### Label mode: `secondary_session` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 29.67% | 29.67% |
| recall_at_3 | 51.65% | 51.65% |
| recall_at_5 | 58.24% | 58.24% |
| mrr |  0.417 |  0.417 |

Fallback-dependent hits: **0** (0.00% of items).

## Stage: `3_plus_4b_server_routing`

Empty rate (item queries): **5.49%** as measured vs **5.49%** honest (5/91 vs 5/91 empty; 0 queries non-empty only via fallback).

### Label mode: `primary_strict` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 26.37% | 26.37% |
| recall_at_3 | 53.85% | 53.85% |
| recall_at_5 | 58.24% | 58.24% |
| mrr | 0.4005 | 0.4005 |

Fallback-dependent hits: **0** (0.00% of items).

### Label mode: `same_turn` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 26.37% | 26.37% |
| recall_at_3 | 56.04% | 56.04% |
| recall_at_5 | 61.54% | 61.54% |
| mrr | 0.4143 | 0.4143 |

Fallback-dependent hits: **0** (0.00% of items).

### Label mode: `secondary_session` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 28.57% | 28.57% |
| recall_at_3 | 58.24% | 58.24% |
| recall_at_5 | 62.64% | 62.64% |
| mrr | 0.4322 | 0.4322 |

Fallback-dependent hits: **0** (0.00% of items).

## Stage: `4_plus_4c_consistent_stemming`

Empty rate (item queries): **5.49%** as measured vs **5.49%** honest (5/91 vs 5/91 empty; 0 queries non-empty only via fallback).

### Label mode: `primary_strict` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 26.37% | 26.37% |
| recall_at_3 | 52.75% | 52.75% |
| recall_at_5 | 57.14% | 57.14% |
| mrr | 0.3974 | 0.3974 |

Fallback-dependent hits: **0** (0.00% of items).

### Label mode: `same_turn` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 26.37% | 26.37% |
| recall_at_3 | 54.95% | 54.95% |
| recall_at_5 | 60.44% | 60.44% |
| mrr | 0.4112 | 0.4112 |

Fallback-dependent hits: **0** (0.00% of items).

### Label mode: `secondary_session` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 28.57% | 28.57% |
| recall_at_3 | 57.14% | 57.14% |
| recall_at_5 | 62.64% | 62.64% |
| mrr | 0.4313 | 0.4313 |

Fallback-dependent hits: **0** (0.00% of items).

## Stage: `5_plus_4d_empty_fallback_full_day6`

Empty rate (item queries): **1.1%** as measured vs **5.49%** honest (1/91 vs 5/91 empty; 4 queries non-empty only via fallback).

### Label mode: `primary_strict` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 28.57% | 26.37% |
| recall_at_3 | 54.95% | 52.75% |
| recall_at_5 | 59.34% | 57.14% |
| mrr | 0.4194 | 0.3974 |

Fallback-dependent hits: **2** (2.20% of items).

| item | query | measured rank | fallback names returned |
|---|---|---|---|
| `dev-s6-048` | 'scraper creator' | 1 | mcp__composio__COMPOSIO_SEARCH_TOOLS, mcp__composio__COMPOSIO_GET_TOOL_SCHEMAS, mcp__composio__COMPOSIO_MULTI_EXECUTE_TOOL, mcp__composio__COMPOSIO_MANAGE_CONNECTIONS, mcp__figma__weave_list_tools |
| `dev-s6-054` | 'discord' | 1 | mcp__composio__COMPOSIO_SEARCH_TOOLS, mcp__composio__COMPOSIO_GET_TOOL_SCHEMAS, mcp__composio__COMPOSIO_MULTI_EXECUTE_TOOL, mcp__composio__COMPOSIO_MANAGE_CONNECTIONS, mcp__figma__weave_list_tools |

### Label mode: `same_turn` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 28.57% | 26.37% |
| recall_at_3 | 57.14% | 54.95% |
| recall_at_5 | 62.64% | 60.44% |
| mrr | 0.4332 | 0.4112 |

Fallback-dependent hits: **2** (2.20% of items).

| item | query | measured rank | fallback names returned |
|---|---|---|---|
| `dev-s6-048` | 'scraper creator' | 1 | mcp__composio__COMPOSIO_SEARCH_TOOLS, mcp__composio__COMPOSIO_GET_TOOL_SCHEMAS, mcp__composio__COMPOSIO_MULTI_EXECUTE_TOOL, mcp__composio__COMPOSIO_MANAGE_CONNECTIONS, mcp__figma__weave_list_tools |
| `dev-s6-054` | 'discord' | 1 | mcp__composio__COMPOSIO_SEARCH_TOOLS, mcp__composio__COMPOSIO_GET_TOOL_SCHEMAS, mcp__composio__COMPOSIO_MULTI_EXECUTE_TOOL, mcp__composio__COMPOSIO_MANAGE_CONNECTIONS, mcp__figma__weave_list_tools |

### Label mode: `secondary_session` (n=91)

| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |
|---|---|---|
| recall_at_1 | 30.77% | 28.57% |
| recall_at_3 | 59.34% | 57.14% |
| recall_at_5 | 64.84% | 62.64% |
| mrr | 0.4533 | 0.4313 |

Fallback-dependent hits: **2** (2.20% of items).

| item | query | measured rank | fallback names returned |
|---|---|---|---|
| `dev-s6-048` | 'scraper creator' | 1 | mcp__composio__COMPOSIO_SEARCH_TOOLS, mcp__composio__COMPOSIO_GET_TOOL_SCHEMAS, mcp__composio__COMPOSIO_MULTI_EXECUTE_TOOL, mcp__composio__COMPOSIO_MANAGE_CONNECTIONS, mcp__figma__weave_list_tools |
| `dev-s6-054` | 'discord' | 1 | mcp__composio__COMPOSIO_SEARCH_TOOLS, mcp__composio__COMPOSIO_GET_TOOL_SCHEMAS, mcp__composio__COMPOSIO_MULTI_EXECUTE_TOOL, mcp__composio__COMPOSIO_MANAGE_CONNECTIONS, mcp__figma__weave_list_tools |


## Supplementary: historical shadow corpus (187 tool_search sub-queries from `~/.hermes/state.db`)

Same catalog and same stage-5 flags, run over every sub-query recorded in historical
`tool_search` responses (read-only DB scan; queries redacted of secrets upstream):

| corpus | n queries | empty as measured | empty honest (no fallback) | non-empty only via fallback |
|---|---|---|---|---|
| shadow replay sub-queries | 187 | **1 (0.53%)** | **7 (3.74%)** | 6 (3.21%) |
| dev-set item queries | 91 | **1 (1.10%)** | **5 (5.49%)** | 4 (4.40%) |

The previously reported ~0.56% empty rate reproduces as 0.53% — and the honest
empty rate is **~7x higher (3.74%)**. On the dev set the gap is wider still
(1.10% vs 5.49%). Every "empty→non-empty" transition is produced solely by
`_empty_fallback_entries` returning composio/server-group stubs.

## Bottom line

- `empty_fallback` inflates dev-set `primary_strict` R@1 by **+2.20pp**
  (26.37%→28.57%), R@5 by **+2.20pp** (57.14%→59.34%), MRR by **+0.022**
  (0.3974→0.4194); identical deltas hold for `same_turn` and `secondary_session`.
- The honest stage-5 numbers equal stage-4 (pre-fallback) numbers exactly —
  i.e. **all** of mechanism 4d's measured recall gain is by-construction fallback
  hits (2 items: `dev-s6-048` 'scraper creator', `dev-s6-054` 'discord', both
  rank-1 hits on `composio_search_tools`).
- The fallback also masks the true empty rate ~5x on dev queries and ~7x on the
  shadow corpus.
