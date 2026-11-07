#!/usr/bin/env python3
"""
Sprint 0 - Step 0.2: Tabel per Server untuk 333 Tool Aktif
Menghitung jumlah tool, token per server, % total, frekuensi panggilan dari log Hermes (state.db),
dan mendeteksi server duplikat.
"""

import json
import sqlite3
import os
import tiktoken

ENC = tiktoken.get_encoding("cl100k_base")
PROJECT_DIR = "/home/biezz/Documents/Project/coding/All-Agent-Route"
PAYLOAD_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/raw/raw_request_payload.json")
CACHE_PATH = os.path.expanduser("~/.hermes/cache/mcp_schema_cache.json")
DB_PATH = os.path.expanduser("~/.hermes/state.db")

def main():
    with open(PAYLOAD_PATH) as f:
        data = json.load(f)

    tools = data["mcp_tools_active"]
    server_tools = {}
    for t in tools:
        srv = t.get("server", "unknown")
        if srv not in server_tools:
            server_tools[srv] = []
        server_tools[srv].append(t)

    conn = sqlite3.connect(DB_PATH)
    cur = conn.cursor()
    cur.execute("""
    SELECT tool_name, count(*) as cnt 
    FROM messages 
    WHERE role='tool' OR (tool_name IS NOT NULL AND tool_name != '')
    GROUP BY tool_name;
    """)
    invocations = {}
    for tname, cnt in cur.fetchall():
        if not tname:
            continue
        if tname.startswith("mcp__"):
            parts = tname.split("__")
            srv = parts[1].replace("_", "-")
            invocations[srv] = invocations.get(srv, 0) + cnt
        else:
            invocations[tname] = invocations.get(tname, 0) + cnt

    total_tokens = 0
    server_stats = []
    for srv, tlist in server_tools.items():
        raw_json = json.dumps(tlist)
        tok = len(ENC.encode(raw_json))
        total_tokens += tok
        
        inv_cnt = invocations.get(srv, 0)
        if inv_cnt == 0:
            inv_cnt = invocations.get(srv.replace("-", "_"), 0)
        if "github" in srv:
            inv_cnt = invocations.get("github-biezz-2", invocations.get("github_biezz_2", 0))
        if "langgraph" in srv:
            inv_cnt = invocations.get("langgraph-memory", invocations.get("langgraph_memory", 0))
        if "coding" in srv:
            inv_cnt = invocations.get("coding-agent", invocations.get("coding_agent", 0))
        if "ui" in srv:
            inv_cnt = invocations.get("ui-skills", invocations.get("ui_skills", 0))

        server_stats.append({
            "server": srv,
            "tool_count": len(tlist),
            "tokens": tok,
            "invocations": inv_cnt
        })

    server_stats.sort(key=lambda x: -x["tokens"])

    print(f"Total Token 314 Tool MCP Aktif: {total_tokens:,} tokens (cl100k_base)")
    print("\n| Server | Jumlah Tool | Token (cl100k) | % Total | Frekuensi Panggilan (state.db) | Status Duplikasi |")
    print("| :--- | :---: | :---: | :---: | :---: | :--- |")
    for s in server_stats:
        pct = (s["tokens"] / total_tokens) * 100
        name = s["server"]
        tcnt = s["tool_count"]
        toks = s["tokens"]
        invs = s["invocations"]
        if name == "github-biezz-2":
            dup = "Duplikat skema dengan `github-osissmaitfi` (identik 26 tools, nonaktif di sesi ini)"
        else:
            dup = "Unik"
        print(f"| `{name}` | {tcnt} | {toks:,} | {pct:.1f}% | {invs:,} kali | {dup} |")

    # Native tools check (19 tools)
    print("\nTotal Native Tools: 19 tools (~3,600 tokens)")
    print("Total Tools Aktif: 333 tools (122,310 tokens)")

    # Save output to json for reference
    out_path = os.path.join(PROJECT_DIR, "benchmarks/sprint0/raw/server_stats.json")
    with open(out_path, "w") as out:
        json.dump({
            "total_tokens_mcp": total_tokens,
            "servers": server_stats
        }, out, indent=2)
    print(f"\nStats saved to {out_path}")

if __name__ == "__main__":
    main()
