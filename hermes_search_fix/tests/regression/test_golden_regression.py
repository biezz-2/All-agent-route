"""B5 - Golden-query regression suite for the tool_search fork.

Golden queries are sampled from ``benchmarks/sprint0/eval_dev_clean_100.json``
(dev split only; ``eval_test_clean_50.json`` is never read). Each item asserts
that an expected tool lands in the top-5 of ``search_catalog`` from the
``hermes_search_fix`` fork, built over the real deferred-tool catalog
(``benchmarks/sprint0/raw/raw_request_payload.json`` + the read-only
``~/.hermes/cache/mcp_schema_cache.json`` snapshot).

Items with ``"expect": "empty"`` pin queries that currently return no results.

Run with the Hermes environment python (needs ``snowballstemmer`` + ``pytest``):

    /home/biezz/.hermes/installs/f1de9c47eba11578/environments/2789ac99a97c44c086794f11a64bbba9/venv/bin/python3 \
        -m pytest hermes_search_fix/tests/regression/ -v
"""

from __future__ import annotations

import json
import os
import sys
from pathlib import Path

import pytest

_REGRESSION_DIR = Path(__file__).resolve().parent
_WORKTREE_ROOT = _REGRESSION_DIR.parents[2]  # .../All-Agent-Route-wt/B5
_FORK_ROOT = _WORKTREE_ROOT / "hermes_search_fix"
_UPSTREAM_ROOT = "/home/biezz/.hermes/hermes-agent"
_HERMES_CACHE = Path.home() / ".hermes" / "cache" / "mcp_schema_cache.json"
_RAW_PAYLOAD = _WORKTREE_ROOT / "benchmarks" / "sprint0" / "raw" / "raw_request_payload.json"
_GOLDEN_PATH = _REGRESSION_DIR / "golden_queries.json"

for _p in (str(_WORKTREE_ROOT), str(_FORK_ROOT), _UPSTREAM_ROOT):
    if _p not in sys.path:
        sys.path.insert(0, _p)

from hermes_search_fix.tools import tool_search_catalog as tsc  # noqa: E402


def _norm(name: str) -> str:
    return name.strip().replace("-", "_").lower()


def _openai_tool(full_name: str, description: str, parameters: dict) -> dict:
    return {
        "type": "function",
        "function": {
            "name": full_name,
            "description": description or "",
            "parameters": parameters or {},
        },
    }


def build_catalog() -> list:
    """Rebuild the deferred-tool catalog exactly like the Sprint-0 harness:
    raw request payload first, then the read-only ~/.hermes MCP schema cache."""
    seen: set[str] = set()
    openai_tools: list[dict] = []

    def add(full_name: str, description: str, parameters: dict) -> None:
        key = _norm(full_name)
        if key in seen:
            return
        seen.add(key)
        openai_tools.append(_openai_tool(full_name, description, parameters))

    if _RAW_PAYLOAD.exists():
        payload = json.loads(_RAW_PAYLOAD.read_text())
        for t in payload.get("mcp_tools_active", []):
            if not t.get("name"):
                continue
            raw = t["name"]
            full = raw if raw.startswith("mcp__") else f"mcp__{t['server']}__{raw}"
            add(full, t.get("description", ""), t.get("inputSchema", {}))

    if _HERMES_CACHE.exists():
        cache = json.loads(_HERMES_CACHE.read_text())
        servers = cache.get("servers", cache) if isinstance(cache, dict) else {}
        for srv_key, srv_data in (servers or {}).items():
            if not isinstance(srv_data, dict):
                continue
            srv_norm = srv_key.replace("-", "_")
            for arr_key in ("tools", "utility_tools"):
                for t in srv_data.get(arr_key, []):
                    tname = t.get("name", "")
                    if not tname:
                        continue
                    full = tname if tname.startswith("mcp__") else f"mcp__{srv_norm}__{tname}"
                    add(full, t.get("description", ""),
                        t.get("inputSchema", {}) or t.get("schema", {}))

    return tsc.build_catalog(openai_tools)


@pytest.fixture(scope="module")
def catalog():
    cat = build_catalog()
    assert cat, "catalog build failed: no tools loaded"
    return cat


_GOLDEN = json.loads(_GOLDEN_PATH.read_text())["items"]


def _acceptable(item: dict) -> tuple[set[str], list[str]]:
    targets = {_norm(t) for t in item.get("acceptable_targets", [])}
    prefixes = [_norm(p) for p in item.get("acceptable_prefixes", [])]
    return targets, prefixes


def _matches(item: dict, result_names: list[str]) -> bool:
    targets, prefixes = _acceptable(item)
    if not targets and not prefixes:
        return True  # nonempty-only assertion
    for name in result_names:
        if name in targets or any(name.startswith(p) for p in prefixes):
            return True
    return False


@pytest.mark.parametrize("item", _GOLDEN, ids=[i["id"] for i in _GOLDEN])
def test_golden_query(catalog, item):
    results = tsc.search_catalog(catalog, item["query"], limit=5)
    names = [_norm(e.name) for e in results]

    if item["expect"] == "empty":
        assert results == [], (
            f"{item['id']} {item['query']!r}: expected empty result, got {names}"
        )
        return

    assert results, f"{item['id']} {item['query']!r}: expected non-empty result"
    if item.get("acceptable_targets") or item.get("acceptable_prefixes"):
        assert _matches(item, names), (
            f"{item['id']} {item['query']!r}: expected one of "
            f"{item.get('acceptable_targets')} / prefixes "
            f"{item.get('acceptable_prefixes')} in top-5, got {names}"
        )
