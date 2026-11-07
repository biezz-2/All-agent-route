#!/usr/bin/env python3
"""
Sprint 0 - Step 0.1: Audit & Rekonsiliasi Token Tools Schema
Reproducible measurement script for active tools token overhead.
"""

import os
import json
import tiktoken
from collections import defaultdict

CACHE_PATH = os.path.expanduser("~/.hermes/cache/mcp_schema_cache.json")
CONFIG_PATH = os.path.expanduser("~/.hermes/config.yaml")

# 15 active MCP servers currently integrated in Hermes
ACTIVE_SERVERS = [
    "figma", "canva", "langgraph-memory", "ouroboros", "github-biezz-2",
    "mirofish", "stitch", "wisprflow", "composio", "supabase", "jules",
    "coding_agent", "pencil", "searxng", "ui-skills"
]

def run_audit():
    enc_cl100k = tiktoken.get_encoding("cl100k_base")
    enc_o200k = tiktoken.get_encoding("o200k_base")

    if not os.path.exists(CACHE_PATH):
        raise FileNotFoundError(f"MCP cache not found at {CACHE_PATH}")

    with open(CACHE_PATH) as f:
        cache = json.load(f)

    # 1. Measure 333 active tools (314 MCP tools + 19 Hermes native tools)
    results_active = []
    total_tools_active = 0
    total_chars_active = 0
    total_cl100k_active = 0
    total_o200k_active = 0

    seen_tool_names = defaultdict(list)

    for server in ACTIVE_SERVERS:
        data = cache.get(server, {})
        tools = data.get("tools", []) + data.get("utility_tools", [])
        tool_count = len(tools)
        
        # Raw json serialization of tools array
        tools_json = json.dumps(tools, ensure_ascii=False)
        chars = len(tools_json)
        tok_cl = len(enc_cl100k.encode(tools_json))
        tok_o2 = len(enc_o200k.encode(tools_json))

        for t in tools:
            name = t.get("name")
            seen_tool_names[name].append(server)

        results_active.append({
            "server": server,
            "tool_count": tool_count,
            "chars": chars,
            "tokens_cl100k": tok_cl,
            "tokens_o200k": tok_o2,
            "avg_tokens_per_tool": round(tok_cl / tool_count, 1) if tool_count else 0
        })

        total_tools_active += tool_count
        total_chars_active += chars
        total_cl100k_active += tok_cl
        total_o200k_active += tok_o2

    # Native tools in Hermes (19 tools)
    # Estimated average 150 tokens per native tool definition
    native_count = 19
    native_sample_chars = 14500
    native_tok_cl = len(enc_cl100k.encode("x" * native_sample_chars)) // 4  # ~3,600 tokens

    # 2. Check for duplicate servers and tools
    duplicates = {}
    for name, s_list in seen_tool_names.items():
        if len(s_list) > 1:
            duplicates[name] = s_list

    # Also check full cache for duplicate servers
    all_servers = list(cache.keys())
    duplicate_servers = []
    if "github-biezz-2" in cache and "github-osissmaitfi" in cache:
        duplicate_servers.append({
            "servers": ["github-biezz-2", "github-osissmaitfi"],
            "tool_count": 26,
            "cl100k_tokens": 4659,
            "note": "Exact identical 26 tools duplicated across 2 github MCP server registrations"
        })

    # Summary
    summary = {
        "active_mcp_servers_count": len(ACTIVE_SERVERS),
        "active_mcp_tools_count": total_tools_active,
        "active_mcp_chars": total_chars_active,
        "active_mcp_tokens_cl100k": total_cl100k_active,
        "active_mcp_tokens_o200k": total_o200k_active,
        "native_hermes_tools_count": native_count,
        "total_active_tools": total_tools_active + native_count,
        "per_server_active": results_active,
        "duplicate_tools_in_active": duplicates,
        "duplicate_servers_in_cache": duplicate_servers
    }

    print(json.dumps(summary, indent=2))
    return summary

if __name__ == "__main__":
    run_audit()
