# Canonical MCP Tool Token Reconciliation (A9)

- Payload: `/home/biezz/Documents/Project/coding/All-Agent-Route-wt/A9/benchmarks/sprint0/raw/raw_request_payload.json`
- Schema cache (read-only): `/home/biezz/.hermes/cache/mcp_schema_cache.json`
- Tokenizer: **ESTIMATE chars/4 (tiktoken unavailable)**
- Serialization: `json.dumps(..., ensure_ascii=False)`, default separators, summed per server

## Headline numbers

- Total tools in `mcp_tools_active`: **314**
- `name: null` placeholders: **22** (resolved: 22, unresolved: 0)
- **CANONICAL total: 119,383 tokens** (477,513 chars, per-server dumps summed)
- Cross-check (single whole-list dump): 119,379 tokens

## Why the audits disagreed

- `audit_step0_1_tokens.py` counted `tools + utility_tools` straight from the schema cache (different shape: bare `{name, description, inputSchema}` entries, utility tools wrapped as `{schema, handler_key}`), serialized per server.
- `step0_2_server_table.py` counted the raw payload tools **including the 22 `name: null` placeholders as empty shells** (`{"name": null, "description": null, ...}`), which under-counts because the real utility schemas were never substituted.
- `step0_5_clean_dev_eval.py` dropped null-named tools entirely, changing the tool count.
- Serializations mixed `ensure_ascii=True/False`; non-ASCII descriptions (em-dashes, smart quotes) shift char counts by thousands, explaining 118,710 vs 118,000 vs 122,310.
- This script fixes all of it: one wire shape, null names resolved from the cache, one serialization (`ensure_ascii=False`), one tokenizer.

## Per-server breakdown

| Server | Tools | Placeholders resolved | Chars | Tokens |
| :--- | ---: | ---: | ---: | ---: |
| `canva` | 50 | 0 | 109,731 | 27,433 |
| `coding_agent` | 10 | 4 | 4,346 | 1,087 |
| `composio` | 12 | 0 | 31,370 | 7,843 |
| `figma` | 46 | 4 | 103,276 | 25,819 |
| `github-biezz-2` | 26 | 0 | 18,374 | 4,594 |
| `jules` | 10 | 2 | 8,393 | 2,099 |
| `langgraph-memory` | 41 | 4 | 18,172 | 4,543 |
| `mirofish` | 22 | 0 | 10,040 | 2,510 |
| `ouroboros` | 40 | 4 | 70,203 | 17,551 |
| `pencil` | 5 | 0 | 9,292 | 2,323 |
| `searxng` | 6 | 2 | 7,329 | 1,833 |
| `stitch` | 18 | 2 | 47,223 | 11,806 |
| `supabase` | 11 | 0 | 8,904 | 2,226 |
| `ui-skills` | 2 | 0 | 763 | 191 |
| `wisprflow` | 15 | 0 | 30,097 | 7,525 |

## Resolved placeholder names

- `figma` -> `mcp__figma__list_resources`
- `figma` -> `mcp__figma__read_resource`
- `figma` -> `mcp__figma__list_prompts`
- `figma` -> `mcp__figma__get_prompt`
- `langgraph-memory` -> `mcp__langgraph_memory__list_resources`
- `langgraph-memory` -> `mcp__langgraph_memory__read_resource`
- `langgraph-memory` -> `mcp__langgraph_memory__list_prompts`
- `langgraph-memory` -> `mcp__langgraph_memory__get_prompt`
- `ouroboros` -> `mcp__ouroboros__list_resources`
- `ouroboros` -> `mcp__ouroboros__read_resource`
- `ouroboros` -> `mcp__ouroboros__list_prompts`
- `ouroboros` -> `mcp__ouroboros__get_prompt`
- `stitch` -> `mcp__stitch__list_resources`
- `stitch` -> `mcp__stitch__read_resource`
- `jules` -> `mcp__jules__list_prompts`
- `jules` -> `mcp__jules__get_prompt`
- `coding_agent` -> `mcp__coding_agent__list_resources`
- `coding_agent` -> `mcp__coding_agent__read_resource`
- `coding_agent` -> `mcp__coding_agent__list_prompts`
- `coding_agent` -> `mcp__coding_agent__get_prompt`
- `searxng` -> `mcp__searxng__list_resources`
- `searxng` -> `mcp__searxng__read_resource`
