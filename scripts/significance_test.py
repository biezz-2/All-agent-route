#!/usr/bin/env python3
"""
A5 - Uji Signifikansi untuk Eval Dev (menggantikan klaim "5-fold CV").

Menjalankan search_catalog dari hermes_search_fix/ pada eval_dev_clean_100.json
(91 item, 47 sesi) untuk 6 tahap flag berurutan:

    baseline -> +relaxed_gate -> +name_weight -> +server_routing
             -> +consistent_stemming -> +empty_fallback

Metrik primer: hit@5 dengan label primary_strict (primary_target saja).
Metrik sekunder: MRR (reciprocal rank) dan hit@1 pada label yang sama.

Untuk setiap transisi berurutan (dan tiap tahap vs baseline) dilakukan:
  - Paired permutation test dua-sisi (sign-flip pada delta per-item, B=20000,
    seed tetap) -> p-value.
  - Paired bootstrap percentile 95% CI untuk mean delta (B=20000, seed tetap).
  - Untuk hit@5 biner: McNemar exact test pada pasangan discordant.

TIDAK menyentuh eval_test_clean_50.json. ~/.hermes hanya dibaca
(mcp_schema_cache.json). Output: reports/significance.md + JSON mentah di
benchmarks/sprint0/raw/significance_test.json.
"""

import json
import math
import os
import sys
from pathlib import Path

import numpy as np

REPO_ROOT = Path(__file__).resolve().parents[1]
if str(REPO_ROOT) not in sys.path:
    sys.path.insert(0, str(REPO_ROOT))
HERMES_SITE = "/home/biezz/.hermes/installs/f1de9c47eba11578/environments/2789ac99a97c44c086794f11a64bbba9/venv/lib/python3.14/site-packages"
if HERMES_SITE not in sys.path:
    sys.path.append(HERMES_SITE)

from hermes_search_fix.tools import tool_search_catalog as tsc  # noqa: E402

DEV_PATH = REPO_ROOT / "benchmarks/sprint0/eval_dev_clean_100.json"
TEST_PATH = REPO_ROOT / "benchmarks/sprint0/eval_test_clean_50.json"
REPORT_MD = REPO_ROOT / "reports/significance.md"
REPORT_JSON = REPO_ROOT / "benchmarks/sprint0/raw/significance_test.json"
CACHE_PATH = os.path.expanduser("~/.hermes/cache/mcp_schema_cache.json")
RAW_PAYLOAD_PATH = REPO_ROOT / "benchmarks/sprint0/raw/raw_request_payload.json"

EXPECTED_TEST_SHA256 = "046ffdbf82fb05a8d08969e072c1d622d5b753020f645ee29dca374cc044a26e"

SEED = 20261113
B_PERM = 20000
B_BOOT = 20000
ALPHA = 0.05

STAGES = [
    ("baseline", {
        "relaxed_gate": False, "name_weight": False, "server_routing": False,
        "consistent_stemming": False, "empty_fallback": False,
    }),
    ("+relaxed_gate", {
        "relaxed_gate": True, "name_weight": False, "server_routing": False,
        "consistent_stemming": False, "empty_fallback": False,
    }),
    ("+name_weight", {
        "relaxed_gate": True, "name_weight": True, "server_routing": False,
        "consistent_stemming": False, "empty_fallback": False,
    }),
    ("+server_routing", {
        "relaxed_gate": True, "name_weight": True, "server_routing": True,
        "consistent_stemming": False, "empty_fallback": False,
    }),
    ("+consistent_stemming", {
        "relaxed_gate": True, "name_weight": True, "server_routing": True,
        "consistent_stemming": True, "empty_fallback": False,
    }),
    ("+empty_fallback", {
        "relaxed_gate": True, "name_weight": True, "server_routing": True,
        "consistent_stemming": True, "empty_fallback": True,
    }),
]


def norm(name: str) -> str:
    return name.strip().replace("-", "_").lower()


def build_full_catalog() -> list[tsc.CatalogEntry]:
    """Replikasi build_full_catalog() dari day6_step3_shadow_replay.py,
    tetapi ROOT menunjuk worktree ini (bukan path absolut repo utama)."""
    seen = set()
    openai_tools = []
    if RAW_PAYLOAD_PATH.exists():
        d = json.load(open(RAW_PAYLOAD_PATH))
        for t in d.get("mcp_tools_active", []):
            if not t.get("name"):
                continue
            raw_name = t["name"]
            full_name = f"mcp__{t['server']}__{raw_name}" if not raw_name.startswith("mcp__") else raw_name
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
    if CACHE_PATH and os.path.exists(CACHE_PATH):
        cache = json.load(open(CACHE_PATH))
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
                    full_name = f"mcp__{srv_norm}__{tname}" if not tname.startswith("mcp__") else tname
                    key = norm(full_name)
                    if key not in seen:
                        seen.add(key)
                        openai_tools.append(
                            {
                                "type": "function",
                                "function": {
                                    "name": full_name,
                                    "description": t.get("description", "") or "",
                                    "parameters": t.get("parameters") or t.get("inputSchema") or {},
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


def per_item_metrics(catalog, items, flags):
    """Return dict: hit5 (0/1), hit1 (0/1), rr (float) per item, primary_strict."""
    hit5, hit1, rr = [], [], []
    for it in items:
        valid = norm(it["primary_target"])
        res = tsc.search_catalog(catalog, it["query"], limit=5, **flags)
        rank = None
        for i, r in enumerate(res, 1):
            if norm(r.name) == valid:
                rank = i
                break
        if rank is None:
            hit5.append(0); hit1.append(0); rr.append(0.0)
        else:
            hit5.append(1 if rank <= 5 else 0)
            hit1.append(1 if rank <= 1 else 0)
            rr.append(1.0 / rank)
    return {"hit5": np.array(hit5, dtype=float), "hit1": np.array(hit1, dtype=float), "rr": np.array(rr, dtype=float)}


def sign_flip_permutation_pvalue(delta: np.ndarray, rng: np.random.Generator, B: int) -> float:
    """Two-sided sign-flip permutation p-value for mean(delta) under H0: symmetric about 0."""
    obs = float(np.mean(delta))
    signs = rng.choice(np.array([-1.0, 1.0]), size=(B, delta.size))
    perm_stats = (delta[None, :] * signs).mean(axis=1)
    # two-sided: |perm| >= |obs|
    count = int(np.sum(np.abs(perm_stats) >= abs(obs) - 1e-12))
    return (count + 1) / (B + 1)


def bootstrap_ci(delta: np.ndarray, rng: np.random.Generator, B: int, alpha: float = 0.05) -> tuple[float, float]:
    n = delta.size
    idx = rng.integers(0, n, size=(B, n))
    means = delta[idx].mean(axis=1)
    lo = float(np.percentile(means, 100 * alpha / 2))
    hi = float(np.percentile(means, 100 * (1 - alpha / 2)))
    return lo, hi


def mcnemar_exact(b: int, c: int) -> float:
    """Exact two-sided McNemar p-value. b = improved-only, c = regressed-only."""
    n = b + c
    if n == 0:
        return 1.0
    k = min(b, c)
    tail = sum(math.comb(n, i) for i in range(0, k + 1)) / (2 ** n)
    return min(1.0, 2 * tail)


def compare(a: np.ndarray, b: np.ndarray, rng) -> dict:
    """Paired test of metric b vs a (delta = b - a)."""
    delta = b - a
    n = delta.size
    improved = int(np.sum(delta > 0))
    regressed = int(np.sum(delta < 0))
    p_perm = sign_flip_permutation_pvalue(delta, rng, B_PERM)
    ci_lo, ci_hi = bootstrap_ci(delta, rng, B_BOOT)
    out = {
        "n": int(n),
        "mean_a": round(float(np.mean(a)), 4),
        "mean_b": round(float(np.mean(b)), 4),
        "delta_pp": round(float(np.mean(delta)) * 100, 2),
        "delta_items": round(float(np.sum(delta)), 2),
        "improved": improved,
        "regressed": regressed,
        "unchanged": int(n - improved - regressed),
        "ci95_delta_pp": [round(ci_lo * 100, 2), round(ci_hi * 100, 2)],
        "perm_pvalue": round(p_perm, 5),
        "significant_p05": bool(p_perm < ALPHA),
    }
    if set(np.unique(delta)).issubset({-1.0, 0.0, 1.0}):
        out["mcnemar_exact_pvalue"] = float(f"{mcnemar_exact(improved, regressed):.6g}")
    return out


def verdict(p: float, delta_pp: float) -> str:
    if p >= ALPHA:
        return "noise (tidak signifikan)"
    return "signifikan (positif)" if delta_pp > 0 else "signifikan (negatif)"


def main():
    import hashlib
    test_sha = hashlib.sha256(TEST_PATH.read_bytes()).hexdigest()
    assert test_sha == EXPECTED_TEST_SHA256, f"Test SHA mismatch: {test_sha}"

    catalog = build_full_catalog()
    dev_items = json.load(open(DEV_PATH))["items"]
    n_items = len(dev_items)
    print(f"catalog={len(catalog)} entries, dev_items={n_items}", flush=True)

    stage_results = {}
    for name, flags in STAGES:
        stage_results[name] = per_item_metrics(catalog, dev_items, flags)
        m = stage_results[name]
        print(f"{name}: hit@5={m['hit5'].mean():.4f} hit@1={m['hit1'].mean():.4f} mrr={m['rr'].mean():.4f}", flush=True)

    rng = np.random.default_rng(SEED)

    # --- Transisi berurutan ---
    transitions = {}
    for i in range(1, len(STAGES)):
        prev_name, _ = STAGES[i - 1]
        cur_name, _ = STAGES[i]
        transitions[f"{prev_name} -> {cur_name}"] = {
            "hit5": compare(stage_results[prev_name]["hit5"], stage_results[cur_name]["hit5"], rng),
            "hit1": compare(stage_results[prev_name]["hit1"], stage_results[cur_name]["hit1"], rng),
            "mrr": compare(stage_results[prev_name]["rr"], stage_results[cur_name]["rr"], rng),
        }

    # --- Tiap tahap vs baseline ---
    vs_baseline = {}
    base = STAGES[0][0]
    for i in range(1, len(STAGES)):
        cur_name, _ = STAGES[i]
        vs_baseline[cur_name] = {
            "hit5": compare(stage_results[base]["hit5"], stage_results[cur_name]["hit5"], rng),
            "hit1": compare(stage_results[base]["hit1"], stage_results[cur_name]["hit1"], rng),
            "mrr": compare(stage_results[base]["rr"], stage_results[cur_name]["rr"], rng),
        }

    # --- Ringkasan stage-level hit@5 ---
    stage_summary = {
        name: {
            "hit5": round(float(stage_results[name]["hit5"].mean()), 4),
            "hit1": round(float(stage_results[name]["hit1"].mean()), 4),
            "mrr": round(float(stage_results[name]["rr"].mean()), 4),
        }
        for name, _ in STAGES
    }

    result = {
        "config": {
            "dev_items": n_items,
            "catalog_entries": len(catalog),
            "label_mode": "primary_strict",
            "metric_primary": "hit@5",
            "bootstrap_B": B_BOOT,
            "permutation_B": B_PERM,
            "seed": SEED,
            "alpha": ALPHA,
            "test_sha256_verified": True,
        },
        "stage_summary": stage_summary,
        "transitions": transitions,
        "vs_baseline": vs_baseline,
    }
    REPORT_JSON.parent.mkdir(parents=True, exist_ok=True)
    REPORT_JSON.write_text(json.dumps(result, indent=2))

    # --- Markdown report ---
    lines = []
    lines.append("# Significance Tests — Eval Dev (A5)\n")
    lines.append(
        f"Dataset: `benchmarks/sprint0/eval_dev_clean_100.json` ({n_items} item, label `primary_strict`). "
        f"`eval_test_clean_50.json` TIDAK disentuh (SHA256 terverifikasi). "
        f"Metode: paired sign-flip permutation test (B={B_PERM}) + paired bootstrap percentile 95% CI (B={B_BOOT}), "
        f"seed={SEED}; hit@5 juga diuji McNemar exact. Dengan n={n_items} dan std fold ~10pp, hanya delta "
        "yang cukup besar yang signifikan.\n"
    )
    lines.append("## Ringkasan hit@5 per tahap\n")
    lines.append("| Tahap | hit@1 | hit@5 | MRR |")
    lines.append("|---|---|---|---|")
    for name, _ in STAGES:
        s = stage_summary[name]
        lines.append(f"| {name} | {s['hit1']:.3f} | {s['hit5']:.3f} | {s['mrr']:.3f} |")
    lines.append("")

    def table(title, data, metric):
        lines.append(f"## {title} — {metric}\n")
        lines.append("| Perbandingan | mean_a | mean_b | Δ (pp) | CI95 Δ (pp) | improved | regressed | p (perm) | McNemar p | Kesimpulan |")
        lines.append("|---|---|---|---|---|---|---|---|---|---|")
        for key, blk in data.items():
            c = blk[metric.lower() if metric != "mrr" else "mrr"]
            mc = f"{c['mcnemar_exact_pvalue']:.4g}" if "mcnemar_exact_pvalue" in c else "—"
            lines.append(
                f"| {key} | {c['mean_a']:.3f} | {c['mean_b']:.3f} | {c['delta_pp']:+.2f} | "
                f"[{c['ci95_delta_pp'][0]:+.2f}, {c['ci95_delta_pp'][1]:+.2f}] | "
                f"{c['improved']} | {c['regressed']} | {c['perm_pvalue']:.4f} | {mc} | {verdict(c['perm_pvalue'], c['delta_pp'])} |"
            )
        lines.append("")

    table("Transisi berurutan (tiap flag baru)", transitions, "hit5")
    table("Transisi berurutan (tiap flag baru)", transitions, "mrr")
    table("Setiap tahap vs baseline", vs_baseline, "hit5")

    # Kesimpulan flag signifikan
    lines.append("## Kesimpulan\n")
    sig_pos, sig_neg = [], []
    for key, blk in transitions.items():
        c = blk["hit5"]
        if c["perm_pvalue"] < ALPHA:
            (sig_pos if c["delta_pp"] > 0 else sig_neg).append((key, c["delta_pp"], c["perm_pvalue"]))
    if sig_pos:
        lines.append("Flag/transisi yang **signifikan positif** (hit@5 naik, p<0.05):")
        for k, d, p in sig_pos:
            lines.append(f"- `{k}`: Δ={d:+.2f}pp, p={p:.4f}")
    else:
        lines.append("Tidak ada transisi yang signifikan positif pada hit@5 (p<0.05).")
    if sig_neg:
        lines.append("\nTransisi yang **signifikan negatif**:")
        for k, d, p in sig_neg:
            lines.append(f"- `{k}`: Δ={d:+.2f}pp, p={p:.4f}")
    lines.append(
        "\nCatatan: dengan n=91 dan std fold ~10pp, delta hit@5 di bawah ~±7–10pp umumnya tidak "
        "signifikan; CI bootstrap yang memuat 0 mengonfirmasi noise. Interpretasi '5-fold CV' pada "
        "laporan sebelumnya tidak didukung uji hipotesis apa pun.\n"
    )
    REPORT_MD.parent.mkdir(parents=True, exist_ok=True)
    REPORT_MD.write_text("\n".join(lines))
    print(f"wrote {REPORT_MD} and {REPORT_JSON}", flush=True)


if __name__ == "__main__":
    main()
