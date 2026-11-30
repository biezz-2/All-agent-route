#!/usr/bin/env python3
"""B8: token/latency impact benchmark for the hermes_search_fix tool-search patch.

Offline, no network. Builds the deferred-tool catalog from the same sources as
benchmarks/sprint0/day6_step3_shadow_replay.py::build_full_catalog (raw_request_payload.json
+ ~/.hermes/cache/mcp_schema_cache.json, read-only) and measures:

  1. Listing size: build_catalog_listing_with_form at the default 4000-token budget
     (names/mixed form) vs a raised 15000 budget (full form) -> chars and tokens/turn.
  2. search_catalog latency: 1000 queries on the real catalog (~500 tools),
     patched flags vs legacy strict-gate flags, plus a corpus-stats-cached variant.
  3. Catalog-build cost (build_catalog is re-run on every tool_search dispatch).

Run with a python that has snowballstemmer (the Hermes venv):

  /home/biezz/.hermes/installs/f1de9c47eba11578/environments/2789ac99a97c44c086794f11a64bbba9/venv/bin/python3 \
      scripts/bench_search_latency.py

Prints a JSON summary to stdout.
"""

from __future__ import annotations

import json
import math
import os
import statistics
import sys
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
HERMES_WORKSPACE = Path(
    "/home/biezz/.hermes/installs/f1de9c47eba11578/environments/"
    "2789ac99a97c44c086794f11a64bbba9/workspace"
)
HERMES_SITE = HERMES_WORKSPACE.parent / "lib" / "python3.14" / "site-packages"

for p in (str(REPO), str(HERMES_WORKSPACE), str(HERMES_SITE)):
    if p not in sys.path:
        sys.path.insert(0, p)

# Patched module under test (NOT the upstream copy in HERMES_WORKSPACE/tools).
from hermes_search_fix.tools import tool_search_catalog as tsc  # noqa: E402

RAW_PAYLOAD = REPO / "benchmarks/sprint0/raw/raw_request_payload.json"
MCP_CACHE = Path.home() / ".hermes/cache/mcp_schema_cache.json"
DEV_EVAL = REPO / "benchmarks/sprint0/eval_dev_clean_100.json"
N_QUERIES = 1000

PATCHED_FLAGS = dict(relaxed_gate=True, name_weight=True, server_routing=True,
                     consistent_stemming=True, empty_fallback=True)
LEGACY_FLAGS = dict(relaxed_gate=False, name_weight=False, server_routing=False,
                    consistent_stemming=False, empty_fallback=False)


def norm(name: str) -> str:
    return name.strip().replace("-", "_").lower()


def build_openai_tool_defs() -> list[dict]:
    """Same corpus as day6_step3_shadow_replay.build_full_catalog (minus core defs,
    which never defer and do not enter the listing)."""
    seen: set[str] = set()
    defs: list[dict] = []

    def add(name: str, description: str, parameters: dict) -> None:
        key = norm(name)
        if not name or key in seen:
            return
        seen.add(key)
        defs.append({"type": "function", "function": {
            "name": name, "description": description or "", "parameters": parameters or {}}})

    if RAW_PAYLOAD.exists():
        payload = json.loads(RAW_PAYLOAD.read_text())
        for t in payload.get("mcp_tools_active", []):
            if not t.get("name"):
                continue
            full = t["name"] if t["name"].startswith("mcp__") else f"mcp__{t['server']}__{t['name']}"
            add(full, t.get("description", ""), t.get("inputSchema", {}))
    if MCP_CACHE.exists():
        cache = json.loads(MCP_CACHE.read_text())
        servers = cache.get("servers", cache) if isinstance(cache, dict) else {}
        for srv_key, srv_data in servers.items():
            if not isinstance(srv_data, dict):
                continue
            srv_norm = srv_key.replace("-", "_")
            for arr_key in ("tools", "utility_tools"):
                for t in srv_data.get(arr_key, []):
                    tname = t.get("name", "")
                    full = tname if tname.startswith("mcp__") else f"mcp__{srv_norm}__{tname}"
                    add(full, t.get("description", ""),
                        t.get("parameters") or t.get("inputSchema") or {})
    return defs


def build_queries(catalog: list[tsc.CatalogEntry]) -> list[str]:
    """1000 deterministic queries: real dev queries cycled + synthetic
    server/action/object queries derived from catalog names."""
    queries: list[str] = []
    if DEV_EVAL.exists():
        items = json.loads(DEV_EVAL.read_text()).get("items", [])
        dev_qs = [i["query"] for i in items if i.get("query")]
        # cycle dev queries first so real traffic shape leads
        while len(queries) < min(len(dev_qs), N_QUERIES):
            queries.extend(dev_qs)
        queries = queries[:N_QUERIES]
    # synthetic fill: tool-name token queries + server-scoped queries
    i = 0
    while len(queries) < N_QUERIES:
        e = catalog[i % len(catalog)]
        parts = e.name.removeprefix("mcp__").replace("-", "_").split("__")
        if len(parts) >= 3:
            action = parts[-1].replace("_", " ")
            words = action.split()
            queries.append(" ".join(words[:3]))
            queries.append(f"{parts[1].replace('_', ' ')} {words[0] if words else ''} {e.description.split('.')[0][:30]}".strip())
        else:
            words = e.name.replace("_", " ").split()
            queries.append(" ".join(words[:3]))
        i += 1
    return queries[:N_QUERIES]


def time_queries(catalog, queries, flags, corpus_stats=None):
    lat = []
    t0 = time.perf_counter()
    for q in queries:
        s = time.perf_counter()
        tsc.search_catalog(catalog, q, limit=5, corpus_stats=corpus_stats, **flags)
        lat.append((time.perf_counter() - s) * 1000.0)
    total = time.perf_counter() - t0
    lat.sort()
    return {
        "n": len(lat),
        "total_s": round(total, 3),
        "mean_ms": round(statistics.fmean(lat), 3),
        "p50_ms": round(lat[len(lat) // 2], 3),
        "p95_ms": round(lat[int(len(lat) * 0.95)], 3),
        "max_ms": round(lat[-1], 3),
    }


def main() -> None:
    defs = build_openai_tool_defs()

    # Offline the tool registry is empty, so _classify_source would lump every tool
    # into one "other" group (one giant server -> whole listing collapses to a stub).
    # Production registers each MCP tool under toolset "mcp-<server>"; reproduce that
    # grouping from the mcp__<server>__<tool> name so per-server degradation is real.
    real_classify = tsc._classify_source

    def offline_classify(name: str):
        if name.startswith("mcp__"):
            parts = name.split("__")
            if len(parts) >= 3:
                return ("mcp", f"mcp-{parts[1]}")
        return real_classify(name)

    tsc._classify_source = offline_classify
    try:
        results = _run(defs)
    finally:
        tsc._classify_source = real_classify
    print(json.dumps(results, indent=2))


def _run(defs: list[dict]) -> dict:
    t0 = time.perf_counter()
    catalog = tsc.build_catalog(defs)
    build_s = time.perf_counter() - t0
    # corpus stats cost (recomputed inside every search_catalog call in production)
    t0 = time.perf_counter()
    stats = tsc._corpus_stats(catalog)
    stats_s = time.perf_counter() - t0

    listing_names, form_names = tsc.build_catalog_listing_with_form(defs, max_tokens=4000)
    listing_full, form_full = tsc.build_catalog_listing_with_form(defs, max_tokens=15000)

    def tok_est(text: str | None) -> dict:
        chars = len(text or "")
        out = {"chars": chars, "tokens_chars_div_4": math.ceil(chars / tsc.CHARS_PER_TOKEN)}
        try:
            import tiktoken
            for enc_name in ("cl100k_base", "o200k_base"):
                out[f"tokens_{enc_name}"] = len(tiktoken.get_encoding(enc_name).encode(text or ""))
        except Exception:
            pass
        return out

    # Whole-deferrable-set schema cost if NOT deferred (pre-patch baseline);
    # same chars/4 rule as tool_search.estimate_tokens_from_schemas.
    deferrable_tokens_est = math.ceil(sum(
        len(json.dumps(td, ensure_ascii=False, separators=(",", ":"))) for td in defs
    ) / tsc.CHARS_PER_TOKEN)

    queries = build_queries(catalog)
    results = {
        "catalog_tools": len(catalog),
        "tool_defs": len(defs),
        "queries": len(queries),
        "build_catalog_once_s": round(build_s, 3),
        "corpus_stats_once_s": round(stats_s, 4),
        "listing_default_4000": {"form": form_names, **tok_est(listing_names)},
        "listing_raised_15000": {"form": form_full, **tok_est(listing_full)},
        "listing_delta_full_minus_names": {
            "extra_chars": len(listing_full or "") - len(listing_names or ""),
            "extra_tokens_chars_div_4": (
                math.ceil(len(listing_full or "") / 4.0) - math.ceil(len(listing_names or "") / 4.0)),
        },
        "deferred_schemas_tokens_est_chars_div_4": deferrable_tokens_est,
        "latency": {
            "patched_flags": time_queries(catalog, queries, PATCHED_FLAGS),
            "legacy_flags": time_queries(catalog, queries, LEGACY_FLAGS),
            "patched_flags_stats_cached": time_queries(catalog, queries, PATCHED_FLAGS, corpus_stats=stats),
        },
    }
    # per-7-query tool_search call estimate (max queries per bridge call = 7)
    for k, v in results["latency"].items():
        v["est_ms_per_tool_search_call_7q"] = round(v["mean_ms"] * 7, 1)
    return results


if __name__ == "__main__":
    main()
