# hermes_search_fix — Pinned Fork of the Hermes `tool_search` Layer

> **STATUS: NOT VALIDATED ON THE TEST SET.** All numbers below are from the
> development split only. `eval_test_clean_50.json`
> (`SHA-256: 046ffdbf82fb05a8d08969e072c1d622d5b753020f645ee29dca374cc044a26e`)
> has **never been run** through retrieval. Treat every metric here as
> exploratory, not as evidence of generalization.

## What this is

A **pinned, minimally-modified fork** of the deferred-tool catalog layer
(`tool_search`) in the Hermes agent (`~/.hermes/hermes-agent`). It bundles two
files:

- `tools/tool_search_catalog.py` — BM25 catalog over deferrable tool defs +
  budgeted, byte-stable catalog listing embedded in the bridge.
- `tools/tool_search.py` — the bridge tools (`tool_search`, `tool_describe`,
  `tool_call`), assembly/activation logic, and configuration resolution.

It exists to carry five retrieval-quality mechanisms on top of upstream:

| Flag (under `tools.tool_search` in config) | Default | Mechanism |
|---|---|---|
| `relaxed_gate` | `true` | Ignore `df=0` in `_gate_token` + multi-term fallback (legacy strict gate with `false`) |
| `name_weight` | `true` | Tool-name field weight (3.5x), normalized exact name match, hybrid length penalty |
| `server_routing` | `true` | Server-prefix detection routes/prioritizes candidates from the named server |
| `consistent_stemming` | `true` | camelCase/PascalCase splitting before Snowball stemming + server domain token propagation |
| `empty_fallback` | `true` | On empty results, fall back to `composio_search_tools` + server-group listing (respects `TestRelevanceFloor`) |

There are also pre-existing upstream knobs (`enabled`, `threshold_pct`,
`search_default_limit`, `max_search_limit`, `listing`, `listing_max_tokens`,
`defer`) documented in `tools/tool_search.py::ToolSearchConfig`.

## Pinned version

See `PINNED_VERSION.json`: upstream commit
`b200f5bc60e31588ba2cb60e288029c4a54ba5fa` of `/home/biezz/.hermes/hermes-agent`.
The running Hermes install is **not** modified (`running_hermes_modified: false`).

## Installation — and why you probably shouldn't

Two options, **both with real risk**:

1. **Copy the two files into `~/.hermes/hermes-agent/tools/`**, overwriting
   upstream `tool_search.py` / `tool_search_catalog.py`. This is the drop-in
   path — and it is currently **known-broken as a drop-in** (see Limitations).
   Back up the originals first; there is no rollback story beyond copying them
   back.
2. **Run via `PYTHONPATH`** pointing at this directory (or its parent), so
   `import tools.tool_search` resolves to this fork instead of the installed
   package. This shadows the `tools` package — fragile, depends on import
   order, and can silently break other imports of `tools.*`.

Neither path has been exercised end-to-end in a live Hermes session in this
worktree. Do not deploy without testing on a scratch profile.

## Limitations (read before using)

- **Catalog-layer only.** This fork changes retrieval ranking/catalog listing
  only. It does not change how the agent calls tools at runtime.
- **Known import coupling bug:** `tools/tool_search.py` contains absolute
  imports like `from tools.tool_search_catalog import ...` (and
  `from tools.registry import ...`, `from toolsets import ...`). As shipped,
  `from tools.tool_search_catalog import` resolves to the **wrong package**
  when this tree is imported outside the hermes-agent source layout — the
  `tools` package name collides. This is exactly why the drop-in copy fails:
  the fork was audited against the hermes-agent repo layout, not as a
  standalone package. A correct installation requires either in-place
  overwrite inside the repo (path 1, after fixing any upstream drift since
  `b200f5bc`) or a namespace/package shim.
- **Dev-set metrics may overstate quality.** See below.

## Numbers (defensible claims only)

From `benchmarks/sprint0/SPRINT0_STATE.md` §7 — 5-fold session-based
cross-validation on **dev-91** (91 items / 47 sessions, fully mechanical, no
filtering):

| Variant | Primary R@5 | Session R@5 | Primary MRR | Session MRR |
|---|---|---|---|---|
| Baseline (unmodified) | 37.4% | 42.9% | 0.2639 | 0.3251 |
| relaxed_gate only | 47.2% | 51.6% | 0.3137 | 0.3727 |
| + name_weight | 52.8% | 58.2% | 0.3771 | 0.4170 |
| + server_routing | 58.2% | 62.6% | 0.4005 | 0.4322 |
| + consistent_stemming | 57.1% | 62.6% | 0.3974 | 0.4313 |
| **+ empty_fallback (full, this fork)** | **59.3%** | **64.8%** | **0.4194** | **0.4533** |

- Primary R@5 CV: `58.7% ± 11.2%`; Session R@5 CV: `64.2% ± 10.9%` — the fold
  variance is large; treat point estimates cautiously.
- Empty-result rate on the 180 historical sub-query shadow replay:
  **0.56% (1/180)** with all mechanisms on, vs 29.44% strict-gate search and
  31.11% historical runtime. **This 0.56% is by-construction** — the
  `empty_fallback` mechanism guarantees non-empty output for covered query
  classes, so it measures mechanism coverage, not retrieval quality.
- On the aligned-intent dev subset (n=68 of 91), primary R@5 rises
  50.0% → 77.9% and session R@5 57.4% → 85.3% — i.e., a chunk of dev misses
  are artifacts of historical runtime state (offline servers, unrelated
  housekeeping calls), not retrieval failure.

**The test split has not been evaluated.** No claim in this README should be
read as test-set performance.

## Tests

`tests/test_gate_token_df0.py` covers the `relaxed_gate` mechanism and the
relevance floor regression. It is a unit test of the catalog layer, not an
end-to-end Hermes evaluation.
