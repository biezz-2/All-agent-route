#!/usr/bin/env python3
"""
Sprint 0 - Step 0.4: Definisi Profil Lengan B per Kategori Tugas
Menghitung total token tool untuk setiap profil statis tanpa LLM call.
Memvalidasi apakah profil statis memenuhi ambang batas <= 45K token.
"""

import json
import os
import tiktoken

PROJECT_DIR = "/home/biezz/Documents/Project/coding/All-Agent-Route"
PAYLOAD_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/raw/raw_request_payload.json")
CACHE_PATH = os.path.expanduser("~/.hermes/cache/mcp_schema_cache.json")
NATIVE_TOKENS_EST = 3600  # 19 tools native Hermes

def main():
    enc = tiktoken.get_encoding("cl100k_base")

    with open(PAYLOAD_PATH) as f:
        data = json.load(f)
    active_tools = data["mcp_tools_active"]

    # Map server to list of tool schemas
    server_tools = {}
    for t in active_tools:
        srv = t.get("server", "unknown")
        if srv not in server_tools:
            server_tools[srv] = []
        server_tools[srv].append(t)

    # In case waha or others are from cache
    with open(CACHE_PATH) as f:
        cache = json.load(f)

    def get_server_tokens(srv_name):
        if srv_name in server_tools:
            tools = server_tools[srv_name]
            return len(enc.encode(json.dumps(tools))), len(tools)
        elif srv_name in cache and "tools" in cache[srv_name]:
            tools = cache[srv_name]["tools"]
            return len(enc.encode(json.dumps(tools))), len(tools)
        return 0, 0

    profiles = {
        "Profile B1: Coding & Refactoring": [
            "jules", "github-biezz-2", "coding_agent", "langgraph-memory", "searxng"
        ],
        "Profile B2: DevOps & Cloud Infrastructure": [
            "supabase", "composio", "github-biezz-2", "jules", "searxng"
        ],
        "Profile B3: UI/UX & Visual Design (Figma + Stitch)": [
            "figma", "stitch", "pencil", "ui-skills"
        ],
        "Profile B4: Marketing & Canva Creative": [
            "canva", "stitch", "pencil", "ui-skills"
        ],
        "Profile B5: Multi-Agent Simulation & Research (Mirofish)": [
            "mirofish", "ouroboros", "langgraph-memory", "searxng"
        ],
        "Profile B6: Messaging & Social Automation (Waha + Wisprflow)": [
            "wisprflow", "composio", "waha"
        ]
    }

    results = []
    print("=== PROFIL LENGAN B PER KATEGORI TUGAS ===")
    print(f"| Profil | Daftar Server MCP | Jml Tool MCP | Token MCP | Token Total (+19 Native ~3.6K) | Target <= 45K |")
    print(f"| :--- | :--- | :---: | :---: | :---: | :---: |")

    for pname, srvs in profiles.items():
        p_mcp_tokens = 0
        p_mcp_tools = 0
        for s in srvs:
            tok, tcnt = get_server_tokens(s)
            p_mcp_tokens += tok
            p_mcp_tools += tcnt
        
        total_tok = p_mcp_tokens + NATIVE_TOKENS_EST
        status = "MEMENUHI (<=45K)" if total_tok <= 45000 else "MELEBIHI (>45K)"
        results.append({
            "profile": pname,
            "servers": srvs,
            "mcp_tool_count": p_mcp_tools,
            "mcp_tokens": p_mcp_tokens,
            "total_tokens_with_native": total_tok,
            "status_45k": status
        })
        srv_str = ", ".join(f"`{s}`" for s in srvs)
        print(f"| {pname} | {srv_str} | {p_mcp_tools} | {p_mcp_tokens:,} | {total_tok:,} | **{status}** |")

    out_file = os.path.join(PROJECT_DIR, "benchmarks/sprint0/raw/arm_b_profiles.json")
    with open(out_file, "w") as f:
        json.dump(results, f, indent=2)
    print(f"\nProfil tersimpan ke: {out_file}")

if __name__ == "__main__":
    main()
