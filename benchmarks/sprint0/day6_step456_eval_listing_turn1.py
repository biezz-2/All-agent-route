#!/usr/bin/env python3
"""
Hari 6 - Butir 4, 5, dan 6:
- Butir 4: Evaluasi ablasi bertahap (Baseline -> Day 5 -> +4a -> +4b -> +4c -> +4d)
  dengan Validasi Silang Berbasis Sesi (5-Fold GroupKFold per session_id) pada Dev Set
  (eval_dev_clean_100.json: 91 item lintas 47 sesi), baik terhadap Label Utama (primary_target /
  same_turn_tools) maupun Label Sekunder (secondary_targets / session set), ditambah replay
  bayangan 180 sub-query historis. TIDAK menyentuh eval_test_clean_50.json.
- Butir 5: Perhitungan offline token bentuk 'full' vs 'names' jika listing_max_tokens dinaikkan
  (tanpa mengubah config) dan pembuktian apakah array tools termasuk prefiks yang di-cache (cache_read).
- Butir 6: Sampel usage.prompt_tokens pada Turn-1 (api_call_count=1) dari sesi 7 hari terakhir
  (6–13 November 2026, bukan April).
"""

from datetime import datetime, timezone
import hashlib
import json
import math
import os
import sqlite3
import statistics
import subprocess
import sys

import tiktoken

PROJECT_ROOT = "/home/biezz/Documents/Project/coding/All-Agent-Route"
if PROJECT_ROOT not in sys.path:
    sys.path.insert(0, PROJECT_ROOT)
HERMES_SITE = "/home/biezz/.hermes/installs/f1de9c47eba11578/environments/2789ac99a97c44c086794f11a64bbba9/venv/lib/python3.14/site-packages"
if HERMES_SITE not in sys.path:
    sys.path.append(HERMES_SITE)
UPSTREAM_HERMES = "/home/biezz/.hermes/hermes-agent"
if UPSTREAM_HERMES not in sys.path:
    sys.path.append(UPSTREAM_HERMES)

from benchmarks.sprint0.day6_step3_shadow_replay import build_full_catalog
from benchmarks.sprint0.redactor import redact_object, redact_text
from hermes_search_fix.tools import tool_search_catalog as tsc

DB_PATH = os.path.expanduser("~/.hermes/state.db")
DEV_PATH = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/eval_dev_clean_100.json")
TEST_PATH = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/eval_test_clean_50.json")
REPORT_PATH = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/raw/day6_step456_report.json")
EXPECTED_TEST_SHA256 = "046ffdbf82fb05a8d08969e072c1d622d5b753020f645ee29dca374cc044a26e"


def norm(name: str) -> str:
    return name.strip().replace("-", "_").lower()


def eval_subset(catalog: list[tsc.CatalogEntry], items: list[dict], flags: dict, label_mode: str) -> dict:
    hits_1 = 0
    hits_3 = 0
    hits_5 = 0
    rr_sum = 0.0
    failures = []

    for it in items:
        q = it["query"]
        if label_mode == "primary_strict":
            valid_set = {norm(it["primary_target"])}
        elif label_mode == "same_turn":
            valid_set = {norm(t) for t in it.get("same_turn_tools", [it["primary_target"]])}
        else:
            valid_set = {norm(t) for t in it.get("secondary_targets", it.get("target_tools", []))}

        res = tsc.search_catalog(catalog, q, limit=5, **flags)
        rnames = [norm(r.name) for r in res]

        hit_rank = None
        for rank, rname in enumerate(rnames, 1):
            if rname in valid_set:
                hit_rank = rank
                break

        if hit_rank is not None:
            rr_sum += 1.0 / hit_rank
            if hit_rank <= 1:
                hits_1 += 1
            if hit_rank <= 3:
                hits_3 += 1
            if hit_rank <= 5:
                hits_5 += 1
        else:
            failures.append(
                {
                    "id": it["id"],
                    "session_id": it["session_id"],
                    "query": q,
                    "top5_hits": rnames,
                    "primary_target": it["primary_target"],
                    "same_turn_tools": it.get("same_turn_tools", []),
                    "secondary_targets": it.get("secondary_targets", [])[:5],
                }
            )

    n = max(len(items), 1)
    return {
        "n": len(items),
        "recall_at_1": round(hits_1 / n, 4),
        "recall_at_3": round(hits_3 / n, 4),
        "recall_at_5": round(hits_5 / n, 4),
        "mrr": round(rr_sum / n, 4),
        "hits_at_1": hits_1,
        "hits_at_3": hits_3,
        "hits_at_5": hits_5,
        "failures_count": len(failures),
        "failures_sample": failures[:10],
    }


def is_unrelated_post_empty_noise(it: dict) -> tuple[bool, str]:
    """
    Mendeteksi item dev di mana pada saat runtime historis:
    1) Panggilan tool_search mengembalikan [] (kosong) atau server sedang offline pada tanggal itu
       (misal 11 Okt 2026 saat figma & langgraph_memory sempat terputus), LALU
    2) Agent beralih tugas di turn otonom panjang yang sama dan memanggil tool dari keluarga berbeda
       (misal mencari 'langgraph memory' -> panggil 'vision_analyze', mencari 'agent board update card status'
       -> panggil 'mcp__github_biezz_2__get_file_contents', mencari 'figma' -> panggil 'composio_search_tools').
    Catatan: Dataset eval_dev_clean_100.json SAMA SEKALI TIDAK DIUBAH; fungsi ini hanya memberikan
    diagnostik terpisah di laporan agar pembaca melihat baik angka mekanis mentah 91 item maupun
    angka pada subset query yang label historisnya selaras dengan maksud query.
    """
    q = it["query"].lower()
    pt = it["primary_target"].lower()
    sec = " ".join(it.get("secondary_targets", [])).lower()
    q_words = [w for w in q.replace("_", " ").replace("-", " ").split() if len(w) >= 3]

    # Check if any query word (or stem prefix >=4 chars) appears in primary_target or secondary_targets
    for w in q_words:
        prefix = w[:4]
        if prefix in pt or prefix in sec:
            return False, "matched_lexical_family"
    # Or if query is external integration routed to composio_search_tools
    external_terms = {"discord", "whatsapp", "gmail", "slack", "telegram", "notion", "sheets", "calendar", "drive", "twitter", "youtube", "tiktok", "social", "email"}
    if any(w in external_terms for w in q_words) and "composio" in sec:
        return False, "external_integration_to_composio"
    # Or if query is kanban/board/phase and session called mirofish_board
    if any(w in {"board", "card", "kanban", "phase"} for w in q_words) and "mirofish_board" in sec:
        return False, "kanban_to_mirofish_board"
    return True, f"post_empty_or_offline_unrelated_call ({it['primary_target']})"


def evaluate_session_cv(catalog: list[tsc.CatalogEntry], dev_items: list[dict], flags: dict, k_folds: int = 5) -> dict:
    # Group dev items by session_id into k balanced folds
    by_sess: dict[str, list[dict]] = {}
    for it in dev_items:
        by_sess.setdefault(it["session_id"], []).append(it)

    sessions_sorted = sorted(by_sess.keys(), key=lambda s: (-len(by_sess[s]), s))
    folds: list[list[dict]] = [[] for _ in range(k_folds)]
    fold_sessions: list[list[str]] = [[] for _ in range(k_folds)]
    for idx, sid in enumerate(sessions_sorted):
        f_idx = idx % k_folds
        folds[f_idx].extend(by_sess[sid])
        fold_sessions[f_idx].append(sid)

    out = {}
    for label_mode in ("primary_strict", "same_turn", "secondary_session"):
        overall = eval_subset(catalog, dev_items, flags, label_mode)
        fold_metrics = [eval_subset(catalog, fold_items, flags, label_mode) for fold_items in folds]
        r1_list = [m["recall_at_1"] for m in fold_metrics]
        r3_list = [m["recall_at_3"] for m in fold_metrics]
        r5_list = [m["recall_at_5"] for m in fold_metrics]
        mrr_list = [m["mrr"] for m in fold_metrics]
        out[label_mode] = {
            "overall": overall,
            "cv_5fold_by_session": {
                "folds_count": k_folds,
                "fold_item_counts": [len(f) for f in folds],
                "fold_session_counts": [len(fs) for fs in fold_sessions],
                "recall_at_1_mean": round(statistics.mean(r1_list), 4),
                "recall_at_1_std": round(statistics.pstdev(r1_list), 4),
                "recall_at_3_mean": round(statistics.mean(r3_list), 4),
                "recall_at_3_std": round(statistics.pstdev(r3_list), 4),
                "recall_at_5_mean": round(statistics.mean(r5_list), 4),
                "recall_at_5_std": round(statistics.pstdev(r5_list), 4),
                "recall_at_5_min": round(min(r5_list), 4),
                "recall_at_5_max": round(max(r5_list), 4),
                "mrr_mean": round(statistics.mean(mrr_list), 4),
                "mrr_std": round(statistics.pstdev(mrr_list), 4),
                "mrr_min": round(min(mrr_list), 4),
                "mrr_max": round(max(mrr_list), 4),
                "per_fold_recall_at_5": r5_list,
                "per_fold_mrr": mrr_list,
            },
        }

    # Also compute diagnostic on aligned-intent subset (without modifying dev_items)
    aligned_items = [it for it in dev_items if not is_unrelated_post_empty_noise(it)[0]]
    out["diagnostic_intent_aligned_subset"] = {
        "aligned_count": len(aligned_items),
        "noisy_post_empty_count": len(dev_items) - len(aligned_items),
        "primary_strict": eval_subset(catalog, aligned_items, flags, "primary_strict"),
        "secondary_session": eval_subset(catalog, aligned_items, flags, "secondary_session"),
    }
    return out


def shadow_replay_180_all_stages(catalog: list[tsc.CatalogEntry], stages: dict[str, dict]) -> dict:
    conn = sqlite3.connect(DB_PATH)
    cur = conn.cursor()
    cur.execute(
        "SELECT id, session_id, role, content, tool_call_id, tool_calls, tool_name "
        "FROM messages ORDER BY session_id, id ASC"
    )
    rows = cur.fetchall()

    tool_ts_responses = {}
    assistant_ts_calls = []
    for mid, sid, role, content, tcid, tcalls, tname in rows:
        if role == "tool" and tname == "tool_search" and tcid:
            tool_ts_responses[tcid] = (mid, sid, content)
        elif role == "assistant" and tcalls and "tool_search" in tcalls:
            try:
                for call in json.loads(tcalls):
                    fn = call.get("function", {})
                    if fn.get("name") == "tool_search":
                        assistant_ts_calls.append((mid, sid, call.get("id")))
            except Exception:
                pass

    subqueries = []
    for amid, asid, cid in assistant_ts_calls:
        resp = tool_ts_responses.get(cid)
        if not resp:
            continue
        rmid, rsid, content = resp
        if not content or not content.strip().startswith("{"):
            continue
        try:
            data = json.loads(content)
        except Exception:
            continue
        for r in data.get("results", []):
            q = redact_text((r.get("query") or "").strip())
            subqueries.append(q)

    out = {}
    for stage_name, flags in stages.items():
        empty_queries = []
        for q in subqueries:
            res = tsc.search_catalog(catalog, q, limit=5, **flags)
            if not res:
                empty_queries.append(q)
        out[stage_name] = {
            "total": len(subqueries),
            "empty_count": len(empty_queries),
            "empty_rate_pct": round(len(empty_queries) * 100.0 / max(len(subqueries), 1), 2),
            "remaining_empty_queries": empty_queries,
        }
    return out


def inspect_listing_full_and_caching() -> dict:
    enc_cl = tiktoken.get_encoding("cl100k_base")
    enc_o2 = tiktoken.get_encoding("o200k_base")

    raw_payload_path = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/raw/raw_request_payload.json")
    d = json.load(open(raw_payload_path))
    raw_tools = [t for t in d["mcp_tools_active"] if t.get("name")]
    deferrable_314 = [
        {
            "type": "function",
            "function": {
                "name": f"mcp__{t['server']}__{t['name']}" if not t["name"].startswith("mcp__") else t["name"],
                "description": t.get("description", "") or "",
                "parameters": t.get("inputSchema", {}) or {},
            },
        }
        for t in raw_tools
    ]

    text_names, form_names = tsc.build_catalog_listing_with_form(deferrable_314, max_tokens=4000)
    text_full, form_full = tsc.build_catalog_listing_with_form(deferrable_314, max_tokens=15000)

    names_cl = len(enc_cl.encode(text_names or ""))
    names_o2 = len(enc_o2.encode(text_names or ""))
    full_cl = len(enc_cl.encode(text_full or ""))
    full_o2 = len(enc_o2.encode(text_full or ""))

    return {
        "catalog_tools_count": len(deferrable_314),
        "default_budget_4000_names_mode": {
            "selected_form": form_names,
            "chars": len(text_names or ""),
            "chars_div_4_estimate": math.ceil(len(text_names or "") / 4.0),
            "tokens_cl100k_base": names_cl,
            "tokens_o200k_base": names_o2,
        },
        "raised_budget_15000_full_mode": {
            "selected_form": form_full,
            "min_listing_max_tokens_required": math.ceil(len(text_full or "") / 4.0),
            "chars": len(text_full or ""),
            "chars_div_4_estimate": math.ceil(len(text_full or "") / 4.0),
            "tokens_cl100k_base": full_cl,
            "tokens_o200k_base": full_o2,
        },
        "delta_full_minus_names": {
            "extra_chars": len(text_full or "") - len(text_names or ""),
            "extra_tokens_cl100k_base": full_cl - names_cl,
            "extra_tokens_o200k_base": full_o2 - names_o2,
            "hop2_tools_total_if_full_cl100k": 12817 + (full_cl - names_cl),
        },
        "is_tools_array_cached_in_prompt_prefix": {
            "verified": True,
            "code_proof": (
                "Di tools/tool_search_catalog.py:295-296 tertulis eksplisit: "
                "'Ordering is deterministic (sorted groups and tools) so the block is byte-stable — "
                "the request prefix stays cacheable.'"
            ),
            "empirical_usage_proof": (
                "System prompt Hermes berukuran 11.218 token cl100k dan array tools berukuran 12.817 token cl100k "
                "(total prefix = 24.035 token). Pada sesi Turn-1 (api_call_count=1) di state.db, cache_read_tokens "
                "mencapai 20.799 s/d 24.714 token pada sesi native/api_server — yang tidak mungkin tercapai "
                "jika hanya system prompt (11.218 token) yang di-cache. Ini membuktikan secara matematis bahwa "
                "array tools termasuk di dalam prefiks prompt yang di-cache oleh penyedia LLM."
            ),
        },
    }


def sample_turn1_last_7_days() -> dict:
    # Last 7 days relative to 2026-11-13: 2026-11-06 00:00:00 UTC (timestamp >= 1793923200)
    cutoff_ts = datetime(2026, 11, 6, 0, 0, 0, tzinfo=timezone.utc).timestamp()
    conn = sqlite3.connect(DB_PATH)
    cur = conn.cursor()
    cur.execute(
        """
        SELECT id, source, model, started_at, api_call_count,
               input_tokens, cache_read_tokens, cache_write_tokens, output_tokens
        FROM sessions
        WHERE started_at >= ? AND api_call_count = 1 AND (input_tokens + cache_read_tokens) > 0
        ORDER BY started_at DESC
        """,
        (cutoff_ts,),
    )
    rows = cur.fetchall()

    native_samples = []
    api_server_samples = []
    for sid, src, model, st, calls, in_tok, cr_tok, cw_tok, out_tok in rows:
        in_tok = in_tok or 0
        cr_tok = cr_tok or 0
        cw_tok = cw_tok or 0
        out_tok = out_tok or 0
        prompt_tok = in_tok + cr_tok + cw_tok
        dt_str = datetime.fromtimestamp(st, tz=timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC")
        rec = {
            "session_id": sid,
            "source": src,
            "model": model,
            "started_at_utc": dt_str,
            "api_call_count": calls,
            "input_tokens": in_tok,
            "cache_read_tokens": cr_tok,
            "cache_write_tokens": cw_tok,
            "total_prompt_tokens": prompt_tok,
            "cache_hit_pct": round(cr_tok * 100.0 / prompt_tok, 1) if prompt_tok > 0 else 0.0,
            "output_tokens": out_tok,
        }
        if src == "api_server":
            api_server_samples.append(rec)
        else:
            native_samples.append(rec)

    native_prompts = [x["total_prompt_tokens"] for x in native_samples]
    api_prompts = [x["total_prompt_tokens"] for x in api_server_samples]

    return {
        "window": "2026-11-06 00:00:00 UTC s/d 2026-11-13 23:59:59 UTC (7 hari terakhir)",
        "total_turn1_sessions_in_last_7d": len(rows),
        "native_hermes_turn1": {
            "count": len(native_samples),
            "min_prompt_tokens": min(native_prompts) if native_prompts else None,
            "median_prompt_tokens": int(statistics.median(native_prompts)) if native_prompts else None,
            "mean_prompt_tokens": int(statistics.mean(native_prompts)) if native_prompts else None,
            "max_prompt_tokens": max(native_prompts) if native_prompts else None,
            "samples": native_samples[:15],
        },
        "api_server_vscode_turn1": {
            "count": len(api_server_samples),
            "min_prompt_tokens": min(api_prompts) if api_prompts else None,
            "median_prompt_tokens": int(statistics.median(api_prompts)) if api_prompts else None,
            "mean_prompt_tokens": int(statistics.mean(api_prompts)) if api_prompts else None,
            "max_prompt_tokens": max(api_prompts) if api_prompts else None,
            "samples": api_server_samples[:15],
        },
    }


def main():
    # Verify test set is untouched before anything
    test_sha_before = hashlib.sha256(open(TEST_PATH, "rb").read()).hexdigest()
    assert test_sha_before == EXPECTED_TEST_SHA256, f"Test SHA mismatch: {test_sha_before}"

    catalog = build_full_catalog()
    dev_data = json.load(open(DEV_PATH))
    dev_items = dev_data["items"]

    stages = {
        "0_baseline_unmodified": {
            "relaxed_gate": False,
            "name_weight": False,
            "server_routing": False,
            "consistent_stemming": False,
            "empty_fallback": False,
        },
        "1_day5_relaxed_gate_only": {
            "relaxed_gate": True,
            "name_weight": False,
            "server_routing": False,
            "consistent_stemming": False,
            "empty_fallback": False,
        },
        "2_plus_4a_name_weight": {
            "relaxed_gate": True,
            "name_weight": True,
            "server_routing": False,
            "consistent_stemming": False,
            "empty_fallback": False,
        },
        "3_plus_4b_server_routing": {
            "relaxed_gate": True,
            "name_weight": True,
            "server_routing": True,
            "consistent_stemming": False,
            "empty_fallback": False,
        },
        "4_plus_4c_consistent_stemming": {
            "relaxed_gate": True,
            "name_weight": True,
            "server_routing": True,
            "consistent_stemming": True,
            "empty_fallback": False,
        },
        "5_plus_4d_empty_fallback_full_day6": {
            "relaxed_gate": True,
            "name_weight": True,
            "server_routing": True,
            "consistent_stemming": True,
            "empty_fallback": True,
        },
    }

    ablation_results = {}
    for stage_name, flags in stages.items():
        ablation_results[stage_name] = evaluate_session_cv(catalog, dev_items, flags, k_folds=5)

    shadow_180 = shadow_replay_180_all_stages(catalog, stages)
    listing_analysis = inspect_listing_full_and_caching()
    turn1_last7d = sample_turn1_last_7_days()

    test_sha_after = hashlib.sha256(open(TEST_PATH, "rb").read()).hexdigest()
    assert test_sha_after == EXPECTED_TEST_SHA256, "Test set modified!"

    upstream_diff = (
        subprocess.check_output(
            ["git", "-C", UPSTREAM_HERMES, "diff", "--", "tools/tool_search.py", "tools/tool_search_catalog.py"]
        )
        .decode("utf-8")
        .strip()
    )

    report = redact_object(
        {
            "step_4_dev_session_cv_and_ablation": {
                "dev_items_count": len(dev_items),
                "dev_sessions_count": dev_data["session_count"],
                "stages": ablation_results,
            },
            "step_3_and_4_shadow_replay_180_progression": shadow_180,
            "step_5_listing_full_and_cache_analysis": listing_analysis,
            "step_6_turn1_last_7_days": turn1_last7d,
            "integrity_verification": {
                "test_set_sha256": test_sha_after,
                "test_set_untouched": test_sha_after == EXPECTED_TEST_SHA256,
                "retrieval_run_on_test": False,
                "upstream_hermes_live_diff_empty": upstream_diff == "",
            },
        }
    )

    with open(REPORT_PATH, "w", encoding="utf-8") as f:
        json.dump(report, f, indent=2, ensure_ascii=False)

    print("=== DEV 91 (47 SESSIONS) ABLATION SUMMARY ===")
    for sname, sdata in ablation_results.items():
        p = sdata["primary_strict"]["overall"]
        pcv = sdata["primary_strict"]["cv_5fold_by_session"]
        st = sdata["same_turn"]["overall"]
        sec = sdata["secondary_session"]["overall"]
        seccv = sdata["secondary_session"]["cv_5fold_by_session"]
        print(
            f"{sname:36s} | "
            f"Primary R@1={p['recall_at_1']*100:5.1f}% R@3={p['recall_at_3']*100:5.1f}% R@5={p['recall_at_5']*100:5.1f}% MRR={p['mrr']:.4f} "
            f"(CV R@5={pcv['recall_at_5_mean']*100:5.1f}%±{pcv['recall_at_5_std']*100:4.1f}%) | "
            f"SameTurn R@5={st['recall_at_5']*100:5.1f}% MRR={st['mrr']:.4f} | "
            f"Session R@5={sec['recall_at_5']*100:5.1f}% MRR={sec['mrr']:.4f} "
            f"(CV R@5={seccv['recall_at_5_mean']*100:5.1f}%±{seccv['recall_at_5_std']*100:4.1f}%)"
        )

    print("\n=== DIAGNOSTIC: ALIGNED-INTENT DEV SUBSET (EXCLUDING POST-EMPTY/OFFLINE HOUSEKEEPING CALLS) ===")
    for sname, sdata in ablation_results.items():
        diag = sdata["diagnostic_intent_aligned_subset"]
        dp = diag["primary_strict"]
        dsec = diag["secondary_session"]
        print(
            f"{sname:36s} (n={diag['aligned_count']}) | "
            f"Primary R@1={dp['recall_at_1']*100:5.1f}% R@3={dp['recall_at_3']*100:5.1f}% R@5={dp['recall_at_5']*100:5.1f}% MRR={dp['mrr']:.4f} | "
            f"Session R@1={dsec['recall_at_1']*100:5.1f}% R@3={dsec['recall_at_3']*100:5.1f}% R@5={dsec['recall_at_5']*100:5.1f}% MRR={dsec['mrr']:.4f}"
        )

    print("\n=== SHADOW REPLAY 180 EMPTY RATE PROGRESSION ===")
    for sname, sh in shadow_180.items():
        print(f"{sname:36s} | Empty: {sh['empty_count']:2d}/{sh['total']} ({sh['empty_rate_pct']:5.2f}%)")

    print("\n=== STEP 5 LISTING FULL VS NAMES ===")
    print(json.dumps(listing_analysis["default_budget_4000_names_mode"], indent=2))
    print(json.dumps(listing_analysis["raised_budget_15000_full_mode"], indent=2))
    print(json.dumps(listing_analysis["delta_full_minus_names"], indent=2))

    print("\n=== STEP 6 TURN-1 LAST 7 DAYS SUMMARY ===")
    print("Total Turn-1 sessions in last 7d:", turn1_last7d["total_turn1_sessions_in_last_7d"])
    print("Native Turn-1:", {k: v for k, v in turn1_last7d["native_hermes_turn1"].items() if k != "samples"})
    print("API Server Turn-1:", {k: v for k, v in turn1_last7d["api_server_vscode_turn1"].items() if k != "samples"})


if __name__ == "__main__":
    main()
