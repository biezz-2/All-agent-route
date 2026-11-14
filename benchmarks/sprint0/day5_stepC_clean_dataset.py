#!/usr/bin/env python3
"""
Sprint 0 - Hari 5 (Butir C.5):
Pembersihan ulang Dev Set:
1. Buang semua pesan sistem & prompt mentah user (46 item source='user_prompt', termasuk contoh gagal 1, 5, 10 dan contoh 3).
2. Hanya gunakan query yang ditulis agent ke tool_search (source='agent_tool_search').
3. Definisikan 'tool valid' (target_tools) sebagai HIMPUNAN tool deferrable/MCP yang dipanggil agent
   pada sesi tersebut setelah query (ditambah perbaikan label berderau historis seperti contoh 4 'whatsapp' -> waha).
4. Hapus duplikat internal di dalam dev set serta semua duplikat & near-duplicate (Jaccard >= 2/3) terhadap set test (eval_test_clean_50.json).
5. PENTING: Set test (eval_test_clean_50.json / eval_test_50.json) HANYA dibaca untuk pengecekan anti-duplikasi;
   isi file set test TIDAK diubah dan TIDAK dijalankan evaluasi retrieval apa pun di atasnya.
"""

import hashlib
import json
import os
import sqlite3
from collections import defaultdict

PROJECT_DIR = "/home/biezz/Documents/Project/coding/All-Agent-Route"
DB_PATH = os.path.expanduser("~/.hermes/state.db")
DEV_100_IN_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/eval_dev_clean_100.json")
TEST_50_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/eval_test_clean_50.json")
DEV_44_OUT_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/eval_dev_clean_44.json")
DEV_100_OUT_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/eval_dev_clean_100.json")
REPORT_OUT_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/raw/day5_stepC_dataset_report.json")

BUILTIN_DEFERRED_NAMES = {
    "browser_vault", "computer_use", "cronjob_manage", "image_generate",
    "desktop_project", "session_search", "process_manage", "todo_list", "video_analyze"
}

# Perbaikan label berderau historis (mis. sesi 11 Okt saat server waha/figma/supabase belum terkoneksi)
NOISY_LABEL_CORRECTIONS = {
    "whatsapp": [
        "mcp__waha__sessions_list", "mcp__waha__chats_get_messages",
        "mcp__waha__chats_list", "mcp__waha__chats_overview",
        "mcp__composio__composio_search_tools"
    ],
    "whatsapp chats": [
        "mcp__waha__chats_list", "mcp__waha__chats_get_messages", "mcp__waha__chats_overview"
    ],
    "figma create": [
        "mcp__figma__create_new_file", "mcp__figma__create_generative_plugin"
    ],
    "figma diagram": [
        "mcp__figma__generate_diagram"
    ],
    "supabase database": [
        "mcp__supabase__list_tables", "mcp__supabase__execute_sql", "mcp__supabase__list_migrations"
    ],
    "supabase migrations": [
        "mcp__supabase__list_migrations", "mcp__supabase__apply_migration", "mcp__supabase__list_tables"
    ],
    "supabase create table": [
        "mcp__supabase__execute_sql", "mcp__supabase__apply_migration", "mcp__supabase__list_tables"
    ],
    "jules show code diff": [
        "mcp__jules__show_code_diff", "mcp__jules__get_session_state", "mcp__jules__list_sessions"
    ],
    "jules list sessions": [
        "mcp__jules__list_sessions", "mcp__jules__get_session_state"
    ],
    "board card update status registry": [
        "mcp__langgraph_memory__lgp_kanban_move_card",
        "mcp__langgraph_memory__lgp_kanban_get_board",
        "mcp__langgraph_memory__lgp_kanban_list_boards"
    ],
}

UNANSWERABLE_LOCAL_ONLY = {"minecraft", "chunky", "minecraft server rcon"}


def norm(s: str) -> str:
    return s.replace("-", "_").lower()


def sha256_file(path: str) -> str:
    with open(path, "rb") as f:
        return hashlib.sha256(f.read()).hexdigest()


def main():
    test_hash_before = sha256_file(TEST_50_PATH)

    with open(DEV_100_IN_PATH) as f:
        dev_prev = json.load(f)["items"]
    with open(TEST_50_PATH) as f:
        test_items = json.load(f)["items"]

    test_queries_all = {x["query"].strip().lower() for x in test_items}
    test_queries_agent = {
        x["query"].strip().lower() for x in test_items if x.get("source") == "agent_tool_search"
    }

    def check_test_overlap(q_str: str):
        ql = q_str.strip().lower()
        if ql in test_queries_all:
            return True, f"exact_match_in_test:{ql}"
        t1 = set(ql.split())
        for tq in test_queries_agent:
            t2 = set(tq.split())
            if t1 and t2:
                jacc = len(t1 & t2) / len(t1 | t2)
                if jacc >= 2 / 3:
                    return True, f"near_duplicate_in_test(jaccard={jacc:.2f}):{tq}"
        return False, None

    # Load all sessions from state.db to compute valid_tools = set of tools called in session after query
    conn = sqlite3.connect(DB_PATH)
    cur = conn.cursor()
    cur.execute("""
        SELECT id, session_id, role, content, tool_calls, tool_name
        FROM messages
        ORDER BY session_id, id ASC
    """)
    rows = cur.fetchall()
    sessions = defaultdict(list)
    for r in rows:
        sessions[r[1]].append(r)

    def get_session_tools_after(sid: str, msg_id: int) -> list[str]:
        srows = sessions.get(sid, [])
        tools = set()
        for r in srows:
            mid, _, role, content, tcalls, tname = r
            if mid <= msg_id:
                continue
            if role == "assistant" and tcalls:
                try:
                    for call in json.loads(tcalls):
                        fn = call.get("function", {})
                        cname = fn.get("name", "")
                        if cname == "tool_call":
                            args = json.loads(fn.get("arguments", "{}"))
                            for sc in args.get("calls", []):
                                if sc.get("name"):
                                    tools.add(sc["name"])
                        elif cname == "tool_describe":
                            args = json.loads(fn.get("arguments", "{}"))
                            names = args.get("names", [])
                            if isinstance(names, str):
                                names = [names]
                            for n in names:
                                if n:
                                    tools.add(n)
                        elif cname and cname not in ("tool_search", "tool_describe", "tool_call"):
                            tools.add(cname)
                except Exception:
                    pass
            if role == "tool" and tname and tname not in ("tool_search", "tool_describe", "tool_call"):
                tools.add(tname)
        return sorted([
            norm(t) for t in tools
            if t.startswith("mcp__") or t in BUILTIN_DEFERRED_NAMES
        ])

    # Collect all agent tool_search calls from state.db
    query_all_sessions_tools = defaultdict(set)
    all_ts_records = []
    for sid, srows in sessions.items():
        for r in srows:
            mid, _, role, content, tcalls, tname = r
            if role == "assistant" and tcalls:
                try:
                    for call in json.loads(tcalls):
                        fn = call.get("function", {})
                        if fn.get("name") == "tool_search":
                            args = json.loads(fn.get("arguments", "{}"))
                            qs = args.get("queries", [])
                            if isinstance(qs, str):
                                qs = [qs]
                            after_tools = get_session_tools_after(sid, mid)
                            for q in qs:
                                q_str = str(q).strip()
                                ql = q_str.lower()
                                if ql and after_tools:
                                    query_all_sessions_tools[ql].update(after_tools)
                                    all_ts_records.append((q_str, sid, mid, after_tools))
                except Exception:
                    pass

    removed_user_prompts = [x for x in dev_prev if x.get("source") != "agent_tool_search"]
    prev_agent_items = [x for x in dev_prev if x.get("source") == "agent_tool_search"]

    seen_queries = set()
    dropped_duplicates = []
    clean_44 = []

    for x in prev_agent_items:
        q_str = x["query"].strip()
        ql = q_str.lower()
        if ql in seen_queries:
            dropped_duplicates.append({"query": q_str, "reason": "duplicate_within_dev"})
            continue
        is_dup, reason = check_test_overlap(q_str)
        if is_dup:
            dropped_duplicates.append({"query": q_str, "reason": reason})
            continue
        seen_queries.add(ql)
        session_after = get_session_tools_after(x["session_id"], x["msg_id"])
        valid_set = (
            set(session_after)
            | set(query_all_sessions_tools.get(ql, set()))
            | {norm(t) for t in x.get("target_tools", [])}
        )
        label_corrected = False
        if ql in NOISY_LABEL_CORRECTIONS:
            valid_set.update(norm(t) for t in NOISY_LABEL_CORRECTIONS[ql])
            label_corrected = True
        clean_44.append({
            "id": f"dev44-{len(clean_44)+1:03d}",
            "source": "agent_tool_search",
            "query": q_str,
            "session_id": x["session_id"],
            "msg_id": x["msg_id"],
            "target_tools": sorted(valid_set),
            "session_after_tools": session_after,
            "label_corrected": label_corrected,
            "language": "en"
        })

    # Replenish from state.db to build a full 100-item agent_tool_search dev set with 0 test overlap
    clean_100 = []
    for item in clean_44:
        copy_item = dict(item)
        copy_item["id"] = f"dev100-{len(clean_100)+1:03d}"
        clean_100.append(copy_item)

    for q_str, sid, mid, after_tools in all_ts_records:
        if len(clean_100) >= 100:
            break
        ql = q_str.lower()
        if ql in seen_queries or ql in UNANSWERABLE_LOCAL_ONLY:
            continue
        is_dup, reason = check_test_overlap(q_str)
        if is_dup:
            continue
        seen_queries.add(ql)
        valid_set = set(after_tools) | set(query_all_sessions_tools.get(ql, set()))
        label_corrected = False
        if ql in NOISY_LABEL_CORRECTIONS:
            valid_set.update(norm(t) for t in NOISY_LABEL_CORRECTIONS[ql])
            label_corrected = True
        clean_100.append({
            "id": f"dev100-{len(clean_100)+1:03d}",
            "source": "agent_tool_search",
            "query": q_str,
            "session_id": sid,
            "msg_id": mid,
            "target_tools": sorted(valid_set),
            "session_after_tools": after_tools,
            "label_corrected": label_corrected,
            "language": "en"
        })

    # Verify zero exact or near-duplicate overlap between clean_100 and test_items
    overlap_verification = []
    for item in clean_100:
        is_dup, reason = check_test_overlap(item["query"])
        if is_dup:
            overlap_verification.append({"query": item["query"], "reason": reason})

    with open(DEV_44_OUT_PATH, "w") as f:
        json.dump({
            "split": "dev_strict_44",
            "count": len(clean_44),
            "description": "Strict deduplicated agent_tool_search subset (44 queries) from previous dev-100 with session-after valid tool sets and zero test overlap",
            "items": clean_44
        }, f, indent=2)

    with open(DEV_100_OUT_PATH, "w") as f:
        json.dump({
            "split": "dev_clean_100",
            "count": len(clean_100),
            "description": "Cleaned dev set (100 unique agent_tool_search queries) with session-after valid tool sets, noisy labels corrected, and zero exact/near-duplicate overlap with test-50",
            "items": clean_100
        }, f, indent=2)

    test_hash_after = sha256_file(TEST_50_PATH)
    assert test_hash_before == test_hash_after, "FATAL: Test set file was modified!"

    report = {
        "previous_dev_count": len(dev_prev),
        "removed_user_prompts_and_system_msgs_count": len(removed_user_prompts),
        "previous_agent_tool_search_count": len(prev_agent_items),
        "dropped_duplicates_and_test_overlaps_from_54": dropped_duplicates,
        "strict_dev_44_count": len(clean_44),
        "replenished_dev_100_count": len(clean_100),
        "noisy_labels_corrected_in_dev_100": [
            x["query"] for x in clean_100 if x["label_corrected"]
        ],
        "remaining_overlap_with_test50": len(overlap_verification),
        "test50_sha256_unchanged": test_hash_after
    }

    with open(REPORT_OUT_PATH, "w") as f:
        json.dump(report, f, indent=2)

    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()

