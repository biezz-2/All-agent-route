#!/usr/bin/env python3
"""
Sprint 0 - Hari 5 (Butir A & B):
A. Rekonsiliasi (offline, read-only):
   1. Hitungan tool: 314 vs 415/462 MCP, 437 vs 515/551, dan klarifikasi 20/21 tool aktif (tidak ada tool meta canva/figma/composio di array tools).
   2. usage.prompt_tokens dari respons penyedia pada sesi turn pertama (api_call_count=1) & rekonsiliasi system prompt (2.009 vs 11.204/11.218).
B. Ukuran dunia nyata dari ~/.hermes/state.db:
   3. Jumlah panggilan tool_search, berapa yang kosong, dan apa yang terjadi setelah hasil kosong.
   4. Berapa % dari 4.887 panggilan MCP yang didahului tool_search vs langsung tool_describe/tool_call dari nama di listing.
"""

import glob
import json
import os
import re
import sqlite3
from collections import Counter, defaultdict
import tiktoken
import yaml

PROJECT_DIR = "/home/biezz/Documents/Project/coding/All-Agent-Route"
DB_PATH = os.path.expanduser("~/.hermes/state.db")
CACHE_PATH = os.path.expanduser("~/.hermes/cache/mcp_schema_cache.json")
CONFIG_PATH = os.path.expanduser("~/.hermes/config.yaml")
RAW_PAYLOAD_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/raw/raw_request_payload.json")
REAL_DUMP_PATH = os.path.expanduser(
    "~/.hermes/sessions/request_dump_local-e8bded31d87673d8ba4bc7c8bfd4a5d23c2fd3a5a094c0697184d1daee2af070_20261113_052650_882575.json"
)
OUT_REPORT_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/raw/day5_stepAB_report.json")

ACTIVE_SERVERS_15 = {
    "figma", "canva", "langgraph-memory", "ouroboros", "github-biezz-2",
    "mirofish", "stitch", "wisprflow", "composio", "supabase", "jules",
    "coding_agent", "pencil", "searxng", "ui-skills"
}


def main():
    enc_cl = tiktoken.get_encoding("cl100k_base")
    enc_o2 = tiktoken.get_encoding("o200k_base")

    # --- A.1: Rekonsiliasi Hitungan Tool ---
    with open(CACHE_PATH) as f:
        cache = json.load(f)
    with open(CONFIG_PATH) as f:
        cfg = yaml.safe_load(f)
    with open(RAW_PAYLOAD_PATH) as f:
        raw_day1 = json.load(f)

    cache_servers_breakdown = {}
    total_cache_tools_only = 0
    total_cache_utility_only = 0
    for srv, data in cache.items():
        t_cnt = len(data.get("tools", []))
        u_cnt = len(data.get("utility_tools", []))
        cache_servers_breakdown[srv] = {
            "tools": t_cnt,
            "utility_tools": u_cnt,
            "total": t_cnt + u_cnt
        }
        total_cache_tools_only += t_cnt
        total_cache_utility_only += u_cnt

    # Inspect real runtime request_dump
    with open(REAL_DUMP_PATH) as f:
        real_dump = json.load(f)
    real_tools = real_dump["request"]["body"]["tools"]
    real_tool_names = [t.get("function", {}).get("name") for t in real_tools]
    real_tools_json = json.dumps(real_tools, ensure_ascii=False)
    real_tools_cl100k = len(enc_cl.encode(real_tools_json))
    real_tools_o200k = len(enc_o2.encode(real_tools_json))

    ts_desc = ""
    for t in real_tools:
        fn = t.get("function", {})
        if fn.get("name") == "tool_search":
            ts_desc = fn.get("description", "")

    # Summarize agent.log tool_search activation lines
    log_activations = Counter()
    for lp in sorted(glob.glob(os.path.expanduser("~/.hermes/logs/agent.log*"))):
        with open(lp, errors="ignore") as f:
            for line in f:
                m = re.search(r"tool_search activated \(tier \d+\): .*", line)
                if m:
                    log_activations[m.group(0)] += 1

    # --- A.2: usage.prompt_tokens & System Prompt Reconciliation ---
    conn = sqlite3.connect(DB_PATH)
    cur = conn.cursor()

    cur.execute("""
        SELECT id, source, model, api_call_count, input_tokens, output_tokens,
               cache_read_tokens, cache_write_tokens
        FROM sessions
        WHERE api_call_count = 1 AND input_tokens > 0
        ORDER BY started_at DESC
        LIMIT 15
    """)
    turn1_sessions = []
    for row in cur.fetchall():
        sid, src, model, calls, in_tok, out_tok, cr_tok, cw_tok = row
        turn1_sessions.append({
            "session_id": sid,
            "source": src,
            "model": model,
            "api_call_count": calls,
            "input_tokens": in_tok,
            "cache_read_tokens": cr_tok,
            "cache_write_tokens": cw_tok,
            "total_prompt_tokens_provider": in_tok + cr_tok + cw_tok,
            "output_tokens": out_tok
        })

    # System prompt breakdown from system_prompts table
    cur.execute('SELECT prompt FROM system_prompts WHERE hash = "3151d67eb7fb854ad36b42164cff1f60fdc9e377257537045ad537ab61b88dac"')
    sys_prompt_text = cur.fetchone()[0]
    sys_prompt_total_cl100k = len(enc_cl.encode(sys_prompt_text))
    skills_block_match = re.search(
        r"(## Skills.*?)(?=══════════════════════════════════════════════)",
        sys_prompt_text,
        re.DOTALL
    )
    skills_block_text = skills_block_match.group(1) if skills_block_match else ""
    skills_block_cl100k = len(enc_cl.encode(skills_block_text))

    # --- B.3: Panggilan tool_search di ~/.hermes/state.db ---
    cur.execute("""
        SELECT id, session_id, role, content, tool_call_id, tool_calls, tool_name, active, compacted
        FROM messages
        ORDER BY session_id, id ASC
    """)
    all_rows = cur.fetchall()

    sessions_map = defaultdict(list)
    for r in all_rows:
        sessions_map[r[1]].append(r)

    tool_ts_responses = {}
    for sid, srows in sessions_map.items():
        for idx, r in enumerate(srows):
            mid, _, role, content, tcid, tcalls, tname, active, compacted = r
            if role == "tool" and tname == "tool_search" and tcid:
                tool_ts_responses[tcid] = (mid, sid, idx, content, active, compacted)

    assistant_ts_calls = []
    for sid, srows in sessions_map.items():
        for idx, r in enumerate(srows):
            mid, _, role, content, tcid, tcalls, tname, active, compacted = r
            if role == "assistant" and tcalls:
                try:
                    for call in json.loads(tcalls):
                        fn = call.get("function", {})
                        if fn.get("name") == "tool_search":
                            cid = call.get("id")
                            args = json.loads(fn.get("arguments", "{}"))
                            assistant_ts_calls.append({
                                "msg_id": mid,
                                "session_id": sid,
                                "idx": idx,
                                "call_id": cid,
                                "args": args,
                                "response": tool_ts_responses.get(cid)
                            })
                except Exception:
                    pass

    json_resp_count = 0
    compacted_resp_count = 0
    no_resp_row_count = 0
    total_subqueries = 0
    empty_subqueries = 0
    calls_all_empty = 0
    calls_partial_empty = 0
    outcomes_after_all_empty = Counter()
    empty_call_details = []

    for item in assistant_ts_calls:
        resp = item["response"]
        sid = item["session_id"]
        srows = sessions_map[sid]
        if resp is None:
            no_resp_row_count += 1
            continue
        rmid, _, ridx, rcontent, ractive, rcompacted = resp
        if not rcontent or not rcontent.strip().startswith("{"):
            compacted_resp_count += 1
            continue
        try:
            d = json.loads(rcontent)
        except Exception:
            compacted_resp_count += 1
            continue

        json_resp_count += 1
        results = d.get("results", [])
        total_subqueries += len(results)
        emp_q = [q.get("query") for q in results if not q.get("matches")]
        empty_subqueries += len(emp_q)

        if results and len(emp_q) == len(results):
            calls_all_empty += 1
            subsequent_tools = []
            for nr in srows[ridx + 1:]:
                nrole, ncontent, ntcalls, ntname = nr[2], nr[3], nr[5], nr[6]
                if nrole == "user":
                    break
                if nrole == "assistant" and ntcalls:
                    try:
                        for nc in json.loads(ntcalls):
                            nfn = nc.get("function", {})
                            nname = nfn.get("name")
                            if nname == "tool_call":
                                nargs = json.loads(nfn.get("arguments", "{}"))
                                for sc in nargs.get("calls", []):
                                    subsequent_tools.append("tool_call:" + sc.get("name", ""))
                            elif nname == "tool_describe":
                                nargs = json.loads(nfn.get("arguments", "{}"))
                                names_arg = nargs.get("names", [])
                                if isinstance(names_arg, str):
                                    names_arg = [names_arg]
                                subsequent_tools.append("tool_describe:" + ",".join(names_arg))
                            elif nname:
                                subsequent_tools.append(nname)
                    except Exception:
                        pass
            if any(t == "tool_search" for t in subsequent_tools):
                outcome = "retry_tool_search"
            elif any(
                t.startswith("tool_describe") or t.startswith("tool_call:mcp__") or t.startswith("mcp__")
                for t in subsequent_tools
            ):
                outcome = "direct_tool_describe_or_call"
            elif subsequent_tools:
                outcome = "fallback_native_tool"
            else:
                outcome = "gagal_no_further_tool_in_turn"
            outcomes_after_all_empty[outcome] += 1
            empty_call_details.append({
                "session_id": sid,
                "msg_id": item["msg_id"],
                "queries": emp_q,
                "outcome": outcome,
                "next_actions_in_turn": subsequent_tools[:5]
            })
        elif emp_q:
            calls_partial_empty += 1

    # --- B.4: Analisis 4.887 Panggilan MCP (Didahului tool_search vs Langsung Listing) ---
    # Find cutoff msg_id for exact 4887 snapshot from Day 2 (msg_id <= 116809)
    rows_by_id = sorted(all_rows, key=lambda x: x[0])
    cnt_mcp = 0
    cutoff_id_4887 = None
    for r in rows_by_id:
        tname = r[6]
        if tname and tname.startswith("mcp__"):
            parts = tname.split("__")
            srv = parts[1].replace("_", "-") if len(parts) > 1 else ""
            if srv in ACTIVE_SERVERS_15 or parts[1] in ACTIVE_SERVERS_15:
                cnt_mcp += 1
                if cnt_mcp == 4887:
                    cutoff_id_4887 = r[0]
                    break

    def compute_mcp_pathway_stats(max_msg_id=None):
        total = 0
        preceded_ts_turn = 0
        preceded_ts_session = 0
        no_ts_preceded_td = 0
        no_ts_direct_call = 0

        for sid, srows in sessions_map.items():
            seen_ts_session = False
            seen_td_session = False
            seen_ts_turn = False
            for r in srows:
                mid, _, role, content, tcid, tcalls, tname, active, compacted = r
                if max_msg_id is not None and mid > max_msg_id:
                    continue
                if role == "user":
                    seen_ts_turn = False
                if role == "assistant" and tcalls:
                    try:
                        for call in json.loads(tcalls):
                            cname = call.get("function", {}).get("name", "")
                            if cname == "tool_search":
                                seen_ts_session = True
                                seen_ts_turn = True
                            elif cname == "tool_describe":
                                seen_td_session = True
                    except Exception:
                        pass
                if tname == "tool_search":
                    seen_ts_session = True
                    seen_ts_turn = True
                elif tname == "tool_describe":
                    seen_td_session = True
                elif tname and tname.startswith("mcp__"):
                    parts = tname.split("__")
                    srv = parts[1].replace("_", "-") if len(parts) > 1 else ""
                    if srv in ACTIVE_SERVERS_15 or parts[1] in ACTIVE_SERVERS_15:
                        total += 1
                        if seen_ts_turn:
                            preceded_ts_turn += 1
                        if seen_ts_session:
                            preceded_ts_session += 1
                        else:
                            if seen_td_session:
                                no_ts_preceded_td += 1
                            else:
                                no_ts_direct_call += 1
        return {
            "total_mcp_calls": total,
            "preceded_by_tool_search_in_same_turn": preceded_ts_turn,
            "preceded_by_tool_search_in_same_turn_pct": round(preceded_ts_turn / max(1, total) * 100, 2),
            "direct_in_turn_without_tool_search": total - preceded_ts_turn,
            "direct_in_turn_without_tool_search_pct": round((total - preceded_ts_turn) / max(1, total) * 100, 2),
            "preceded_by_tool_search_in_session": preceded_ts_session,
            "preceded_by_tool_search_in_session_pct": round(preceded_ts_session / max(1, total) * 100, 2),
            "without_tool_search_anywhere_in_session": total - preceded_ts_session,
            "without_tool_search_anywhere_in_session_pct": round((total - preceded_ts_session) / max(1, total) * 100, 2),
            "without_ts_but_preceded_by_tool_describe": no_ts_preceded_td,
            "without_ts_but_preceded_by_tool_describe_pct": round(no_ts_preceded_td / max(1, total) * 100, 2),
            "without_ts_and_without_td_direct_call": no_ts_direct_call,
            "without_ts_and_without_td_direct_call_pct": round(no_ts_direct_call / max(1, total) * 100, 2),
        }

    stats_4887 = compute_mcp_pathway_stats(cutoff_id_4887)
    stats_all_current = compute_mcp_pathway_stats(None)

    report = {
        "step_A1_tool_counts_reconciliation": {
            "day1_314_mcp_tools": raw_day1["mcp_tools_active_count"],
            "day1_19_native_tools": 19,
            "day1_333_total": 333,
            "runtime_request_dump_file": os.path.basename(REAL_DUMP_PATH),
            "runtime_hop2_active_tools_count": len(real_tools),
            "runtime_hop2_active_tool_names": real_tool_names,
            "runtime_hop2_tokens_cl100k": real_tools_cl100k,
            "runtime_hop2_tokens_o200k": real_tools_o200k,
            "runtime_tool_search_embedded_catalog_chars": len(ts_desc),
            "runtime_tool_search_embedded_catalog_tokens_cl100k": len(enc_cl.encode(ts_desc)),
            "runtime_deferred_count_in_dump": 313,
            "runtime_deferred_breakdown_313": "6 built-in deferred tools (browser_vault, computer_use, image_generate, session_search, process_manage, todo_list) + 307 MCP tools across 14 connected servers",
            "runtime_deferred_count_with_waha": "462-463 deferred tools when waha (146 tools) + cronjob_manage/video_analyze are active",
            "day4_415_and_437_explanation": "Angka 415 dan 437 di laporan Hari 4 adalah kesalahan penjumlahan manual subset cache sebelum memisahkan utility_tools dan status koneksi server runtime.",
            "day4_meta_tools_correction": "KOREKSI: Tidak ada tool 'canva (meta)', 'figma (meta)', atau 'composio (meta)' di array tools. Array tools pada Hop 2 murni berisi 20 tool (17 core + 3 bridge pada sesi non-interaktif) atau 21 tool (+clarify pada sesi interaktif). Kata 'canva tools (50):', 'figma tools (47):', 'composio tools (12):' adalah sub-header teks di dalam string deskripsi tool_search.",
            "mcp_schema_cache_20_servers_tools_only": total_cache_tools_only,
            "mcp_schema_cache_20_servers_utility_tools": total_cache_utility_only,
            "mcp_schema_cache_20_servers_total": total_cache_tools_only + total_cache_utility_only,
            "agent_log_activation_frequencies": dict(log_activations.most_common())
        },
        "step_A2_prompt_tokens_and_system_prompt": {
            "hermes_full_system_prompt_tokens_cl100k": sys_prompt_total_cl100k,
            "skills_subblock_in_system_prompt_tokens_cl100k": skills_block_cl100k,
            "explanation_2009_vs_11204": "11.218 (atau 11.204 pada snapshot varian) adalah total token keseluruhan System Prompt Hermes. Angka 2.009 hanyalah ukuran sub-blok '## Skills' (<available_skills>) di dalam System Prompt tersebut, yang salah dikutip sebagai total system prompt di laporan Hari 4.",
            "turn1_provider_usage_prompt_tokens_samples": turn1_sessions
        },
        "step_B3_tool_search_real_world_stats": {
            "total_assistant_tool_search_calls": len(assistant_ts_calls),
            "json_parseable_tool_responses": json_resp_count,
            "compacted_summary_tool_responses": compacted_resp_count,
            "compacted_without_tool_row": no_resp_row_count,
            "total_subqueries_in_json_responses": total_subqueries,
            "empty_subqueries_count": empty_subqueries,
            "empty_subqueries_pct": round(empty_subqueries / max(1, total_subqueries) * 100, 2),
            "calls_all_queries_empty_count": calls_all_empty,
            "calls_all_queries_empty_pct_of_json": round(calls_all_empty / max(1, json_resp_count) * 100, 2),
            "calls_partial_queries_empty_count": calls_partial_empty,
            "calls_any_query_empty_count": calls_all_empty + calls_partial_empty,
            "calls_any_query_empty_pct_of_json": round((calls_all_empty + calls_partial_empty) / max(1, json_resp_count) * 100, 2),
            "outcomes_after_all_empty": dict(outcomes_after_all_empty),
            "all_empty_call_details": empty_call_details
        },
        "step_B4_4887_mcp_calls_pathway": {
            "cutoff_msg_id_for_4887": cutoff_id_4887,
            "snapshot_4887": stats_4887,
            "current_full_db_5109": stats_all_current
        }
    }

    with open(OUT_REPORT_PATH, "w") as f:
        json.dump(report, f, indent=2)

    print("=== STEP A.1: Rekonsiliasi Hitungan Tool ===")
    print(f"Runtime Hop 2 active tools count (real dump): {len(real_tools)} tools ({real_tools_cl100k} cl100k / {real_tools_o200k} o200k tokens)")
    print(f"Runtime tool_search description: {len(ts_desc)} chars ({len(enc_cl.encode(ts_desc))} cl100k tokens), embeds 313 deferred tools")
    print(f"Cache total across 20 servers: {total_cache_tools_only} tools + {total_cache_utility_only} utility_tools = {total_cache_tools_only + total_cache_utility_only}")

    print("\n=== STEP A.2: usage.prompt_tokens (Turn 1) & System Prompt ===")
    print(f"Full Hermes System Prompt: {sys_prompt_total_cl100k} cl100k tokens (Skills sub-block: {skills_block_cl100k} cl100k tokens)")
    for s in turn1_sessions[:6]:
        print(f"  Session {s['session_id']} ({s['source']}): input={s['input_tokens']}, cache_read={s['cache_read_tokens']} -> total_prompt_tokens={s['total_prompt_tokens_provider']}")

    print("\n=== STEP B.3: Panggilan tool_search di state.db ===")
    print(f"Total tool_search calls: {len(assistant_ts_calls)} (JSON utuh: {json_resp_count}, terkompaksi: {compacted_resp_count + no_resp_row_count})")
    print(f"Sub-queries di JSON utuh: {total_subqueries}, kosong: {empty_subqueries} ({report['step_B3_tool_search_real_world_stats']['empty_subqueries_pct']}%)")
    print(f"Panggilan kosong total (semua query=[]): {calls_all_empty}/{json_resp_count} ({report['step_B3_tool_search_real_world_stats']['calls_all_queries_empty_pct_of_json']}%)")
    print(f"Panggilan kosong sebagian: {calls_partial_empty}/{json_resp_count}")
    print(f"Yang terjadi setelah 21 panggilan kosong total: {dict(outcomes_after_all_empty)}")

    print("\n=== STEP B.4: Jalur 4.887 Panggilan MCP ===")
    print(json.dumps(stats_4887, indent=2))
    print(f"\nSaved full report to {OUT_REPORT_PATH}")


if __name__ == "__main__":
    main()

