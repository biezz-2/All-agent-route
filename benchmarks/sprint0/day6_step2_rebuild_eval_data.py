#!/usr/bin/env python3
"""
Hari 6 - Butir 2 (DATA EVAL):
Membangun ulang dataset dev dan test dari ~/.hermes/state.db dengan aturan mekanis yang SAMA:
1. HANYA query yang ditulis oleh agent ke tool_search (source = 'agent_tool_search');
   seluruh user_prompt dan pesan sistem dibuang.
2. Seluruh teks melewati redactor.py (bebas secret & PII).
3. Gabungkan query hampir-kembar dalam sesi yang sama (token set equality/subset,
   token Jaccard >= 0.60, atau normalized edit similarity >= 0.75) menjadi satu entri.
4. Label utama (primary_target) = tool MCP/deferrable pertama yang dipanggil di turn yang sama
   (dengan disambiguasi sub-query multi-tool pada turn yang sama dan raw first_turn_mcp_tool).
   Label sekunder (secondary_targets) = himpunan tool MCP/deferrable yang dipanggil di sesi tersebut setelah query.
5. Split ketat per SESI (satu session_id hanya boleh berada di dev ATAU di test, overlap sesi = 0).
6. Menghitung SHA-256 file test untuk di-commit SEBELUM evaluasi apa pun dijalankan.
   TIDAK menjalankan retrieval pada test set.
"""

from difflib import SequenceMatcher
import hashlib
import json
import os
import random
import re
import sqlite3
import sys

PROJECT_ROOT = "/home/biezz/Documents/Project/coding/All-Agent-Route"
if PROJECT_ROOT not in sys.path:
    sys.path.insert(0, PROJECT_ROOT)

from benchmarks.sprint0.redactor import redact_object, redact_text, scan_text_counts

DB_PATH = os.path.expanduser("~/.hermes/state.db")
LEGACY_DEV_PATH = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/eval_dev_100.json")
LEGACY_TEST_PATH = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/eval_test_50.json")

OUT_DEV_PATH = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/eval_dev_clean_100.json")
OUT_TEST_PATH = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/eval_test_clean_50.json")
REPORT_PATH = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/raw/day6_step2_dataset_rebuild_report.json")

CORE_DEFERRED = {
    "browser_wait",
    "cronjob_manage",
    "mixture_of_agents",
    "process_manage",
    "tts_speak",
    "vision_analyze",
    "video_analyze",
}
BRIDGE_TOOLS = {"tool_search", "tool_describe", "tool_call"}


def norm_tool(name: str) -> str:
    return name.strip().replace("-", "_").lower()


def q_tokens(q: str) -> set[str]:
    toks = re.findall(r"[a-z0-9]+", q.lower())
    return {t[:-1] if len(t) > 3 and t.endswith("s") else t for t in toks}


def is_near_dup_pair(q1: str, q2: str) -> bool:
    n1 = " ".join(re.findall(r"[a-z0-9]+", q1.lower()))
    n2 = " ".join(re.findall(r"[a-z0-9]+", q2.lower()))
    if n1 == n2:
        return True
    if SequenceMatcher(None, n1, n2).ratio() >= 0.75:
        return True
    t1, t2 = q_tokens(q1), q_tokens(q2)
    if not t1 or not t2:
        return False
    if t1 == t2 or t1.issubset(t2) or t2.issubset(t1):
        return True
    if len(t1 & t2) / len(t1 | t2) >= 0.60:
        return True
    return False


def extract_executed_mcp_tools(tc_str: str | None, tool_name: str | None) -> list[str]:
    out: list[str] = []
    if tc_str:
        try:
            tcs = json.loads(tc_str)
            for c in tcs:
                fn = c.get("function", {})
                nm = fn.get("name", "")
                args_raw = fn.get("arguments", "{}")
                try:
                    args = json.loads(args_raw) if isinstance(args_raw, str) else (args_raw or {})
                except Exception:
                    args = {}
                if nm in ("tool_call", "tool_describe") and isinstance(args, dict):
                    if isinstance(args.get("name"), str):
                        out.append(args["name"])
                    if isinstance(args.get("tool_name"), str):
                        out.append(args["tool_name"])
                    for sc in args.get("calls", []):
                        if isinstance(sc, dict) and sc.get("name"):
                            out.append(sc["name"])
                    for tn in args.get("names", []) or args.get("tools", []):
                        if isinstance(tn, str):
                            out.append(tn)
                elif nm.startswith("mcp__") or nm.lower() in CORE_DEFERRED:
                    out.append(nm)
        except Exception:
            pass
    if tool_name and (tool_name.startswith("mcp__") or tool_name.lower() in CORE_DEFERRED):
        out.append(tool_name)
    res: list[str] = []
    for x in out:
        nx = norm_tool(x)
        if nx and nx not in BRIDGE_TOOLS and (nx.startswith("mcp__") or nx in CORE_DEFERRED):
            res.append(nx)
    return res


def select_turn_primary_target(query: str, same_turn_tools: list[str]) -> str:
    """
    Pilih tool MCP pertama di turn yang sama.
    Jika dalam satu turn terdapat beberapa sub-query tool_search yang memanggil >1 tool MCP,
    pilih tool di same_turn_tools yang memiliki irisan token tertinggi dengan sub-query tersebut
    (tie-break berdasarkan urutan kemunculan pertama di same_turn_tools[0]).
    """
    if len(same_turn_tools) == 1:
        return same_turn_tools[0]
    qt = q_tokens(query)
    best_tool = same_turn_tools[0]
    best_overlap = -1
    for t in same_turn_tools:
        tt = q_tokens(t.replace("mcp__", " ").replace("_", " "))
        overlap = len(qt & tt)
        if overlap > best_overlap:
            best_overlap = overlap
            best_tool = t
    return best_tool


def select_representative_query(merged_queries: list[str], primary_target: str) -> str:
    """
    Jika beberapa query hampir-kembar dalam sesi yang sama digabung (misal retry 'waha session' -> 'waha sessions list'),
    pilih query yang paling spesifik/cocok terhadap primary_target (tie-break: query terakhir yang berhasil sebelum tool call).
    """
    if len(merged_queries) == 1:
        return merged_queries[0]
    tt = q_tokens(primary_target.replace("mcp__", " ").replace("_", " "))
    best_q = merged_queries[-1]
    best_score = (-1, -1)
    for idx, q in enumerate(merged_queries):
        qt = q_tokens(q)
        score = (len(qt & tt), idx)
        if score > best_score:
            best_score = score
            best_q = q
    return best_q


def audit_legacy_files() -> dict:
    legacy_dev = json.load(open(LEGACY_DEV_PATH))["items"]
    legacy_test = json.load(open(LEGACY_TEST_PATH))["items"]
    dev_sids = {it["session_id"] for it in legacy_dev}
    test_sids = {it["session_id"] for it in legacy_test}
    leaked_sessions = sorted(dev_sids & test_sids)
    return {
        "legacy_dev_total": len(legacy_dev),
        "legacy_dev_user_prompt_discarded": sum(1 for it in legacy_dev if it.get("source") != "agent_tool_search"),
        "legacy_dev_agent_tool_search": sum(1 for it in legacy_dev if it.get("source") == "agent_tool_search"),
        "legacy_test_total": len(legacy_test),
        "legacy_test_user_prompt_discarded": sum(1 for it in legacy_test if it.get("source") != "agent_tool_search"),
        "legacy_test_agent_tool_search": sum(1 for it in legacy_test if it.get("source") == "agent_tool_search"),
        "legacy_cross_split_leaked_sessions_count": len(leaked_sessions),
        "legacy_cross_split_leaked_sessions": leaked_sessions,
    }


def main():
    legacy_audit = audit_legacy_files()

    conn = sqlite3.connect(DB_PATH)
    cur = conn.cursor()
    cur.execute(
        "SELECT id, session_id, role, content, tool_calls, tool_name "
        "FROM messages ORDER BY session_id, id ASC"
    )
    rows = cur.fetchall()

    by_sess: dict[str, list] = {}
    for r in rows:
        by_sess.setdefault(r[1], []).append(r)

    raw_subqueries = []
    discarded_empty_query = 0
    discarded_no_session_mcp = 0
    discarded_no_same_turn_mcp = 0

    for sid, srows in by_sess.items():
        n = len(srows)
        for i, (mid, _, role, content, tc_str, tname) in enumerate(srows):
            if role != "assistant" or not tc_str or "tool_search" not in tc_str:
                continue
            try:
                tcs = json.loads(tc_str)
            except Exception:
                continue
            for c in tcs:
                fn = c.get("function", {})
                if fn.get("name") != "tool_search":
                    continue
                try:
                    args = json.loads(fn.get("arguments", "{}"))
                except Exception:
                    args = {}
                qs = []
                if isinstance(args, dict):
                    if isinstance(args.get("query"), str):
                        qs.append(args["query"])
                    if isinstance(args.get("queries"), list):
                        qs.extend([q for q in args["queries"] if isinstance(q, str)])

                same_turn_exec: list[str] = []
                session_after_exec: list[str] = []
                in_same_turn = True
                for j in range(i + 1, n):
                    _, _, r2, c2, tc2, tn2 = srows[j]
                    if r2 == "user":
                        in_same_turn = False
                    called = extract_executed_mcp_tools(tc2, tn2)
                    for tool_called in called:
                        if in_same_turn and tool_called not in same_turn_exec:
                            same_turn_exec.append(tool_called)
                        if tool_called not in session_after_exec:
                            session_after_exec.append(tool_called)

                for raw_q in qs:
                    clean_q = redact_text(raw_q.strip())
                    if not clean_q or len(clean_q) < 2:
                        discarded_empty_query += 1
                        continue
                    raw_subqueries.append(
                        {
                            "msg_id": mid,
                            "session_id": sid,
                            "query": clean_q,
                            "same_turn_exec": same_turn_exec,
                            "session_after_exec": session_after_exec,
                        }
                    )

    valid_turn_queries = []
    for item in raw_subqueries:
        if not item["session_after_exec"]:
            discarded_no_session_mcp += 1
            continue
        if not item["same_turn_exec"]:
            discarded_no_same_turn_mcp += 1
            continue
        valid_turn_queries.append(item)

    # Merge near-duplicate queries within the same session
    merged_by_session: dict[str, list[dict]] = {}
    merged_near_dup_count = 0

    for item in valid_turn_queries:
        sid = item["session_id"]
        bucket = merged_by_session.setdefault(sid, [])
        found = None
        for existing in bucket:
            if any(is_near_dup_pair(mq, item["query"]) for mq in existing["merged_queries"]):
                found = existing
                break
        if found is not None:
            merged_near_dup_count += 1
            if item["query"] not in found["merged_queries"]:
                found["merged_queries"].append(item["query"])
            for t in item["same_turn_exec"]:
                if t not in found["same_turn_tools"]:
                    found["same_turn_tools"].append(t)
            for t in item["session_after_exec"]:
                if t not in found["secondary_targets"]:
                    found["secondary_targets"].append(t)
            found["target_tools"] = list(found["secondary_targets"])
            found["primary_target"] = select_turn_primary_target(
                found["query"], found["same_turn_tools"]
            )
            found["query"] = select_representative_query(
                found["merged_queries"], found["primary_target"]
            )
            found["primary_target"] = select_turn_primary_target(
                found["query"], found["same_turn_tools"]
            )
        else:
            prim = select_turn_primary_target(item["query"], item["same_turn_exec"])
            bucket.append(
                {
                    "msg_id": item["msg_id"],
                    "session_id": sid,
                    "source": "agent_tool_search",
                    "query": item["query"],
                    "merged_queries": [item["query"]],
                    "primary_target": prim,
                    "first_turn_mcp_tool": item["same_turn_exec"][0],
                    "same_turn_tools": list(item["same_turn_exec"]),
                    "secondary_targets": list(item["session_after_exec"]),
                    "target_tools": list(item["session_after_exec"]),
                }
            )

    # Deterministic session-level split (~70% dev sessions, ~30% test sessions)
    # Stratified by session item count so dev and test have balanced query/session ratios
    all_sessions = sorted(merged_by_session.keys())
    rng = random.Random(20261113)
    sessions_sorted = sorted(all_sessions, key=lambda s: (len(merged_by_session[s]), s))
    dev_sessions: list[str] = []
    test_sessions: list[str] = []
    for idx, sid in enumerate(sessions_sorted):
        # Every 3rd session (idx % 3 == 2) goes to test (~30%), rest to dev (~70%)
        if idx % 3 == 2:
            test_sessions.append(sid)
        else:
            dev_sessions.append(sid)

    assert set(dev_sessions).isdisjoint(set(test_sessions)), "Session overlap detected!"

    dev_items = []
    for sid in sorted(dev_sessions):
        for it in merged_by_session[sid]:
            dev_items.append(redact_object(it))
    for idx, it in enumerate(dev_items, 1):
        it["id"] = f"dev-s6-{idx:03d}"

    test_items = []
    for sid in sorted(test_sessions):
        for it in merged_by_session[sid]:
            test_items.append(redact_object(it))
    for idx, it in enumerate(test_items, 1):
        it["id"] = f"test-s6-{idx:03d}"

    dev_payload = {
        "split": "dev",
        "version": "day6-session-split-v1",
        "count": len(dev_items),
        "session_count": len(dev_sessions),
        "rules": {
            "source": "100% agent_tool_search (all user_prompt and system messages discarded)",
            "split_unit": "session_id (zero session overlap between dev and test)",
            "intra_session_dedup": "token-set equality/subset, token Jaccard >= 0.60, or edit ratio >= 0.75",
            "primary_target": "First MCP/deferrable tool called in the same turn (disambiguated for multi-query turns)",
            "secondary_targets": "Set of MCP/deferrable tools called in the session after the query",
        },
        "items": dev_items,
    }

    test_payload = {
        "split": "test",
        "version": "day6-session-split-v1",
        "count": len(test_items),
        "session_count": len(test_sessions),
        "rules": dev_payload["rules"],
        "items": test_items,
    }

    with open(OUT_DEV_PATH, "w", encoding="utf-8") as f:
        json.dump(dev_payload, f, indent=2, ensure_ascii=False)

    with open(OUT_TEST_PATH, "w", encoding="utf-8") as f:
        json.dump(test_payload, f, indent=2, ensure_ascii=False)

    # Verify zero secrets/PII in both files
    dev_scan = scan_text_counts(open(OUT_DEV_PATH, encoding="utf-8").read())
    test_scan = scan_text_counts(open(OUT_TEST_PATH, encoding="utf-8").read())
    assert dev_scan == {}, f"Secret/PII found in dev: {dev_scan}"
    assert test_scan == {}, f"Secret/PII found in test: {test_scan}"

    dev_sha256 = hashlib.sha256(open(OUT_DEV_PATH, "rb").read()).hexdigest()
    test_sha256 = hashlib.sha256(open(OUT_TEST_PATH, "rb").read()).hexdigest()

    report = {
        "legacy_datasets_audit": legacy_audit,
        "state_db_extraction_funnel": {
            "raw_agent_tool_search_subqueries": len(raw_subqueries) + discarded_empty_query,
            "raw_unique_sessions": len(by_sess),
            "sessions_with_tool_search": len({x["session_id"] for x in raw_subqueries}),
            "discarded_empty_or_short_query": discarded_empty_query,
            "discarded_no_mcp_called_in_session": discarded_no_session_mcp,
            "discarded_no_mcp_called_in_same_turn": discarded_no_same_turn_mcp,
            "valid_same_turn_subqueries": len(valid_turn_queries),
            "merged_intra_session_near_duplicates": merged_near_dup_count,
            "final_clean_unique_items": len(dev_items) + len(test_items),
            "final_clean_unique_sessions": len(all_sessions),
        },
        "new_splits_summary": {
            "dev": {
                "path": "benchmarks/sprint0/eval_dev_clean_100.json",
                "items_count": len(dev_items),
                "sessions_count": len(dev_sessions),
                "sha256": dev_sha256,
                "secret_pii_scan_counts": dev_scan,
            },
            "test": {
                "path": "benchmarks/sprint0/eval_test_clean_50.json",
                "items_count": len(test_items),
                "sessions_count": len(test_sessions),
                "sha256": test_sha256,
                "secret_pii_scan_counts": test_scan,
                "retrieval_executed_on_test": False,
            },
            "cross_split_session_overlap": len(set(dev_sessions) & set(test_sessions)),
        },
        "sample_session_verification": {
            "20261104_065314_75c3f583": {
                "assigned_split": "dev" if "20261104_065314_75c3f583" in dev_sessions else "test",
                "items": [
                    {
                        "query": x["query"],
                        "merged_queries": x["merged_queries"],
                        "primary_target": x["primary_target"],
                        "first_turn_mcp_tool": x["first_turn_mcp_tool"],
                    }
                    for x in merged_by_session.get("20261104_065314_75c3f583", [])
                ],
            },
            "20261017_155032_e8a01bef": {
                "assigned_split": "dev" if "20261017_155032_e8a01bef" in dev_sessions else "test",
                "items": [
                    {
                        "query": x["query"],
                        "merged_queries": x["merged_queries"],
                        "primary_target": x["primary_target"],
                        "first_turn_mcp_tool": x["first_turn_mcp_tool"],
                    }
                    for x in merged_by_session.get("20261017_155032_e8a01bef", [])
                ],
            },
        },
    }

    with open(REPORT_PATH, "w", encoding="utf-8") as f:
        json.dump(report, f, indent=2, ensure_ascii=False)

    print(json.dumps(report["state_db_extraction_funnel"], indent=2))
    print(json.dumps(report["new_splits_summary"], indent=2))
    print(json.dumps(report["sample_session_verification"], indent=2))


if __name__ == "__main__":
    main()
