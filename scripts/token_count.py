#!/usr/bin/env python3
"""
A9 - Canonical MCP tool token counter (reconciliation).

Normalizes EVERY tool in benchmarks/sprint0/raw/raw_request_payload.json to the
OpenAI wire shape::

    {"type": "function", "function": {"name": ..., "description": ..., "parameters": ...}}

Rules (single source of truth - do not fork):
  * Raw payload tools carry {server, name, description, inputSchema}.
  * `name: null` placeholders (utility tools) are resolved READ-ONLY from
    ~/.hermes/cache/mcp_schema_cache.json -> <server>.utility_tools, consumed
    FIFO per server. The wire name is the utility schema.name
    (e.g. "mcp__figma__list_resources"); description/parameters come from
    schema.description / schema.parameters.
  * Regular tools: the payload stores a bare `name` plus a separate `server`
    field, but the Hermes/OpenAI wire convention (see tool_search_catalog.py,
    which strips the `mcp__` prefix, and step0_5 line ~30) is
    `mcp__<server_underscored>__<tool>`. We therefore emit
    function.name = `mcp__{server.replace("-","_")}__{name}` unless the name
    already carries the `mcp__` prefix. description<-description,
    parameters<-inputSchema.
  * Canonical serialization: json.dumps(tools, ensure_ascii=False) with
    default separators, summed per server. ensure_ascii=False is REQUIRED -
    the divergent audit numbers (118,710 / 118,000 / 122,310) came from mixed
    ensure_ascii settings and mixed shapes.
  * Token count: tiktoken cl100k_base when importable; otherwise a clearly
    labelled ESTIMATE of ceil(chars / 4). The estimator label is always
    reported so downstream consumers know which number they got.

Usage:
    python3 scripts/token_count.py            # human-readable + JSON summary
    python3 scripts/token_count.py --json     # machine-readable only
    python3 scripts/token_count.py --write-report reports/token_reconciliation.md
"""

import argparse
import json
import math
import os
import sys
from collections import defaultdict, deque

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PAYLOAD_PATH = os.path.join(REPO_ROOT, "benchmarks/sprint0/raw/raw_request_payload.json")
CACHE_PATH = os.path.expanduser("~/.hermes/cache/mcp_schema_cache.json")

# ---------------------------------------------------------------------------
# Tokenizer: cl100k via tiktoken if available, else labelled chars/4 estimate.
# ---------------------------------------------------------------------------

_TIKTOKEN = None
try:
    import tiktoken  # type: ignore

    _TIKTOKEN = tiktoken.get_encoding("cl100k_base")
except Exception:  # pragma: no cover - depends on environment
    _TIKTOKEN = None


def count_tokens(text: str) -> int:
    """Return token count. Falls back to ceil(chars/4) estimate."""
    if _TIKTOKEN is not None:
        return len(_TIKTOKEN.encode(text))
    return math.ceil(len(text) / 4)


def tokenizer_label() -> str:
    return "cl100k_base (tiktoken)" if _TIKTOKEN is not None else "ESTIMATE chars/4 (tiktoken unavailable)"


# ---------------------------------------------------------------------------
# Normalization
# ---------------------------------------------------------------------------

def load_utility_tools(cache_path: str = CACHE_PATH) -> dict:
    """Return {server: deque(utility_tool_schema_dict)} read-only."""
    if not os.path.exists(cache_path):
        return {}
    with open(cache_path, "r", encoding="utf-8") as f:
        cache = json.load(f)
    out = {}
    for server, entry in cache.items():
        utils = entry.get("utility_tools") or []
        if utils:
            out[server] = deque(u.get("schema") or {} for u in utils)
    return out


def normalize_tool(raw: dict, utility_pool: dict) -> dict:
    """Map one raw payload tool to OpenAI wire shape.

    Returns (wire_tool, resolved_name_or_None, was_placeholder).
    """
    server = raw.get("server", "unknown")
    name = raw.get("name")
    was_placeholder = name is None

    if was_placeholder:
        pool = utility_pool.get(server)
        schema = pool.popleft() if pool else {}
        fn = {
            "name": schema.get("name") or f"mcp__{server}__unknown_{id(raw)}",
            "description": schema.get("description") or "",
            "parameters": schema.get("parameters") or {"type": "object", "properties": {}},
        }
        name = fn["name"]
    else:
        wire_name = name if str(name).startswith("mcp__") else (
            f"mcp__{server.replace('-', '_')}__{name}"
        )
        fn = {
            "name": wire_name,
            "description": raw.get("description") or "",
            "parameters": raw.get("inputSchema") or {"type": "object", "properties": {}},
        }

    wire = {"type": "function", "function": fn}
    return wire, name, was_placeholder


def canonical_serialize(tools_wire: list) -> str:
    """Canonical wire serialization: ensure_ascii=False, default separators."""
    return json.dumps(tools_wire, ensure_ascii=False)


def reconcile(payload_path: str = PAYLOAD_PATH, cache_path: str = CACHE_PATH) -> dict:
    with open(payload_path, "r", encoding="utf-8") as f:
        payload = json.load(f)
    raw_tools = payload.get("mcp_tools_active", [])

    utility_pool = load_utility_tools(cache_path)

    # Preserve payload order; group normalized wire tools per server.
    per_server_wire = defaultdict(list)
    per_server_raw = defaultdict(list)
    resolved = []
    unresolved = []

    for raw in raw_tools:
        wire, name, was_ph = normalize_tool(raw, utility_pool)
        server = raw.get("server", "unknown")
        per_server_wire[server].append(wire)
        per_server_raw[server].append(raw)
        if was_ph:
            (resolved if name and "unknown_" not in name else unresolved).append(
                {"server": server, "name": name}
            )

    # Per-server canonical counts (sum of per-server dumps).
    breakdown = []
    total_chars = 0
    total_tokens = 0
    for server in sorted(per_server_wire):
        ser = canonical_serialize(per_server_wire[server])
        chars = len(ser)
        toks = count_tokens(ser)
        total_chars += chars
        total_tokens += toks
        breakdown.append(
            {
                "server": server,
                "tool_count": len(per_server_wire[server]),
                "placeholders_resolved": sum(
                    1 for r in per_server_raw[server] if r.get("name") is None
                ),
                "chars": chars,
                "tokens": toks,
            }
        )

    # Whole-list canonical count (single dump) for cross-checking.
    all_wire = [w for s in sorted(per_server_wire) for w in per_server_wire[s]]
    whole_ser = canonical_serialize(all_wire)
    whole_tokens = count_tokens(whole_ser)

    return {
        "payload_path": payload_path,
        "cache_path": cache_path,
        "tokenizer": tokenizer_label(),
        "total_tools": len(raw_tools),
        "total_placeholders": sum(1 for t in raw_tools if t.get("name") is None),
        "placeholders_resolved": len(resolved),
        "placeholders_unresolved": len(unresolved),
        "resolved_names": resolved,
        "unresolved": unresolved,
        "canonical_total_tokens": total_tokens,
        "canonical_total_chars": total_chars,
        "whole_list_tokens": whole_tokens,
        "whole_list_chars": len(whole_ser),
        "per_server": breakdown,
    }


def render_report(result: dict) -> str:
    lines = []
    lines.append("# Canonical MCP Tool Token Reconciliation (A9)")
    lines.append("")
    lines.append(f"- Payload: `{result['payload_path']}`")
    lines.append(f"- Schema cache (read-only): `{result['cache_path']}`")
    lines.append(f"- Tokenizer: **{result['tokenizer']}**")
    lines.append(f"- Serialization: `json.dumps(..., ensure_ascii=False)`, default separators, summed per server")
    lines.append("")
    lines.append("## Headline numbers")
    lines.append("")
    lines.append(f"- Total tools in `mcp_tools_active`: **{result['total_tools']}**")
    lines.append(f"- `name: null` placeholders: **{result['total_placeholders']}** "
                 f"(resolved: {result['placeholders_resolved']}, unresolved: {result['placeholders_unresolved']})")
    lines.append(f"- **CANONICAL total: {result['canonical_total_tokens']:,} tokens** "
                 f"({result['canonical_total_chars']:,} chars, per-server dumps summed)")
    lines.append(f"- Cross-check (single whole-list dump): {result['whole_list_tokens']:,} tokens")
    lines.append("")
    lines.append("## Why the audits disagreed")
    lines.append("")
    lines.append("- `audit_step0_1_tokens.py` counted `tools + utility_tools` straight from the "
                 "schema cache (different shape: bare `{name, description, inputSchema}` entries, "
                 "utility tools wrapped as `{schema, handler_key}`), serialized per server.")
    lines.append("- `step0_2_server_table.py` counted the raw payload tools **including the 22 "
                 "`name: null` placeholders as empty shells** (`{\"name\": null, \"description\": null, ...}`), "
                 "which under-counts because the real utility schemas were never substituted.")
    lines.append("- `step0_5_clean_dev_eval.py` dropped null-named tools entirely, changing the tool count.")
    lines.append("- Serializations mixed `ensure_ascii=True/False`; non-ASCII descriptions (em-dashes, "
                 "smart quotes) shift char counts by thousands, explaining 118,710 vs 118,000 vs 122,310.")
    lines.append("- This script fixes all of it: one wire shape, null names resolved from the cache, "
                 "one serialization (`ensure_ascii=False`), one tokenizer.")
    lines.append("")
    lines.append("## Per-server breakdown")
    lines.append("")
    lines.append("| Server | Tools | Placeholders resolved | Chars | Tokens |")
    lines.append("| :--- | ---: | ---: | ---: | ---: |")
    for s in result["per_server"]:
        lines.append(
            f"| `{s['server']}` | {s['tool_count']} | {s['placeholders_resolved']} | "
            f"{s['chars']:,} | {s['tokens']:,} |"
        )
    lines.append("")
    if result["resolved_names"]:
        lines.append("## Resolved placeholder names")
        lines.append("")
        for r in result["resolved_names"]:
            lines.append(f"- `{r['server']}` -> `{r['name']}`")
        lines.append("")
    if result["unresolved"]:
        lines.append("## UNRESOLVED placeholders (cache miss)")
        lines.append("")
        for r in result["unresolved"]:
            lines.append(f"- `{r['server']}` -> `{r['name']}`")
        lines.append("")
    return "\n".join(lines)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description="Canonical MCP tool token counter")
    ap.add_argument("--json", action="store_true", help="emit JSON summary only")
    ap.add_argument("--payload", default=PAYLOAD_PATH)
    ap.add_argument("--cache", default=CACHE_PATH)
    ap.add_argument("--write-report", metavar="PATH", help="also write markdown report")
    args = ap.parse_args(argv)

    result = reconcile(args.payload, args.cache)

    if args.write_report:
        os.makedirs(os.path.dirname(os.path.abspath(args.write_report)), exist_ok=True)
        with open(args.write_report, "w", encoding="utf-8") as f:
            f.write(render_report(result))

    if args.json:
        print(json.dumps(result, indent=2, ensure_ascii=False))
    else:
        print(render_report(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
