#!/usr/bin/env python3
"""
A4 - Dev-only retrieval metrics with cluster bootstrap CI.

Computes Recall@1/3/5 + MRR for the tool-search catalog on the dev sets
(benchmarks/sprint0/eval_dev_clean_100.json, 91 items / 47 sessions, and
eval_dev_clean_44.json, 44 items / 28 sessions, plus their disjoint union)
comparing:

  * baseline : all Day-6 flags False (unmodified BM25 behaviour)
  * full     : relaxed_gate + name_weight + server_routing + consistent_stemming
               + empty_fallback = True (full Day-6 patch)

Uncertainty: cluster bootstrap over session_id (1000 resamples, seed=42),
percentile 95% CI.  Search results are computed once per (dataset, stage);
per-item reciprocal-rank / hit contributions are then aggregated under each
bootstrap resample, so the bootstrap itself needs no further searches.

eval_test_clean_50.json is NEVER read.

The catalog is built exactly like benchmarks/sprint0/day6_step3_shadow_replay.py
::build_full_catalog (raw_request_payload.json + ~/.hermes/cache/mcp_schema_cache.json
+ 7 core tools).  It is replicated here instead of imported because that module
hardcodes sys.path to the main checkout, which would shadow this worktree's
hermes_search_fix package.

Outputs:
  reports/dev_dedup_metrics.md              human-readable report
  benchmarks/sprint0/raw/dev_dedup_metrics.json   machine-readable metrics
"""

from __future__ import annotations

import json
import os
import random
import statistics
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))
HERMES_SITE = (
    "/home/biezz/.hermes/installs/f1de9c47eba11578/environments/"
    "2789ac99a97c44c086794f11a64bbba9/venv/lib/python3.14/site-packages"
)
if HERMES_SITE not in sys.path:
    sys.path.append(HERMES_SITE)

from hermes_search_fix.tools import tool_search_catalog as tsc  # noqa: E402

CACHE_PATH = os.path.expanduser("~/.hermes/cache/mcp_schema_cache.json")
RAW_PAYLOAD_PATH = ROOT / "benchmarks/sprint0/raw/raw_request_payload.json"
DEV_DIR = ROOT / "benchmarks/sprint0"
RAW_OUT = DEV_DIR / "raw/dev_dedup_metrics.json"
REPORT_MD = ROOT / "reports/dev_dedup_metrics.md"

N_BOOTSTRAP = 1000
BOOT_SEED = 42

BASELINE_FLAGS = {
    "relaxed_gate": False,
    "name_weight": False,
    "server_routing": False,
    "consistent_stemming": False,
    "empty_fallback": False,
}
FULL_FLAGS = {
    "relaxed_gate": True,
    "name_weight": True,
    "server_routing": True,
    "consistent_stemming": True,
    "empty_fallback": True,
}
STAGES = {"baseline": BASELINE_FLAGS, "full_day6_patch": FULL_FLAGS}
LABEL_MODES = ("same_turn", "primary_strict")


def norm(name: str) -> str:
    return name.strip().replace("-", "_").lower()


def build_full_catalog() -> list[tsc.CatalogEntry]:
    """Replica of day6_step3_shadow_replay.build_full_catalog with worktree paths."""
    seen = set()
    openai_tools = []
    if RAW_PAYLOAD_PATH.exists():
        d = json.loads(RAW_PAYLOAD_PATH.read_text())
        for t in d.get("mcp_tools_active", []):
            if not t.get("name"):
                continue
            raw_name = t["name"]
            full_name = (
                f"mcp__{t['server']}__{raw_name}"
                if not raw_name.startswith("mcp__")
                else raw_name
            )
            key = norm(full_name)
            if key not in seen:
                seen.add(key)
                openai_tools.append(
                    {
                        "type": "function",
                        "function": {
                            "name": full_name,
                            "description": t.get("description", "") or "",
                            "parameters": t.get("inputSchema", {}) or {},
                        },
                    }
                )
    if os.path.exists(CACHE_PATH):
        cache = json.loads(Path(CACHE_PATH).read_text())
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
                    full_name = (
                        f"mcp__{srv_norm}__{tname}"
                        if not tname.startswith("mcp__")
                        else tname
                    )
                    key = norm(full_name)
                    if key not in seen:
                        seen.add(key)
                        openai_tools.append(
                            {
                                "type": "function",
                                "function": {
                                    "name": full_name,
                                    "description": t.get("description", "") or "",
                                    "parameters": t.get("parameters")
                                    or t.get("inputSchema")
                                    or {},
                                },
                            }
                        )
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
        if norm(cname) not in seen:
            seen.add(norm(cname))
            openai_tools.append(
                {
                    "type": "function",
                    "function": {"name": cname, "description": cdesc, "parameters": {}},
                }
            )
    return tsc.build_catalog(openai_tools)


def _first(*vals):
    for v in vals:
        if v:
            return v
    return None


def valid_set_for(it: dict, label_mode: str) -> set[str]:
    """Accepts both eval schemas: clean_100 (primary_target/same_turn_tools/
    secondary_targets) and clean_44 (target_tools/session_after_tools only)."""
    if label_mode == "primary_strict":
        pt = _first(it.get("primary_target"),
                    (it.get("target_tools") or [None])[0])
        return {norm(pt)} if pt else set()
    if label_mode == "same_turn":
        tools = _first(it.get("same_turn_tools"), it.get("target_tools"),
                       it.get("session_after_tools"))
        if tools:
            return {norm(t) for t in tools}
        pt = it.get("primary_target")
        return {norm(pt)} if pt else set()
    return {norm(t) for t in _first(it.get("secondary_targets"),
                                    it.get("target_tools"), [])}


def item_contributions(catalog, items, flags, label_mode, corpus_stats):
    """Per-item (rr, hit1, hit3, hit5) for one label mode; searches run once."""
    out = []
    for it in items:
        valid = valid_set_for(it, label_mode)
        res = tsc.search_catalog(
            catalog, it["query"], limit=5, corpus_stats=corpus_stats, **flags
        )
        rank = None
        for r, entry in enumerate(res, 1):
            if norm(entry.name) in valid:
                rank = r
                break
        out.append((
            1.0 / rank if rank else 0.0,
            1.0 if rank == 1 else 0.0,
            1.0 if rank is not None and rank <= 3 else 0.0,
            1.0 if rank is not None and rank <= 5 else 0.0,
        ))
    return out


def aggregate(contribs):
    n = max(len(contribs), 1)
    return {
        "n": len(contribs),
        "recall_at_1": sum(c[1] for c in contribs) / n,
        "recall_at_3": sum(c[2] for c in contribs) / n,
        "recall_at_5": sum(c[3] for c in contribs) / n,
        "mrr": sum(c[0] for c in contribs) / n,
    }


def cluster_bootstrap_ci(contribs_by_item, item_sessions, n_boot=N_BOOTSTRAP,
                         seed=BOOT_SEED):
    """Resample session clusters with replacement; percentile 95% CI per metric.

    contribs_by_item: list of per-item contribution tuples (aligned with items).
    item_sessions:   list of session_id per item (aligned).
    """
    sess_to_idx = defaultdict(list)
    for i, s in enumerate(item_sessions):
        sess_to_idx[s].append(i)
    sessions = sorted(sess_to_idx)
    rng = random.Random(seed)
    keys = ("recall_at_1", "recall_at_3", "recall_at_5", "mrr")
    col = {"recall_at_1": 1, "recall_at_3": 2, "recall_at_5": 3, "mrr": 0}
    samples = {k: [] for k in keys}
    for _ in range(n_boot):
        picked = [rng.choice(sessions) for _ in sessions]
        idxs = [i for s in picked for i in sess_to_idx[s]]
        n = len(idxs)
        sums = [0.0] * 4
        for i in idxs:
            c = contribs_by_item[i]
            sums[0] += c[0]
            sums[1] += c[1]
            sums[2] += c[2]
            sums[3] += c[3]
        for k in keys:
            samples[k].append(sums[col[k]] / n)
    ci = {}
    for k in keys:
        vals = sorted(samples[k])
        ci[k] = {
            "mean": statistics.mean(vals),
            "p2_5": vals[int(0.025 * (len(vals) - 1))],
            "p97_5": vals[int(0.975 * (len(vals) - 1))],
        }
    return ci


def load_items(path: Path):
    d = json.loads(path.read_text())
    items = d["items"] if isinstance(d, dict) else d
    n_sess = d.get("session_count") if isinstance(d, dict) else None
    if n_sess is None:
        n_sess = len({it["session_id"] for it in items})
    return items, n_sess


def main():
    files = [
        ("eval_dev_clean_100", DEV_DIR / "eval_dev_clean_100.json"),
        ("eval_dev_clean_44", DEV_DIR / "eval_dev_clean_44.json"),
    ]
    loaded = {name: load_items(p) for name, p in files if p.exists()}
    all_items = [it for items, _ in loaded.values() for it in items]
    all_sess = {it["session_id"] for it in all_items}
    datasets = dict(loaded)
    datasets["dev_combined"] = (all_items, len(all_sess))

    catalog = build_full_catalog()
    corpus_stats = tsc._corpus_stats(catalog)
    print(
        f"catalog entries: {len(catalog)}; raw payload: "
        f"{'present' if RAW_PAYLOAD_PATH.exists() else 'MISSING'}; "
        f"schema cache: {'present' if os.path.exists(CACHE_PATH) else 'MISSING'}",
        file=sys.stderr,
    )

    results = {
        "catalog_size": len(catalog),
        "n_bootstrap": N_BOOTSTRAP,
        "boot_seed": BOOT_SEED,
        "bootstrap_unit": "session_id cluster (items resampled with their session)",
        "ci_method": "percentile 95% over bootstrap distribution",
        "datasets": {},
    }
    for ds_name, (items, n_sess) in datasets.items():
        ds_res = {"n_items": len(items), "n_sessions": n_sess, "stages": {}}
        item_sessions = [it["session_id"] for it in items]
        for stage_name, flags in STAGES.items():
            stage_res = {}
            for label_mode in LABEL_MODES:
                contribs = item_contributions(
                    catalog, items, flags, label_mode, corpus_stats
                )
                point = aggregate(contribs)
                ci = cluster_bootstrap_ci(contribs, item_sessions)
                stage_res[label_mode] = {
                    "point": {k: round(v, 4) for k, v in point.items()},
                    "ci95_cluster_bootstrap": {
                        k: {kk: round(vv, 4) for kk, vv in v.items()}
                        for k, v in ci.items()
                    },
                }
            ds_res["stages"][stage_name] = stage_res
            print(f"done: {ds_name} / {stage_name}", file=sys.stderr)
        results["datasets"][ds_name] = ds_res

    RAW_OUT.parent.mkdir(parents=True, exist_ok=True)
    RAW_OUT.write_text(json.dumps(results, indent=2))
    write_report(results)
    print(f"wrote {RAW_OUT} and {REPORT_MD}", file=sys.stderr)


def fmt_ci(ci):
    return f"[{ci['p2_5']:.3f}, {ci['p97_5']:.3f}]"


def write_report(results):
    lines = [
        "# A4 — Dev-only tool-search metrics (cluster bootstrap CI)",
        "",
        f"- Catalog entries: **{results['catalog_size']}** "
        "(built like `day6_step3_shadow_replay.build_full_catalog`: "
        "`raw_request_payload.json` + `~/.hermes/cache/mcp_schema_cache.json` + 7 core tools)",
        f"- Bootstrap: **{results['n_bootstrap']}** resamples clustered by `session_id`, "
        f"seed={results['boot_seed']}, percentile 95% CI",
        "- Flags — baseline: all False; full Day-6 patch: "
        "relaxed_gate+name_weight+server_routing+consistent_stemming+empty_fallback=True",
        "- `eval_test_clean_50.json` was NOT read.",
        "- `data/eval_dev_dedup.json` (A3) was not present at run time; used "
        "`eval_dev_clean_100.json` (91 items / 47 sessions) and "
        "`eval_dev_clean_44.json` (44 items / 28 sessions, disjoint ids).",
        "- Schema note: `eval_dev_clean_44.json` has only `target_tools`/"
        "`session_after_tools` (no `primary_target`/`same_turn_tools`); there "
        "`same_turn` maps to `target_tools` and `primary_strict` approximates "
        "the primary target as `target_tools[0]` — treat its primary_strict "
        "row as indicative only.",
        "",
        "Cell format: point estimate (95% CI). R@k = Recall@k, MRR = mean reciprocal rank.",
        "",
    ]
    for ds_name, ds in results["datasets"].items():
        lines += [
            f"## {ds_name} — {ds['n_items']} items / {ds['n_sessions']} sessions",
            "",
            "| stage | label | R@1 | R@3 | R@5 | MRR |",
            "|---|---|---|---|---|---|",
        ]
        for stage_name, stage in ds["stages"].items():
            for label_mode in LABEL_MODES:
                p = stage[label_mode]["point"]
                ci = stage[label_mode]["ci95_cluster_bootstrap"]
                lines.append(
                    f"| {stage_name} | {label_mode} | "
                    f"{p['recall_at_1']:.3f} ({fmt_ci(ci['recall_at_1'])}) | "
                    f"{p['recall_at_3']:.3f} ({fmt_ci(ci['recall_at_3'])}) | "
                    f"{p['recall_at_5']:.3f} ({fmt_ci(ci['recall_at_5'])}) | "
                    f"{p['mrr']:.3f} ({fmt_ci(ci['mrr'])}) |"
                )
        lines.append("")
    REPORT_MD.write_text("\n".join(lines))


if __name__ == "__main__":
    main()
