"""Honest tool-search metrics: tag and separately count ``empty_fallback`` hits.

Mechanism 4d (``empty_fallback``, on by default in ``ToolSearchConfig``) makes
:func:`tools.tool_search_catalog.search_catalog` return meta-discovery stubs —
``composio_search_tools`` and friends via ``_empty_fallback_entries``
(``tool_search_catalog.py:311-332``, invoked at ``:444-447``) plus the always-present
``available_server_groups`` payload — whenever lexical retrieval admits *nothing*
and the query carries an out-of-vocabulary term.  Those hits are **by
construction**: they do not measure retrieval quality, they mask the true empty
rate, and any recall number that counts them is inflated.

This module re-runs every query a second time with ``empty_fallback=False`` and
tags results that exist *only* because of the fallback.  Fallback-tagged hits are
reported separately and, in the "honest" columns, counted as misses.

Public API::

    outcome = search_tagged(catalog, query, flags=FULL_DAY6_FLAGS)
    outcome.used_fallback        # True -> prod result is entirely fallback stubs
    report  = evaluate(catalog, items, flags)   # per-label-mode honest metrics

CLI (dev set only — never point ``--dev`` at a test split)::

    python -m hermes_search_fix.metrics \
        --dev benchmarks/sprint0/eval_dev_clean_100.json \
        --out reports/B4_metrics.md
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Iterable, Optional

# Repo root = parent of the hermes_search_fix package directory.
REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))

# Fallback stubs are exactly the suffixes preferred by _empty_fallback_entries.
# Kept as data so reports can name what a fallback hit actually returned.
FALLBACK_TOOL_SUFFIXES = (
    "composio_search_tools",
    "composio_get_tool_schemas",
    "composio_multi_execute_tool",
    "composio_manage_connections",
    "search_tools",
    "list_tools",
)

# Ablation stages mirroring benchmarks/sprint0/day6_step456_eval_listing_turn1.py.
# Only the final stage enables empty_fallback; comparing stage 4 (honest, no
# fallback) against stage 5 measured-vs-honest isolates the 4d inflation.
STAGES: dict[str, dict[str, bool]] = {
    "0_baseline_unmodified": {
        "relaxed_gate": False, "name_weight": False, "server_routing": False,
        "consistent_stemming": False, "empty_fallback": False,
    },
    "1_day5_relaxed_gate_only": {
        "relaxed_gate": True, "name_weight": False, "server_routing": False,
        "consistent_stemming": False, "empty_fallback": False,
    },
    "2_plus_4a_name_weight": {
        "relaxed_gate": True, "name_weight": True, "server_routing": False,
        "consistent_stemming": False, "empty_fallback": False,
    },
    "3_plus_4b_server_routing": {
        "relaxed_gate": True, "name_weight": True, "server_routing": True,
        "consistent_stemming": False, "empty_fallback": False,
    },
    "4_plus_4c_consistent_stemming": {
        "relaxed_gate": True, "name_weight": True, "server_routing": True,
        "consistent_stemming": True, "empty_fallback": False,
    },
    "5_plus_4d_empty_fallback_full_day6": {
        "relaxed_gate": True, "name_weight": True, "server_routing": True,
        "consistent_stemming": True, "empty_fallback": True,
    },
}
FULL_DAY6_FLAGS = STAGES["5_plus_4d_empty_fallback_full_day6"]

LABEL_MODES = ("primary_strict", "same_turn", "secondary_session")


def _catalog_module():
    """Lazy import so this module loads in environments without snowballstemmer."""
    from hermes_search_fix.tools import tool_search_catalog
    return tool_search_catalog


def norm(name: str) -> str:
    return name.strip().replace("-", "_").lower()


@dataclass
class QueryOutcome:
    """One query searched twice: production flags vs the same flags minus fallback."""

    query: str
    names: list[str] = field(default_factory=list)          # prod result (fallback allowed)
    names_no_fallback: list[str] = field(default_factory=list)
    used_fallback: bool = False        # non-empty ONLY because of empty_fallback
    empty: bool = False                # prod returned nothing at all
    empty_no_fallback: bool = False    # honest run returned nothing


def search_tagged(catalog: Any, query: str, *, limit: int = 5,
                  flags: Optional[dict[str, Any]] = None) -> QueryOutcome:
    """Run ``search_catalog`` with the given flags and again with
    ``empty_fallback=False``; tag the query as a fallback hit when the honest run
    is empty but the production run is not.

    ``flags`` may itself contain ``empty_fallback`` — it is honoured for the
    production leg and always forced off for the honest leg.
    """
    tsc = _catalog_module()
    flags = dict(flags or {})
    prod_fallback = bool(flags.pop("empty_fallback", True))
    prod = tsc.search_catalog(catalog, query, limit=limit,
                              empty_fallback=prod_fallback, **flags)
    honest = tsc.search_catalog(catalog, query, limit=limit,
                                empty_fallback=False, **flags)
    names = [e.name for e in prod]
    names_no_fb = [e.name for e in honest]
    return QueryOutcome(
        query=query,
        names=names,
        names_no_fallback=names_no_fb,
        used_fallback=bool(names) and not names_no_fb,
        empty=not names,
        empty_no_fallback=not names_no_fb,
    )


def _valid_set(item: dict[str, Any], label_mode: str) -> set[str]:
    if label_mode == "primary_strict":
        return {norm(item["primary_target"])}
    if label_mode == "same_turn":
        return {norm(t) for t in item.get("same_turn_tools", [item["primary_target"]])}
    return {norm(t) for t in item.get("secondary_targets", item.get("target_tools", []))}


def _hit_rank(names: list[str], valid: set[str]) -> Optional[int]:
    normed = [norm(n) for n in names]
    for rank, name in enumerate(normed, 1):
        if name in valid:
            return rank
    return None


def evaluate(catalog: Any, items: Iterable[dict[str, Any]],
             flags: Optional[dict[str, Any]] = None, *, limit: int = 5) -> dict[str, Any]:
    """Evaluate dev ``items`` under ``flags``: per label mode, metrics as measured
    (fallback hits counted) AND honest (fallback-dependent hits counted as misses),
    plus the list of items whose hit exists only via ``empty_fallback``.

    Also reports the query-level empty rate with and without the fallback — the
    number the fallback was inflating.
    """
    items = list(items)
    outcomes = {id(it): search_tagged(catalog, it["query"], limit=limit, flags=flags)
                for it in items}

    modes: dict[str, Any] = {}
    for mode in LABEL_MODES:
        measured = {"h1": 0, "h3": 0, "h5": 0, "rr": 0.0}
        honest = {"h1": 0, "h3": 0, "h5": 0, "rr": 0.0}
        fallback_hits: list[dict[str, Any]] = []
        for it in items:
            oc = outcomes[id(it)]
            valid = _valid_set(it, mode)
            rank_m = _hit_rank(oc.names, valid)
            rank_h = _hit_rank(oc.names_no_fallback, valid)
            for acc, rank in ((measured, rank_m), (honest, rank_h)):
                if rank is None:
                    continue
                acc["rr"] += 1.0 / rank
                if rank <= 1:
                    acc["h1"] += 1
                if rank <= 3:
                    acc["h3"] += 1
                if rank <= 5:
                    acc["h5"] += 1
            if rank_m is not None and rank_h is None:
                fallback_hits.append({
                    "id": it.get("id"), "session_id": it.get("session_id"),
                    "query": it["query"], "label_mode": mode,
                    "measured_rank": rank_m,
                    "fallback_names": oc.names,
                    "honest_names": oc.names_no_fallback,
                    "primary_target": it.get("primary_target"),
                })
        n = max(len(items), 1)

        def _m(acc: dict[str, int]) -> dict[str, Any]:
            return {
                "recall_at_1": round(acc["h1"] / n, 4),
                "recall_at_3": round(acc["h3"] / n, 4),
                "recall_at_5": round(acc["h5"] / n, 4),
                "mrr": round(acc["rr"] / n, 4),
            }

        modes[mode] = {
            "n": len(items),
            "as_measured": _m(measured),
            "honest_no_fallback_hits": _m(honest),
            "fallback_hit_count": len(fallback_hits),
            "fallback_hit_rate": round(len(fallback_hits) / n, 4),
            "fallback_hits": fallback_hits,
        }

    n = max(len(items), 1)
    empty_prod = sum(1 for oc in outcomes.values() if oc.empty)
    empty_honest = sum(1 for oc in outcomes.values() if oc.empty_no_fallback)
    fallback_queries = sum(1 for oc in outcomes.values() if oc.used_fallback)
    return {
        "n_items": len(items),
        "limit": limit,
        "flags": dict(flags or {}),
        "label_modes": modes,
        "empty_rate": {
            "as_measured_pct": round(empty_prod * 100.0 / n, 2),
            "honest_no_fallback_pct": round(empty_honest * 100.0 / n, 2),
            "empty_count_as_measured": empty_prod,
            "empty_count_honest": empty_honest,
            "queries_non_empty_only_via_fallback": fallback_queries,
        },
    }


# --------------------------------------------------------------------------
# Catalog + dev-set loading for the CLI
# --------------------------------------------------------------------------

def _ensure_site_packages() -> None:
    """Append hermes venv site-packages dirs (snowballstemmer etc.) if import fails."""
    try:
        import snowballstemmer  # noqa: F401
        return
    except ImportError:
        pass
    root = Path.home() / ".hermes" / "installs"
    if not root.exists():
        return
    for sp in root.glob("*/environments/*/venv/lib/python*/site-packages"):
        if str(sp) not in sys.path:
            sys.path.append(str(sp))


def _norm(name: str) -> str:
    return name.strip().replace("-", "_").lower()


def build_eval_catalog(payload_path: Optional[str] = None,
                       cache_path: Optional[str] = None) -> list[Any]:
    """Rebuild the full deferred-tool catalog exactly as the sprint-0 harness does
    (``benchmarks/sprint0/day6_step3_shadow_replay.py::build_full_catalog``):
    ``mcp_tools_active`` from the captured request payload + every server tool in
    ``~/.hermes/cache/mcp_schema_cache.json`` + the seven curated core defs.

    ``payload_path`` defaults to this worktree's copy, then the main checkout's.
    Read-only: only JSON files are opened.
    """
    _ensure_site_packages()
    tsc = _catalog_module()

    if payload_path is None:
        for cand in (
            REPO_ROOT / "benchmarks" / "sprint0" / "raw" / "raw_request_payload.json",
            Path("/home/biezz/Documents/Project/coding/All-Agent-Route")
            / "benchmarks" / "sprint0" / "raw" / "raw_request_payload.json",
        ):
            if cand.exists():
                payload_path = str(cand)
                break
    if cache_path is None:
        cache_path = os.path.expanduser("~/.hermes/cache/mcp_schema_cache.json")

    seen: set[str] = set()
    openai_tools: list[dict[str, Any]] = []

    def _add(full_name: str, description: str, parameters: Any) -> None:
        key = _norm(full_name)
        if key in seen:
            return
        seen.add(key)
        openai_tools.append({
            "type": "function",
            "function": {
                "name": full_name,
                "description": description or "",
                "parameters": parameters or {},
            },
        })

    if payload_path and os.path.exists(payload_path):
        with open(payload_path) as fh:
            data = json.load(fh)
        for t in data.get("mcp_tools_active", []):
            if not t.get("name"):
                continue
            raw_name = t["name"]
            full_name = (f"mcp__{t['server']}__{raw_name}"
                         if not raw_name.startswith("mcp__") else raw_name)
            _add(full_name, t.get("description", ""), t.get("inputSchema", {}))

    if os.path.exists(cache_path):
        with open(cache_path) as fh:
            cache = json.load(fh)
        servers_dict = cache.get("servers", cache) if isinstance(cache, dict) else {}
        for srv_key, srv_data in servers_dict.items():
            if not isinstance(srv_data, dict):
                continue
            srv_norm = srv_key.replace("-", "_")
            for arr_key in ("tools", "utility_tools"):
                for t in srv_data.get(arr_key, []):
                    tname = t.get("name", "")
                    if not tname:
                        continue
                    full_name = (f"mcp__{srv_norm}__{tname}"
                                 if not tname.startswith("mcp__") else tname)
                    _add(full_name, t.get("description", ""),
                         t.get("parameters") or t.get("inputSchema") or {})

    core_defs = [
        ("cronjob_manage", "Create, list, update, pause, resume, or delete scheduled cronjobs and recurring background tasks."),
        ("process_manage", "Manage background processes, poll status, read stdout/stderr logs, send input, or kill a running process."),
        ("browser_wait", "Wait for browser page conditions, selector visibility, or network idle state."),
        ("mixture_of_agents", "Run multi-model ensemble reasoning across multiple frontier LLMs and synthesize responses."),
        ("tts_speak", "Convert text to speech audio using configured voice synthesis provider."),
        ("vision_analyze", "Analyze images, screenshots, or visual documents using multimodal vision models."),
        ("session_search", "Search past conversation sessions and historical messages in state.db using FTS5."),
    ]
    for cname, cdesc in core_defs:
        _add(cname, cdesc, {})

    return tsc.build_catalog(openai_tools)


def load_dev_items(path: str) -> list[dict[str, Any]]:
    with open(path) as fh:
        data = json.load(fh)
    items = data.get("items", data if isinstance(data, list) else [])
    if not items:
        raise SystemExit(f"no items found in {path}")
    return items


# --------------------------------------------------------------------------
# Report rendering
# --------------------------------------------------------------------------

def _pct(x: float) -> str:
    return f"{x * 100:.2f}%"


def render_markdown(results_by_stage: dict[str, dict[str, Any]],
                    meta: dict[str, Any]) -> str:
    """Markdown report: honest vs as-measured metrics per stage/label mode."""
    lines: list[str] = []
    a = lines.append
    a("# B4 — Honest tool-search metrics (empty_fallback tagged as by-construction)")
    a("")
    a("## What is being corrected")
    a("")
    a("`search_catalog(..., empty_fallback=True)` — the production default "
      "(`ToolSearchConfig.empty_fallback`, Mechanism 4d) — returns meta-discovery "
      "stubs (`composio_search_tools`, `composio_get_tool_schemas`, "
      "`composio_multi_execute_tool`, `composio_manage_connections`, `search_tools`, "
      "`list_tools`) whenever lexical retrieval admits **zero** documents and the "
      "query contains an out-of-vocabulary term "
      "(`hermes_search_fix/tools/tool_search_catalog.py:444-447`, stubs built by "
      "`_empty_fallback_entries` at `:311-332`). Because the fallback fires only on "
      "an empty result set, every hit it produces is **by construction**: it does "
      "not measure retrieval quality and it hides the true empty rate.")
    a("")
    a("Method: every dev query is run twice — once with the stage flags as-is "
      "(as measured) and once with `empty_fallback=False` (honest). A dev item whose "
      "label hit exists only in the fallback run is tagged `fallback_hit` and "
      "counted as a **miss** in the honest columns; it is also listed by id.")
    a("")
    a(f"- Dev set: `{meta['dev_path']}` — {meta['n_items']} items / "
      f"{meta['n_sessions']} sessions (dev split only; test set untouched).")
    a(f"- Catalog: {meta['catalog_size']} entries "
      f"(raw_request_payload + mcp_schema_cache + 7 core defs).")
    a(f"- Limit per query: {meta['limit']}.")
    a("")

    for stage_name, res in results_by_stage.items():
        a(f"## Stage: `{stage_name}`")
        a("")
        er = res["empty_rate"]
        a(f"Empty rate (item queries): **{er['as_measured_pct']}%** as measured vs "
          f"**{er['honest_no_fallback_pct']}%** honest "
          f"({er['empty_count_as_measured']}/{res['n_items']} vs "
          f"{er['empty_count_honest']}/{res['n_items']} empty; "
          f"{er['queries_non_empty_only_via_fallback']} queries non-empty only via fallback).")
        a("")
        for mode in LABEL_MODES:
            m = res["label_modes"][mode]
            a(f"### Label mode: `{mode}` (n={m['n']})")
            a("")
            a("| metric | as measured (fallback hits counted) | honest (fallback hits = miss) |")
            a("|---|---|---|")
            for key in ("recall_at_1", "recall_at_3", "recall_at_5", "mrr"):
                a(f"| {key} | {_pct(m['as_measured'][key]) if key.startswith('recall') else m['as_measured'][key]:>6} | "
                  f"{_pct(m['honest_no_fallback_hits'][key]) if key.startswith('recall') else m['honest_no_fallback_hits'][key]:>6} |")
            a("")
            a(f"Fallback-dependent hits: **{m['fallback_hit_count']}** "
              f"({_pct(m['fallback_hit_rate'])} of items).")
            a("")
            if m["fallback_hits"]:
                a("| item | query | measured rank | fallback names returned |")
                a("|---|---|---|---|")
                for fh in m["fallback_hits"]:
                    names = ", ".join(fh["fallback_names"]) or "—"
                    a(f"| `{fh['id']}` | {fh['query']!r} | {fh['measured_rank']} | {names} |")
                a("")
    return "\n".join(lines) + "\n"


def main(argv: Optional[list[str]] = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--dev", default=str(REPO_ROOT / "benchmarks" / "sprint0" / "eval_dev_clean_100.json"),
                    help="dev eval JSON (dev split ONLY)")
    ap.add_argument("--out", default=None, help="optional markdown report path")
    ap.add_argument("--stage", default=None, choices=list(STAGES) + ["all"],
                    help="evaluate one stage or all (default: all)")
    ap.add_argument("--json-out", default=None, help="optional raw JSON dump path")
    args = ap.parse_args(argv)

    if "test" in Path(args.dev).name:
        raise SystemExit(f"refusing to evaluate a test split: {args.dev}")

    _ensure_site_packages()
    catalog = build_eval_catalog()
    items = load_dev_items(args.dev)
    dev_data = json.load(open(args.dev))

    stages = STAGES if args.stage in (None, "all") else {args.stage: STAGES[args.stage]}
    results = {name: evaluate(catalog, items, flags) for name, flags in stages.items()}

    meta = {
        "dev_path": args.dev,
        "n_items": len(items),
        "n_sessions": dev_data.get("session_count", len({it.get("session_id") for it in items})),
        "catalog_size": len(catalog),
        "limit": 5,
    }
    report = render_markdown(results, meta)
    sys.stdout.write(report)

    if args.out:
        Path(args.out).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out).write_text(report)
        print(f"\n[written] {args.out}", file=sys.stderr)
    if args.json_out:
        Path(args.json_out).write_text(json.dumps(
            {"meta": meta, "results": results}, indent=2, ensure_ascii=False))
        print(f"[written] {args.json_out}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
