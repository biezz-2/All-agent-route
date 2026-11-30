#!/usr/bin/env python3
"""
A7 - Shadow replay v2 (audit, read-only):

Perbaikan atas benchmarks/sprint0/day6_step3_shadow_replay.py:
1. Pisahkan metrik EMPTINESS (apakah hasil kosong) vs RELEVANCE (apakah hasil
   relevan dengan intent query) — replay lama hanya mengukur emptiness.
2. Deteksi indirect leakage: tandai sub-query yang berasal dari session_id yang
   muncul di eval_test_clean_50.json / eval_dev_clean_100.json.
3. Output LENGKAP semua kasus "improved from empty" (bukan hanya 15 contoh),
   plus label relevansi heuristik per kasus untuk sampling manual.

Tidak menulis ke ~/.hermes (buka DB mode=ro), tidak mengubah file benchmark.
Output: benchmarks/sprint0/raw/shadow_replay_v2_audit.json (baru, tidak menimpa
report lama).
"""

import json
import os
import sqlite3
import sys

WORKTREE = "/home/biezz/Documents/Project/coding/All-Agent-Route-wt/A7"
if WORKTREE not in sys.path:
    sys.path.insert(0, WORKTREE)
HERMES_SITE = "/home/biezz/.hermes/installs/f1de9c47eba11578/environments/2789ac99a97c44c086794f11a64bbba9/venv/lib/python3.14/site-packages"
if HERMES_SITE not in sys.path:
    sys.path.append(HERMES_SITE)

from benchmarks.sprint0.day6_step3_shadow_replay import build_full_catalog, norm
from benchmarks.sprint0.redactor import redact_object, redact_text
from hermes_search_fix.tools import tool_search_catalog as tsc

DB_PATH = os.path.expanduser("~/.hermes/state.db")
SPRINT0 = os.path.join(WORKTREE, "benchmarks/sprint0")
TEST_PATH = os.path.join(SPRINT0, "eval_test_clean_50.json")
DEV_PATH = os.path.join(SPRINT0, "eval_dev_clean_100.json")
OUT_PATH = os.path.join(SPRINT0, "raw/shadow_replay_v2_audit.json")

FLAGS_OLD = dict(relaxed_gate=False, name_weight=False, server_routing=False,
                 consistent_stemming=False, empty_fallback=False)
FLAGS_DAY5 = dict(relaxed_gate=True, name_weight=False, server_routing=False,
                  consistent_stemming=False, empty_fallback=False)

# Server yang secara historis menjadi "catch-all" generik (bukan intent spesifik).
GENERIC_SERVERS = {"composio", "canva", "supabase", "searxng", "mirofish",
                   "langgraph_memory", "ouroboros", "ui_skills"}


def extract_subqueries():
    conn = sqlite3.connect(f"file:{DB_PATH}?mode=ro", uri=True)
    cur = conn.cursor()
    cur.execute(
        "SELECT id, session_id, role, content, tool_call_id, tool_calls, tool_name "
        "FROM messages ORDER BY session_id, id ASC"
    )
    rows = cur.fetchall()
    conn.close()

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
            hist_matches = [
                norm(m.get("name", "") if isinstance(m, dict) else str(m))
                for m in r.get("matches", [])
                if (m.get("name") if isinstance(m, dict) else m)
            ]
            subqueries.append({
                "msg_id": rmid,
                "session_id": asid,
                "query": q,
                "historical_matches": hist_matches,
            })
    return subqueries


def load_session_sets(path):
    d = json.load(open(path))
    items = d.get("items", d if isinstance(d, list) else [])
    return {it["session_id"] for it in items if it.get("session_id")}, items


def server_of(tool_name):
    n = norm(tool_name)
    if n.startswith("mcp__"):
        parts = n.split("__")
        return parts[1] if len(parts) > 1 else ""
    return "core"


def relevance_label(query, matches):
    """
    Heuristik relevance kasar untuk triase manual:
    - 'none': tidak ada match
    - 'targeted': ada match dari server yang disebut eksplisit di query
    - 'generic_filler': semua match dari server catch-all generik
    - 'mixed': campuran
    """
    if not matches:
        return "none"
    q_low = query.lower()
    servers = {server_of(m) for m in matches}
    # server yang disebut eksplisit dalam query (token server yang dikenal)
    known = {"waha", "whatsapp", "github", "composio", "notion", "supabase",
             "mirofish", "jules", "canva", "langgraph", "memory", "figma",
             "searxng", "slack", "discord", "telegram", "twitter", "tiktok",
             "linkedin", "youtube", "gmail", "calendar", "drive", "sheets"}
    mentioned = {w for w in q_low.replace("_", " ").replace("-", " ").split()
                 if w in known}
    # mapping kata kunci -> server
    kw_map = {
        "whatsapp": "waha", "discord": "waha", "telegram": "waha",
        "slack": "waha", "github": "github", "notion": "composio",
        "twitter": "composio", "tiktok": "composio", "linkedin": "composio",
        "gmail": "composio", "calendar": "composio", "sheets": "composio",
        "memory": "langgraph_memory", "langgraph": "langgraph_memory",
        "mirofish": "mirofish", "jules": "jules", "canva": "canva",
        "supabase": "supabase", "figma": "composio", "searxng": "searxng",
    }
    wanted_servers = {kw_map[w] for w in mentioned if w in kw_map}
    targeted = servers & wanted_servers
    non_generic = servers - GENERIC_SERVERS - {"core"}
    if targeted:
        return "targeted"
    if servers and servers <= GENERIC_SERVERS | {"core"}:
        return "generic_filler"
    if non_generic:
        return "mixed_or_lexical"
    return "mixed"


def main():
    catalog = build_full_catalog()
    subqueries = extract_subqueries()

    test_sids, test_items = load_session_sets(TEST_PATH)
    dev_sids, dev_items = load_session_sets(DEV_PATH)
    # Juga kumpulkan session_id yang muncul sebagai primary item di dev/test
    test_q_set = {(it["session_id"], norm(it.get("query", ""))) for it in test_items}
    dev_q_set = {(it["session_id"], norm(it.get("query", ""))) for it in dev_items}

    sid_counts = {}
    for it in subqueries:
        sid_counts[it["session_id"]] = sid_counts.get(it["session_id"], 0) + 1

    replay_sids = set(sid_counts)
    overlap_test = sorted(replay_sids & test_sids)
    overlap_dev = sorted(replay_sids & dev_sids)
    # exact query overlap (session+query pair)
    replay_pairs = {(it["session_id"], norm(it["query"])) for it in subqueries}
    exact_test_overlap = sorted(replay_pairs & test_q_set)
    exact_dev_overlap = sorted(replay_pairs & dev_q_set)

    improved = []
    changed = []
    still_empty = []
    degraded = []

    for idx, item in enumerate(subqueries, 1):
        q = item["query"]
        old_res = [norm(e.name) for e in tsc.search_catalog(
            catalog, q, limit=5, **FLAGS_OLD)]
        day5_res = [norm(e.name) for e in tsc.search_catalog(
            catalog, q, limit=5, **FLAGS_DAY5)]

        rec = {
            "index": idx,
            "msg_id": item["msg_id"],
            "session_id": item["session_id"],
            "query": q,
            "in_test_session": item["session_id"] in test_sids,
            "in_dev_session": item["session_id"] in dev_sids,
            "matches_eval_test_query": (item["session_id"], norm(q)) in test_q_set,
            "matches_eval_dev_query": (item["session_id"], norm(q)) in dev_q_set,
            "old_matches": old_res,
            "day5_matches": day5_res,
        }

        if not old_res and day5_res:
            rec["relevance_label"] = relevance_label(q, day5_res)
            improved.append(rec)
        elif old_res != day5_res:
            changed.append(rec)
            q_low = q.lower()
            if "composio" in q_low and any("composio" not in m for m in day5_res):
                degraded.append({**rec, "reason": "composio query filled with non-composio tools"})
        elif not day5_res:
            still_empty.append(rec)

    # ringkasan emptiness vs relevance untuk improved set
    rel_counts = {}
    for r in improved:
        rel_counts[r["relevance_label"]] = rel_counts.get(r["relevance_label"], 0) + 1

    improved_test = [r for r in improved if r["in_test_session"]]
    improved_dev = [r for r in improved if r["in_dev_session"]]

    report = redact_object({
        "audit_version": "A7-shadow-replay-v2",
        "total_subqueries": len(subqueries),
        "unique_sessions_in_replay": len(replay_sids),
        "session_overlap": {
            "replay_sessions": len(replay_sids),
            "test_sessions_total": len(test_sids),
            "dev_sessions_total": len(dev_sids),
            "overlap_with_test_session_ids": overlap_test,
            "overlap_with_dev_session_ids": overlap_dev,
            "overlap_with_test_session_count": len(overlap_test),
            "overlap_with_dev_session_count": len(overlap_dev),
            "exact_query_pair_overlap_with_test": len(exact_test_overlap),
            "exact_query_pair_overlap_with_dev": len(exact_dev_overlap),
            "note": ("Replay menarik SEMUA sub-query tool_search dari state.db tanpa "
                     "filter tanggal/split. Session_id pada eval_test_clean_50.json "
                     "dan eval_dev_clean_100.json adalah subset dari session yang "
                     "sama di state.db, sehingga query evaluasi ikut terekam di "
                     "korpus replay -> indirect leakage (replay bukan held-out)."),
        },
        "emptiness_metrics": {
            "old_search_empty": sum(1 for r in subqueries for _ in [0] if False),  # placeholder
        },
        "improved_from_empty": {
            "total": len(improved),
            "relevance_label_counts": rel_counts,
            "in_test_session_count": len(improved_test),
            "in_dev_session_count": len(improved_dev),
            "all_cases": improved,
        },
        "changed_non_empty_count": len(changed),
        "still_empty_count": len(still_empty),
        "degraded_count": len(degraded),
        "session_id_frequency_top20": sorted(
            sid_counts.items(), key=lambda kv: -kv[1])[:20],
    })

    # hitung emptiness dengan benar (butuh simpan hasil per item) — tambahkan field
    # ringkas dengan menjalankan ulang hanya untuk count? Tidak perlu: kita sudah
    # punya old/day5 per improved/changed/still. Untuk total empty, hitung ulang
    # ringan: improved+changed+still_empty mencakup semua item.
    report["emptiness_metrics"] = {
        "old_empty_total": sum(1 for r in improved + changed + still_empty
                               if not r["old_matches"]),
        "day5_empty_total": sum(1 for r in still_empty),
        "note": "old_empty = improved(empty->nonempty) + changed(empty->nonempty subset) ; "
                "lihat report lama untuk angka 53/180 vs 9/180.",
    }

    with open(OUT_PATH, "w", encoding="utf-8") as f:
        json.dump(report, f, indent=2, ensure_ascii=False)

    print("total:", len(subqueries), "sessions:", len(replay_sids))
    print("overlap test:", len(overlap_test), overlap_test)
    print("overlap dev:", len(overlap_dev))
    print("exact pair overlap test:", len(exact_test_overlap),
          exact_test_overlap[:10])
    print("improved:", len(improved), rel_counts)
    print("improved in test sessions:", len(improved_test))
    print("wrote", OUT_PATH)


if __name__ == "__main__":
    main()
