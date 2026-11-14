# Suggested upstream commit messages (conventional style)

The patch series ships as three file-level patches; if maintainers prefer the
per-mechanism split, the messages below map each mechanism to the hunks that
carry it. All flags live under `tools.tool_search.*` and default to the new
behaviour (`true`); setting a flag to `false` restores legacy behaviour.

## Patch 0001 — `tools/tool_search_catalog.py` (search ranking)

Suggested as one commit, or split per mechanism:

```
fix(tools): relax tool_search gate so df=0 query tokens no longer zero out results

_gate_token selected the highest-IDF query token including tokens absent from
the catalog (df=0: project names, foreign words, typos). A document without
that token was rejected outright, so one out-of-vocabulary word emptied every
result group. Add ignore_df0 (default on) and return None when no candidate
remains; search_catalog then falls back to multi-term coverage admission.
Config: tools.tool_search.relaxed_gate (default true; false = legacy strict gate).
```

```
feat(tools): weight tool-name field in tool_search BM25 ranking

Mechanism 4(a): long MCP descriptions buried exact/strong tool-name matches.
Add NAME_FIELD_BOOST, _entry_name_tokens, _is_exact_name_match (full name,
action name, or exact name-token-set match) and
_score_entry_with_name_weight; normalized separators (space/underscore/dot/
colon/hyphen) are treated equivalently, mcp__ prefix stripped.
Config: tools.tool_search.name_weight (default true).
```

```
feat(tools): route tool_search queries by MCP server prefix

Mechanism 4(b): when the first query token names a server (mcp__<srv>__* or
source_name), boost that server's entries — 100.0 base + coverage of the
remaining answerable tokens + discovery-action bonus — and prepend them to
the ranked list. Falls back to boosting all server entries when none match
the rest of the query.
Config: tools.tool_search.server_routing (default true).
```

```
feat(tools): consistent stemming and domain-token propagation for tool_search

Mechanism 4(c): _tokenize now splits camelCase boundaries before Snowflake
stemming so chatId and chats both stem to chat; build_catalog precomputes
_name_tokens and _propagate_server_domain_tokens injects server-characteristic
domain tokens (>=25% and >=2 tools of an mcp__<server>__ group) into sibling
tools whose descriptions omit the service noun. When strict required_terms
blocks results, a gate-bearing multi-token fallback (Pass 1) admits tools
carrying the rarest intent token plus >=1 other answerable term.
Config: tools.tool_search.consistent_stemming (default true).
```

```
feat(tools): empty-result fallback to meta-discovery tools in tool_search

Mechanism 4(d): when a query (typically naming an unknown/external service)
produces zero hits, return general discovery entries — composio_search_tools,
composio_get_tool_schemas, composio_multi_execute_tool,
composio_manage_connections, search_tools, list_tools — so the model has a
door into connector search instead of a dead end.
Config: tools.tool_search.empty_fallback (default true).
```

```
feat(tools): expose catalog_server_groups for tool_search result hints

New public helper returning sorted "<server> (<n> tools)" summaries; used by
tool_search dispatch to annotate every result group with
available_server_groups.
```

## Patch 0002 — `tools/tool_search_catalog.py` (listing render)

```
refactor(tools): tighten deferred-catalog listing rendering

Raise CATALOG_SUMMARY_MAX_CHARS 60 -> 80 (built-in tool first sentences are
pinned within this cap by tests/tools/test_tool_search.py). Render one-tool
groups as a bare "- name: desc" line with no "<label> tools (1):" heading;
hoist headless one-tool lines directly under the catalog header so they are
not misread as members of the preceding group; when collapsing oversized
listings, retry uncollapsed groups at "full" then "names" before degrading
everything to "summary".
```

## Patch 0003 — `tools/tool_search.py` (dispatch, config, session scope)

```
feat(tools): add tools.tool_search.* ranking flags to ToolSearchConfig

New ToolSearchConfig fields relaxed_gate, name_weight, server_routing,
consistent_stemming, empty_fallback — all default true, parsed in from_raw
with the same clamp/typo-safe pattern as existing fields — and plumbed into
search_catalog() in dispatch_tool_search.
```

```
feat(tools): annotate tool_search results with available_server_groups

Each per-query result group now carries the sorted server-group summary so
the model can see which MCP servers exist even when a query misses.
```

```
feat(tools): record hermes.tool_search.count metrics for tool_search

One metric row per dispatch: scope (local/connector/both), hit count, and
outcome (hits/no_hits/error/connector_unavailable). The query text is never
recorded.
```

```
fix(tools): report session-unavailable tools accurately in tool_search

session_tool_names() exposes the session's real tool list;
dispatch_tool_describe and resolve_underlying_call now surface
session_unavailable_error / not_deferrable_error(name, session_names) so a
core tool absent from this session reports "unavailable" instead of "call
it directly". New scope_block_reason() picks the right block message.
```

```
refactor(tools): shorten tool_search descriptions and schema text

Tighten the tool_search / tool_describe / tool_call description strings and
their JSON schema field descriptions; reword the connectors hint to cover
hosted connector tools that never appear in the local catalog.
```

```
feat(tools): thread call context into connector search/describe

dispatch_tool_search and dispatch_tool_describe accept an optional `call`
argument forwarded to connector_entries_by_group / remote_schemas_for.
```
