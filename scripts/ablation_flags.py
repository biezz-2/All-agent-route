#!/usr/bin/env python3
"""A6 — Flag ablation for ``consistent_stemming`` vs ``camel_split`` (dev-only).

Confound being measured: mechanism 4(c) was implemented as TWO always-on index-time pieces
(camelCase splitting inside ``_tokenize`` and ``_propagate_server_domain_tokens`` inside
``build_catalog``) plus ONE gated query-time piece (the gate-bearing fallback pass in
``search_catalog`` gated by ``consistent_stemming``). The Day-6 staged ablation therefore
could not turn 4(c) off: stage 3 vs stage 4 only toggled the fallback pass while the
tokenization mechanism stayed active in every stage.

This script rebuilds the catalog twice — ``camel_split=True`` (current behaviour) and
``camel_split=False`` (pre-4(c) tokenizer: no camelCase expansion, no server-domain token
propagation) — and re-runs the dev split (``benchmarks/sprint0/eval_dev_clean_100.json``,
91 items) under both, crossing with ``consistent_stemming`` on/off at stages 3/4/5.

Run with the hermes venv python (needs snowballstemmer):
    ~/.hermes/installs/f1de9c47eba11578/environments/2789ac99a97c44c086794f11a64bbba9/venv/bin/python \
        scripts/ablation_flags.py

Never touches eval_test_clean_50.json; ~/.hermes is read-only.
"""

import json
import os
import sys

WORKTREE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
if WORKTREE not in sys.path:
    sys.path.insert(0, WORKTREE)

from hermes_search_fix.tools import tool_search_catalog as tsc  # noqa: E402

RAW_PAYLOAD = os.path.join(WORKTREE, "benchmarks/sprint0/raw/raw_request_payload.json")
MCP_CACHE = os.path.expanduser("~/.hermes/cache/mcp_schema_cache.json")
DEV_JSON = os.path.join(WORKTREE, "benchmarks/sprint0/eval_dev_clean_100.json")
OUT_JSON = os.path.join(WORKTREE, "benchmarks/sprint0/raw/ablation_flags_report.json")


def norm(name: str) -> str:
    return name.strip().replace("-", "_").lower()


def collect_tool_defs() -> list[dict]:
    """Same corpus as benchmarks/sprint0/day6_step3_shadow_replay.build_full_catalog,
    but returning raw OpenAI tool-defs so build_catalog can be called per flag."""
    seen = set()
    defs = []

    def add(full_name: str, description: str, parameters: dict) -> None:
        key = norm(full_name)
        if key in seen:
            return
        seen.add(key)
        defs.append({"type": "function", "function": {
            "name": full_name, "description": description or "", "parameters": parameters or {}}})

    if os.path.exists(RAW_PAYLOAD):
        d = json.load(open(RAW_PAYLOAD))
        for t in d.get("mcp_tools_active", []):
            if not t.get("name"):
                continue
            raw_name = t["name"]
            full = f"mcp__{t['server']}__{raw_name}" if not raw_name.startswith("mcp__") else raw_name
            add(full, t.get("description", ""), t.get("inputSchema", {}))
    if os.path.exists(MCP_CACHE):
        cache = json.load(open(MCP_CACHE))
        servers = cache.get("servers", cache) if isinstance(cache, dict) else {}
        for srv_key, srv_data in servers.items():
            if not isinstance(srv_data, dict):
                continue
            srv_norm = srv_key.replace("-", "_")
            for arr_key in ("tools", "utility_tools"):
                for t in srv_data.get(arr_key, []):
                    tname = t.get("name", "")
                    if not tname:
                        continue
                    full = f"mcp__{srv_norm}__{tname}" if not tname.startswith("mcp__") else tname
                    add(full, t.get("description", ""), t.get("parameters") or t.get("inputSchema") or {})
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
        add(cname, cdesc, {})
    return defs


def eval_subset(catalog, corpus_stats, items, flags, label_mode):
    hits1 = hits3 = hits5 = 0
    rr = 0.0
    failures = []
    for it in items:
        if label_mode == "primary_strict":
            valid = {norm(it["primary_target"])}
        elif label_mode == "same_turn":
            valid = {norm(t) for t in it.get("same_turn_tools", [it["primary_target"]])}
        else:
            valid = {norm(t) for t in it.get("secondary_targets", it.get("target_tools", []))}
        res = tsc.search_catalog(catalog, it["query"], limit=5,
                                 corpus_stats=corpus_stats, **flags)
        rnames = [norm(r.name) for r in res]
        rank = next((i for i, rn in enumerate(rnames, 1) if rn in valid), None)
        if rank is not None:
            rr += 1.0 / rank
            hits1 += rank <= 1
            hits3 += rank <= 3
            hits5 += rank <= 5
        else:
            failures.append({"id": it["id"], "query": it["query"], "top5": rnames})
    n = max(len(items), 1)
    return {"n": len(items), "recall_at_1": round(hits1 / n, 4),
            "recall_at_3": round(hits3 / n, 4), "recall_at_5": round(hits5 / n, 4),
            "mrr": round(rr / n, 4), "hits_at_5": hits5, "failures_count": len(failures)}


def main() -> None:
    defs = collect_tool_defs()
    items = json.load(open(DEV_JSON))["items"]

    cat_split = tsc.build_catalog(defs, camel_split=True)
    cat_nosplit = tsc.build_catalog(defs, camel_split=False)
    stats = {"split": tsc._corpus_stats(cat_split), "nosplit": tsc._corpus_stats(cat_nosplit)}

    base = {"relaxed_gate": True, "name_weight": True, "server_routing": True}
    variants = {
        # What day6_step456 stage 3 actually measured: 4(b) on, consistent_stemming off —
        # but the 4(c) index tokenization was still active (the confound).
        "stage3_measured_confounded": (cat_split, stats["split"],
                                       {**base, "consistent_stemming": False, "empty_fallback": False,
                                        "camel_split": True}),
        # True pre-4(c) baseline: same flags, catalog without camel split / domain propagation.
        "stage3_true_baseline": (cat_nosplit, stats["nosplit"],
                                 {**base, "consistent_stemming": False, "empty_fallback": False,
                                  "camel_split": False}),
        # Stage 4 as measured before (fallback pass only toggled).
        "stage4_measured_confounded": (cat_split, stats["split"],
                                       {**base, "consistent_stemming": True, "empty_fallback": False,
                                        "camel_split": True}),
        # Stage 4 isolated: fallback pass WITHOUT the tokenization mechanism.
        "stage4_fallback_only": (cat_nosplit, stats["nosplit"],
                                 {**base, "consistent_stemming": True, "empty_fallback": False,
                                  "camel_split": False}),
        # Stage 5 (full day6) under both tokenizations.
        "stage5_full_camel_on": (cat_split, stats["split"],
                                 {**base, "consistent_stemming": True, "empty_fallback": True,
                                  "camel_split": True}),
        "stage5_full_camel_off": (cat_nosplit, stats["nosplit"],
                                  {**base, "consistent_stemming": True, "empty_fallback": True,
                                   "camel_split": False}),
    }

    out = {"dev_items": len(items), "catalog_size": len(cat_split), "variants": {}}
    for name, (cat, st, flags) in variants.items():
        out["variants"][name] = {
            "flags": flags,
            "metrics": {lm: eval_subset(cat, st, items, flags, lm)
                        for lm in ("primary_strict", "same_turn", "secondary_session")},
        }

    # Deltas for the report.
    def m(v, lm="same_turn", key="recall_at_5"):
        return out["variants"][v]["metrics"][lm][key]
    out["deltas"] = {
        "stage4_vs_stage3_measured_same_turn_R5": round(m("stage4_measured_confounded") - m("stage3_measured_confounded"), 4),
        "stage4_vs_stage3_measured_same_turn_MRR": round(
            out["variants"]["stage4_measured_confounded"]["metrics"]["same_turn"]["mrr"]
            - out["variants"]["stage3_measured_confounded"]["metrics"]["same_turn"]["mrr"], 4),
        "camel_split_effect_stage3_same_turn_R5": round(m("stage3_measured_confounded") - m("stage3_true_baseline"), 4),
        "camel_split_effect_stage3_same_turn_MRR": round(
            out["variants"]["stage3_measured_confounded"]["metrics"]["same_turn"]["mrr"]
            - out["variants"]["stage3_true_baseline"]["metrics"]["same_turn"]["mrr"], 4),
        "fallback_only_effect_no_camel_same_turn_R5": round(m("stage4_fallback_only") - m("stage3_true_baseline"), 4),
        "full_4c_effect_same_turn_R5": round(m("stage4_measured_confounded") - m("stage3_true_baseline"), 4),
        "full_4c_effect_same_turn_MRR": round(
            out["variants"]["stage4_measured_confounded"]["metrics"]["same_turn"]["mrr"]
            - out["variants"]["stage3_true_baseline"]["metrics"]["same_turn"]["mrr"], 4),
    }

    os.makedirs(os.path.dirname(OUT_JSON), exist_ok=True)
    json.dump(out, open(OUT_JSON, "w"), indent=2)
    print(json.dumps({"dev_items": out["dev_items"], "catalog_size": out["catalog_size"],
                      "deltas": out["deltas"]}, indent=2))
    for name, v in out["variants"].items():
        for lm, mm in v["metrics"].items():
            print(f"{name:32s} {lm:18s} R@5={mm['recall_at_5']:.4f} MRR={mm['mrr']:.4f} "
                  f"R@1={mm['recall_at_1']:.4f} fails={mm['failures_count']}")
    print(f"\nwrote {OUT_JSON}")


if __name__ == "__main__":
    main()
