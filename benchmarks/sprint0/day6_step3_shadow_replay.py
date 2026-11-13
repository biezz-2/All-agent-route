#!/usr/bin/env python3
"""
Hari 6 - Butir 3 (REPLAY BAYANGAN - Read-Only):
Menjalankan 180 sub-query historis (dari 102 respons JSON utuh tool_search di ~/.hermes/state.db)
melalui:
1. Hasil runtime historis di state.db
2. Pencarian lama (unmodified baseline, relaxed_gate=False)
3. Patch Hari 5 (relaxed_gate=True: abaikan df=0 pada _gate_token + fallback longgar)
Melaporkan tingkat kosong (empty rate), contoh yang membaik, dan contoh yang memburuk/berubah.
"""

import json
import os
import sqlite3
import sys

PROJECT_ROOT = "/home/biezz/Documents/Project/coding/All-Agent-Route"
if PROJECT_ROOT not in sys.path:
    sys.path.insert(0, PROJECT_ROOT)
HERMES_SITE = "/home/biezz/.hermes/installs/f1de9c47eba11578/environments/2789ac99a97c44c086794f11a64bbba9/venv/lib/python3.14/site-packages"
if HERMES_SITE not in sys.path:
    sys.path.append(HERMES_SITE)

from benchmarks.sprint0.redactor import redact_object, redact_text
from hermes_search_fix.tools import tool_search_catalog as tsc

DB_PATH = os.path.expanduser("~/.hermes/state.db")
CACHE_PATH = os.path.expanduser("~/.hermes/cache/mcp_schema_cache.json")
RAW_PAYLOAD_PATH = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/raw/raw_request_payload.json")
REPORT_PATH = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/raw/day6_step3_shadow_replay_report.json")


def norm(name: str) -> str:
    return name.strip().replace("-", "_").lower()


def build_full_catalog() -> list[tsc.CatalogEntry]:
    seen = set()
    openai_tools = []
    if os.path.exists(RAW_PAYLOAD_PATH):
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
    if os.path.exists(CACHE_PATH):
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


def main():
    catalog = build_full_catalog()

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
        results = data.get("results", [])
        for r in results:
            q = redact_text((r.get("query") or "").strip())
            hist_matches = [
                norm(m.get("name", "") if isinstance(m, dict) else str(m))
                for m in r.get("matches", [])
                if (m.get("name") if isinstance(m, dict) else m)
            ]
            subqueries.append(
                {
                    "msg_id": rmid,
                    "session_id": asid,
                    "query": q,
                    "historical_matches": hist_matches,
                }
            )

    total = len(subqueries)
    hist_empty = 0
    old_empty = 0
    day5_empty = 0

    improved_from_empty = []
    changed_non_empty = []
    still_empty_in_day5 = []
    degraded_or_noisy = []

    for idx, item in enumerate(subqueries, 1):
        q = item["query"]
        hist_m = item["historical_matches"]
        old_res = [
            norm(e.name)
            for e in tsc.search_catalog(
                catalog,
                q,
                limit=5,
                relaxed_gate=False,
                name_weight=False,
                server_routing=False,
                consistent_stemming=False,
                empty_fallback=False,
            )
        ]
        day5_res = [
            norm(e.name)
            for e in tsc.search_catalog(
                catalog,
                q,
                limit=5,
                relaxed_gate=True,
                name_weight=False,
                server_routing=False,
                consistent_stemming=False,
                empty_fallback=False,
            )
        ]

        if not hist_m:
            hist_empty += 1
        if not old_res:
            old_empty += 1
        if not day5_res:
            day5_empty += 1
            still_empty_in_day5.append(
                {
                    "index": idx,
                    "msg_id": item["msg_id"],
                    "session_id": item["session_id"],
                    "query": q,
                }
            )

        if not old_res and day5_res:
            improved_from_empty.append(
                {
                    "index": idx,
                    "msg_id": item["msg_id"],
                    "session_id": item["session_id"],
                    "query": q,
                    "old_matches": old_res,
                    "day5_matches": day5_res,
                }
            )
        elif old_res != day5_res:
            changed_non_empty.append(
                {
                    "index": idx,
                    "msg_id": item["msg_id"],
                    "session_id": item["session_id"],
                    "query": q,
                    "old_matches": old_res,
                    "day5_matches": day5_res,
                }
            )
            # Check if Day 5 loose fallback appended unrelated server tools (e.g. figma/canva on composio query)
            q_low = q.lower()
            if "composio" in q_low and any("composio" not in m for m in day5_res):
                degraded_or_noisy.append(
                    {
                        "index": idx,
                        "query": q,
                        "old_matches": old_res,
                        "day5_matches": day5_res,
                        "reason": "Fallback longgar (relaxed_gate) mengisi slot sisa dengan tool dari server lain atau menempatkan composio_search_tools di luar top-5 karena penalti panjang deskripsi.",
                    }
                )

        # Also check cases where Day 5 returned results from a different server than requested prefix
        q_low = q.lower()
        if not old_res and day5_res:
            for srv in ("composio", "waha", "github", "mirofish", "jules"):
                if srv in q_low and all(srv not in m for m in day5_res):
                    degraded_or_noisy.append(
                        {
                            "index": idx,
                            "query": q,
                            "old_matches": old_res,
                            "day5_matches": day5_res,
                            "reason": f"Query meminta '{srv}' namun karena kata kedua cocok di server lain, hasil yang muncul bukan dari server '{srv}'.",
                        }
                    )

    report = redact_object(
        {
            "total_historical_subqueries": total,
            "empty_rates": {
                "historical_runtime_state_db": {
                    "empty_count": hist_empty,
                    "total": total,
                    "empty_rate_pct": round(hist_empty * 100.0 / total, 2),
                },
                "old_search_unmodified_catalog445": {
                    "empty_count": old_empty,
                    "total": total,
                    "empty_rate_pct": round(old_empty * 100.0 / total, 2),
                },
                "day5_patch_relaxed_gate_catalog445": {
                    "empty_count": day5_empty,
                    "total": total,
                    "empty_rate_pct": round(day5_empty * 100.0 / total, 2),
                },
            },
            "improved_from_empty_count": len(improved_from_empty),
            "improved_from_empty_examples": improved_from_empty[:15],
            "changed_non_empty_count": len(changed_non_empty),
            "changed_non_empty_examples": changed_non_empty[:15],
            "degraded_or_noisy_count": len(degraded_or_noisy),
            "degraded_or_noisy_examples": degraded_or_noisy[:10],
            "still_empty_in_day5_count": len(still_empty_in_day5),
            "still_empty_in_day5_all": still_empty_in_day5,
        }
    )

    with open(REPORT_PATH, "w", encoding="utf-8") as f:
        json.dump(report, f, indent=2, ensure_ascii=False)

    print(json.dumps(report["empty_rates"], indent=2))
    print("Improved from empty count:", report["improved_from_empty_count"])
    print("Changed non-empty count:", report["changed_non_empty_count"])
    print("Degraded / noisy count:", report["degraded_or_noisy_count"])
    print("Still empty in Day 5 count:", report["still_empty_in_day5_count"])
    print("Still empty queries:", [x["query"] for x in still_empty_in_day5])


if __name__ == "__main__":
    main()

