#!/usr/bin/env python3
"""
A8: Build data/catalog_manifest.json — pin the tool catalog used by the
evaluation pipeline.

Context
-------
`benchmarks/sprint0/day6_step3_shadow_replay.py::build_full_catalog()` builds
the catalog UNPINNED from:
  1. ALL of `~/.hermes/cache/mcp_schema_cache.json` (every server key, including
     inactive/stale ones such as waha, termul, openrig, graphiti,
     davinci-resolve, github-osissmaitfi), and
  2. `mcp_tools_active` from `benchmarks/sprint0/raw/raw_request_payload.json`,
  3. 7 hardcoded core tools.

This script pins only the ACTIVE server subset: servers present in
`mcp_tools_active` of the raw request payload snapshot (the same snapshot the
eval replay consumed). Cache-only server keys are recorded as inactive.
`~/.hermes/state.db` and `~/.hermes/logs/agent.log` were consulted read-only
for cross-checking; neither is hashed into the manifest.

Output: data/catalog_manifest.json containing
  - sha256 of every source file consumed,
  - total canonical catalog tool count,
  - active server list with per-server tool counts,
  - canonical serialized catalog sha256 (sorted keys, compact separators),
  - build timestamp and provenance notes.

Run:  python3 scripts/build_catalog_manifest.py
"""

import hashlib
import json
import os
from datetime import datetime, timezone

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
# Same absolute paths used by day6_step3_shadow_replay.py (identical copies
# verified via sha256 between main repo and this worktree).
RAW_PAYLOAD_PATH = os.path.join(REPO_ROOT, "benchmarks/sprint0/raw/raw_request_payload.json")
CACHE_PATH = os.path.expanduser("~/.hermes/cache/mcp_schema_cache.json")
AGENT_LOG_PATH = os.path.expanduser("~/.hermes/logs/agent.log")
STATE_DB_PATH = os.path.expanduser("~/.hermes/state.db")
OUT_PATH = os.path.join(REPO_ROOT, "data/catalog_manifest.json")

CORE_TOOLS = [
    "cronjob_manage",
    "process_manage",
    "browser_wait",
    "mixture_of_agents",
    "tts_speak",
    "vision_analyze",
    "session_search",
]


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def norm(name):
    return name.strip().replace("-", "_").lower()


def canonical_json(obj):
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def main():
    with open(RAW_PAYLOAD_PATH, encoding="utf-8") as f:
        payload = json.load(f)
    with open(CACHE_PATH, encoding="utf-8") as f:
        cache = json.load(f)

    # --- Active servers: authoritative = mcp_tools_active in raw payload ---
    active_from_payload = {}
    for t in payload.get("mcp_tools_active", []):
        srv = t.get("server")
        if not srv:
            continue
        active_from_payload.setdefault(srv, {"tool_count": 0, "tool_names": set()})
        active_from_payload[srv]["tool_count"] += 1
        if t.get("name"):
            active_from_payload[srv]["tool_names"].add(t["name"])

    # Cache may be a flat {server: {...}} dict or {"servers": {...}}
    servers_dict = cache.get("servers", cache) if isinstance(cache, dict) else {}

    cache_only_servers = sorted(set(servers_dict) - set(active_from_payload))

    # --- Rebuild the ACTIVE-ONLY catalog exactly as build_full_catalog does,
    # but skipping cache servers not present in mcp_tools_active. ---
    seen = set()
    openai_tools = []

    for t in payload.get("mcp_tools_active", []):
        if not t.get("name"):
            continue
        raw_name = t["name"]
        full_name = (
            f"mcp__{t['server']}__{raw_name}"
            if not raw_name.startswith("mcp__")
            else raw_name
        )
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

    for srv_key in sorted(active_from_payload):
        srv_data = servers_dict.get(srv_key)
        if not isinstance(srv_data, dict):
            continue
        srv_norm = srv_key.replace("-", "_")
        for arr_key in ("tools", "utility_tools"):
            for t in srv_data.get(arr_key, []):
                tname = t.get("name", "")
                if not tname:
                    continue
                full_name = (
                    f"mcp__{srv_norm}__{tname}"
                    if not tname.startswith("mcp__")
                    else tname
                )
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

    core_added = []
    for cname in CORE_TOOLS:
        if norm(cname) not in seen:
            seen.add(norm(cname))
            core_added.append(cname)
            openai_tools.append(
                {
                    "type": "function",
                    "function": {"name": cname, "description": "", "parameters": {}},
                }
            )

    catalog_canonical = canonical_json(openai_tools)
    catalog_sha256 = hashlib.sha256(catalog_canonical.encode("utf-8")).hexdigest()

    active_servers = []
    for srv in sorted(active_from_payload):
        srv_data = servers_dict.get(srv, {})
        cache_tools = (
            len(srv_data.get("tools", [])) + len(srv_data.get("utility_tools", []))
            if isinstance(srv_data, dict)
            else 0
        )
        active_servers.append(
            {
                "server": srv,
                "payload_tool_count": active_from_payload[srv]["tool_count"],
                "cache_tool_count": cache_tools,
            }
        )

    # Cross-check evidence (read-only; not hashed): agent.log mentions of
    # cache-only servers during the eval window indicate historical queries,
    # not active catalog membership.
    manifest = {
        "manifest_version": "1.0",
        "built_at_utc": datetime.now(timezone.utc).isoformat(),
        "purpose": (
            "Pin the ACTIVE-server tool catalog used by the sprint0 eval "
            "(day6_step3_shadow_replay.build_full_catalog) so eval results are "
            "reproducible. The unpinned builder also ingests inactive/stale "
            "servers from mcp_schema_cache.json."
        ),
        "catalog_scope": "active_servers_only",
        "sources": {
            "raw_request_payload": {
                "path": RAW_PAYLOAD_PATH,
                "sha256": sha256_file(RAW_PAYLOAD_PATH),
                "role": "authoritative list of active servers (mcp_tools_active) and their tool schemas",
            },
            "mcp_schema_cache": {
                "path": CACHE_PATH,
                "sha256": sha256_file(CACHE_PATH),
                "role": "schema cache; only server keys present in mcp_tools_active are included",
            },
            "core_tools_hardcoded": {
                "count": len(CORE_TOOLS),
                "names": CORE_TOOLS,
                "note": "hardcoded in day6_step3_shadow_replay.py; not a file source",
            },
        },
        "cross_check_evidence": {
            "state_db": {"path": STATE_DB_PATH, "access": "read-only", "sha256": None},
            "agent_log": {"path": AGENT_LOG_PATH, "access": "read-only", "sha256": None},
            "note": (
                "agent.log (~/.hermes/logs/agent.log) contains historical tool-call "
                "mentions for cache-only servers (e.g. waha, openrig, graphiti); these "
                "reflect past sessions, not the active catalog pinned here."
            ),
        },
        "active_servers": active_servers,
        "inactive_cache_only_servers": cache_only_servers,
        "counts": {
            "active_server_count": len(active_servers),
            "payload_tools_total": sum(v["tool_count"] for v in active_from_payload.values()),
            "core_tools": len(CORE_TOOLS),
            "core_tools_added": core_added,
            "catalog_tool_count": len(openai_tools),
        },
        "catalog_canonical_sha256": catalog_sha256,
        "catalog_canonicalization": "json.dumps(sort_keys=True, separators=(',',':'), ensure_ascii=False) over the deduplicated OpenAI-style tool list",
    }

    os.makedirs(os.path.dirname(OUT_PATH), exist_ok=True)
    with open(OUT_PATH, "w", encoding="utf-8") as f:
        json.dump(manifest, f, indent=2, ensure_ascii=False)
        f.write("\n")

    print(f"wrote {OUT_PATH}")
    print(f"active servers: {len(active_servers)}")
    print(f"catalog tool count: {len(openai_tools)}")
    print(f"catalog canonical sha256: {catalog_sha256}")
    print(f"inactive cache-only servers: {cache_only_servers}")


if __name__ == "__main__":
    main()
