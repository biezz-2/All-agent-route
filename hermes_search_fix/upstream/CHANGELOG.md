# hermes_search_fix — Upstream Patch Package

Patch series against pinned upstream `NousResearch/hermes-agent` @ `b200f5bc60e31588ba2cb60e288029c4a54ba5fa`
(`tools/tool_search_catalog.py`, `tools/tool_search.py`).

Base extraction: `git -C ~/.hermes/hermes-agent show b200f5bc:<path>` → `diff -u` → `patch -p1`.
Verified: applying the series in order reproduces the fork files byte-for-byte.

## Patch series

| Patch | File(s) | Contents |
|---|---|---|
| `0001-catalog-search-ranking.patch` | `tools/tool_search_catalog.py` | camelCase tokenization, `_name_tokens` index field, server domain-token propagation, `_gate_token(ignore_df0=)`, `NAME_FIELD_BOOST` / `_is_exact_name_match` / `_score_entry_with_name_weight`, `catalog_server_groups`, `_empty_fallback_entries`, `search_catalog()` relaxed-gate admission + multi-term fallbacks + server-prefix routing |
| `0002-catalog-listing-render.patch` | `tools/tool_search_catalog.py` | `CATALOG_SUMMARY_MAX_CHARS` (60→80), single-tool group rendering without heading, headless one-tool lines hoisted under the catalog header, largest-group-first summary collapse with full/names retry for the rest |
| `0003-tool-search-dispatch.patch` | `tools/tool_search.py` | `ToolSearchConfig` flag fields + `from_raw` parsing, flag plumbing into `search_catalog`, `available_server_groups` in each result group, `_record_search_metric` (`hermes.tool_search.count`), session-scope error surfacing (`session_tool_names`, `session_unavailable_error`, `scope_block_reason`), `call` param threaded to connector search/describe, shortened tool descriptions and schema text |

Apply: `patch -p1 < 0001-... && patch -p1 < 0002-... && patch -p1 < 0003-...`
(or `git am`-style per-commit split using `COMMIT_MESSAGES.md`).

## Configuration flags (`tools.tool_search.*` in `config.yaml`)

All parsed by `ToolSearchConfig.from_raw`; every flag defaults to `true` (new behaviour).
Set any to `false` to restore the legacy pinned-upstream behaviour for that mechanism only.

| Flag | Default | Mechanism | Effect when `false` |
|---|---|---|---|
| `tools.tool_search.relaxed_gate` | `true` | Relaxed df=0 gate | `_gate_token` keeps legacy strict selection (a df=0 query token can zero out all results); multi-term coverage fallbacks disabled |
| `tools.tool_search.name_weight` | `true` | Mechanism 4(a) | No `NAME_FIELD_BOOST` name-field boost; exact-name match limited to literal `entry.name.lower() == query` |
| `tools.tool_search.server_routing` | `true` | Mechanism 4(b) | No server-prefix routing: first query token is not used to boost/re-rank tools of the named MCP server |
| `tools.tool_search.consistent_stemming` | `true` | Mechanism 4(c) | The gate-bearing multi-token fallback ("Pass 1") in `search_catalog` is skipped; Pass 2 non-gate fallback still applies |
| `tools.tool_search.empty_fallback` | `true` | Mechanism 4(d) | Empty result stays empty — no fallback to `composio_search_tools` / `search_tools` meta-discovery entries |

Notes on flag granularity:
- `consistent_stemming` and `empty_fallback` are consulted only inside the
  `relaxed_gate` paths of `search_catalog`; with `relaxed_gate: false` they are inert.
- camelCase splitting in `_tokenize` and `_propagate_server_domain_tokens` in
  `build_catalog` are **unconditional** — they have no dedicated off switch.

Pre-existing flags (unchanged by this series): `enabled`, `threshold_pct`,
`search_default_limit`, `max_search_limit`, `listing`, `listing_max_tokens`, `defer`.

## Behaviour notes for reviewers

- `_tokenize` now splits camelCase (`chatId` → `chat id`) before Snowball stemming;
  this is shared by index and query paths and is **not** flag-gated.
- `_propagate_server_domain_tokens` mutates `entry._tokens` at `build_catalog` time
  (domain tokens present in ≥25% and ≥2 tools of an `mcp__<server>__*` group);
  likewise unconditional — `consistent_stemming` only gates the Pass-1 fallback.
- `search_catalog` signature gains five keyword-only bool params, all default `true`;
  direct callers that omit them get the new behaviour.
- `dispatch_tool_search` response groups gain `available_server_groups` (sorted
  `"<server> (<n> tools)"` strings) on every query group.
- `hermes.tool_search.count` metric rows record scope/hits/outcome only — never the query.
- `resolve_underlying_call` / `dispatch_tool_describe` now report session-unavailable
  core tools via `session_unavailable_error` instead of "call it directly".

## Tests

`hermes_search_fix/tests/test_gate_token_df0.py` covers the df=0 gate fix, the loose
multi-term fallback, the `relaxed_gate=False` legacy path, mechanism 4(a) name
weighting, and mechanism 4(d) empty fallback. It is harness-specific (sys.path shim
to the pinned checkout) and is intentionally not part of the upstream patch series;
upstream equivalents should land under `tests/tools/test_tool_search*.py`.
