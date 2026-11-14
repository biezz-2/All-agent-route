# B8 — Token & Latency Impact of `hermes_search_fix` (tool_search patch)

Date: 2026-11-15 · Branch: `agent/B8` · Scope: measure only (no eval_test_clean_50.json, `~/.hermes` read-only, no network).

## Data sources

| Source | Used for |
|---|---|
| `benchmarks/sprint0/raw/day6_step456_report.json` → `step_5_listing_full_and_cache_analysis`, `step_6_turn1_last_7_days` | Listing token numbers (292-tool set), turn-1 cache_read sampling |
| `benchmarks/sprint0/raw/hop2_hermes_to_llm.json` | Bridge-tools baseline: 21 tools ≈ 9,921 tok (cl100k) |
| `benchmarks/sprint0/raw/system_audit_summary.json` | System-prompt baseline: 11,218 tok cl100k |
| `benchmarks/sprint0/raw/raw_request_payload.json` + `~/.hermes/cache/mcp_schema_cache.json` (read-only) | Real tool corpus → 537 deferrable tool defs |
| `hermes_search_fix/tools/tool_search_catalog.py` (`build_catalog`, `build_catalog_listing_with_form`, `search_catalog`) | Listing render + latency bench via `scripts/bench_search_latency.py` |

## Corpus

- **537 deferrable tool defs** built from `raw_request_payload.json` (`mcp_tools_active`, 314) + `mcp_schema_cache.json` (dedup union) — inside the expected ~445–558 production range.
- Offline the tool registry is empty, so `_classify_source` was monkeypatched in the bench to derive `mcp-<server>` groups from `mcp__<server>__<tool>` names (matches production toolset naming); without it all 537 tools collapse into one `other` group and the listing degrades to a 146-char stub — itself a finding (see Risks).
- 1,000 queries: 91 real dev queries cycled + synthetic server/action/object queries from catalog names.
- Machine was shared with ~50 parallel agents; latency numbers are ranges across 2 runs.

## 1. Token delta per turn (listing → `tool_search` description)

The deferred-catalog listing is embedded in the `tool_search` bridge description (`tool_search.py:281-289`), i.e. inside the tools array of every request.

| Listing form | Budget | Chars | Tokens (chars/4, the code's own metric) | tiktoken est. |
|---|---|---|---|---|
| `mixed` (default 4000) | 4000 | 14,321 | **3,581** | ~4,600 (step5 ratio 0.325 tok/char) |
| `full` | 15000 | 49,890 | **12,473** | ~16,200 |
| **Δ full − mixed** | — | +35,569 | **+8,892** | ~+11,600 |

Context from prior measurements (292-tool subset, `day6_step456_report.json` step_5): names-form 10,733 chars = 3,484 tok cl100k / 3,497 o200k; full-form 30,062 chars = 8,060 / 7,831; Δ ≈ +4,334–4,576 tok. The 537-tool corpus roughly doubles that delta.

**Per-turn delta:**
- Under the **default budget (4000)** the listing costs ≈ **3.6k tokens/turn** (chars/4) vs a bare bridge (~0). This is the price of ambient discoverability; it replaces ≈ **152k tokens/turn** (chars/4 estimate of the 537 full JSON schemas) that the pre-patch tools array would carry — a **~97–98% reduction** of the deferred surface.
- If `listing_max_tokens` is raised enough to render `full`, the prefix grows by **≈ +8.9k tokens (chars/4)** vs the mixed form — paid on every request, every turn.

## 2. Cache-read impact

- The listing is rendered with **deterministic sorted ordering** (`tool_search_catalog.py:506-512` docstring: "byte-stable — the request prefix stays cacheable"), so it sits inside the cacheable prefix (system prompt 11,218 tok + tools array).
- Step-6 turn-1 sampling (last 7 days, `api_call_count=1`): cache-hit sessions show `cache_read_tokens` 16,989–24,780 — only reachable if the tools array (incl. listing) is inside the cached prefix; median total prompt ≈ 24.9k (native) / 41.1k (api_server).
- **Impact:** the ≈3.6k listing tokens are billed as `cache_write` once per provider cache TTL (~5 min typical) and as cheap `cache_read` on warm turns. Raising the budget to `full` adds ≈+8.9k to that cached prefix — it does **not** cause per-turn churn (form is stable within a session), but it raises the cache-miss cost floor by the same amount and slightly increases cache-read volume on every subsequent turn.
- Risk: `form` can flip `mixed → groups` if the catalog grows past budget (e.g. new MCP servers) — a one-time prefix change that invalidates the cache for that session, not a recurring cost.

## 3. `search_catalog` latency (1,000 queries, ~537-tool catalog)

| Config | mean ms/query | p50 | p95 | max | est. per `tool_search` call (≤7 queries) |
|---|---|---|---|---|---|
| Patched flags (relaxed_gate, name_weight, server_routing, consistent_stemming, empty_fallback) | **20.6–28.0** | 14.6–16.5 | 41–80 | 196–361 | **~144–196 ms** |
| Legacy strict flags (all off) | **8.2–9.0** | 6.6–7.6 | 14.5–15.4 | 42–72 | ~57–63 ms |
| Patched + `corpus_stats` precomputed | **8.9–13.6** | 8.2–18.8 | 13.7–25.8 | 27–343 | ~63–95 ms |

**Dominant cost found:** `dispatch_tool_search` (`tool_search.py:473`) calls `search_catalog` **without** `corpus_stats`, so `_corpus_stats(catalog)` — an O(total catalog tokens) Counter pass (~9–24 ms measured once) — is recomputed **per query**. With stats cached, patched search ≈ legacy speed (~9 ms); the extra patched machinery (server routing, coverage fallback) costs only ~1–5 ms/query. Per 7-query call the stats recomputation alone adds **~70–170 ms**.

**Catalog rebuild per dispatch:** `build_catalog(_deferrable_in(...))` runs on every `tool_search` call (stateless by design): **0.3–0.7 s** warm, up to ~2.0 s cold (Snowball stemming ~537 tools). This is the single largest latency item of a `tool_search` invocation — larger than all 7 searches combined.

## 4. Bottom line

- **Tokens:** default listing ≈ +3.6k tok/turn vs bare bridge, but saves ~150k tok/turn of deferred schemas; raising budget to `full` costs another ~+8.9k/turn. Cache-friendly (byte-stable prefix); impact is a one-time cache_write, then cheap cache_read.
- **Latency:** `search_catalog` ~2.5–3× slower than legacy per query (mean ~21–28 vs ~8–9 ms), almost entirely from per-query `_corpus_stats` recomputation; ~0.3–0.7 s catalog rebuild per dispatch dominates end-to-end `tool_search` latency. Both are CPU-only, no network.
- **Suggested follow-ups (not implemented):** pass a per-dispatch `corpus_stats` into `search_catalog` (~70–170 ms saved per call); cache `build_catalog` per assembly (~0.3–2 s saved per call) — both preserve the stateless-catalog invariant if keyed on the tool-defs identity.

## Reproduce

```bash
/home/biezz/.hermes/installs/f1de9c47eba11578/environments/2789ac99a97c44c086794f11a64bbba9/venv/bin/python3 \
  scripts/bench_search_latency.py
```

Offline; reads `benchmarks/sprint0/raw/*` + `~/.hermes/cache/mcp_schema_cache.json` (read-only). Requires `snowballstemmer` (Hermes venv). No `tiktoken` in env → tokens reported as chars/4 (the code's own `CHARS_PER_TOKEN` budget metric); step5 tiktoken ratios (~0.325 tok/char) used for estimates.
