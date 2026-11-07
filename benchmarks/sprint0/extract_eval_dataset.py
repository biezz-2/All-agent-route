#!/usr/bin/env python3
"""
Sprint 0 - Step 0.5: Ekstraksi Eval Set Pasangan (User Prompt -> Tool Dipanggil)
Dari database log Hermes (state.db).
- Redaksi seluruh secret/API key/token/credential.
- Pisahkan menjadi 100 dev (eval_dev_100.json) dan 50 test (eval_test_50.json).
- Sertakan 20 sampel acak untuk review manual manusia.
- PENTING: TIDAK menjalankan retrieval apa pun pada set test.
"""

import json
import os
import re
import random
import sqlite3

PROJECT_DIR = "/home/biezz/Documents/Project/coding/All-Agent-Route"
DB_PATH = os.path.expanduser("~/.hermes/state.db")
DEV_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/eval_dev_100.json")
TEST_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/eval_test_50.json")
SAMPLES_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/eval_20_samples_review.md")

SECRET_PATTERNS = [
    (r"sk-[a-zA-Z0-9_-]{20,}", "[REDACTED_OPENAI_KEY]"),
    (r"ghp_[a-zA-Z0-9]{20,}", "[REDACTED_GITHUB_KEY]"),
    (r"github_pat_[a-zA-Z0-9_-]{20,}", "[REDACTED_GITHUB_PAT]"),
    (r"sbp_[a-zA-Z0-9]{20,}", "[REDACTED_SUPABASE_KEY]"),
    (r"ey[a-zA-Z0-9_-]{20,}\.[a-zA-Z0-9_-]{20,}\.[a-zA-Z0-9_-]{20,}", "[REDACTED_JWT]"),
    (r"(Bearer\s+)[a-zA-Z0-9_.-]{16,}", r"\1[REDACTED_BEARER_TOKEN]"),
    (r"(password\s*[:=]\s*)[^\s,;]+", r"\1[REDACTED_PASSWORD]", re.IGNORECASE),
    (r"(secret\s*[:=]\s*)[^\s,;]+", r"\1[REDACTED_SECRET]", re.IGNORECASE),
    (r"(api[-_]?key\s*[:=]\s*)[^\s,;]+", r"\1[REDACTED_APIKEY]", re.IGNORECASE)
]

def redact_secrets(text: str) -> str:
    if not text:
        return ""
    redacted = text
    for item in SECRET_PATTERNS:
        if len(item) == 3:
            pat, repl, flags = item
            redacted = re.sub(pat, repl, redacted, flags=flags)
        else:
            pat, repl = item
            redacted = re.sub(pat, repl, redacted)
    return redacted

def is_valid_user_prompt(text: str) -> bool:
    if not text or len(text.strip()) < 8:
        return False
    # Filter out pure automated triggers or heartbeat callbacks
    low = text.strip().lower()
    if low.startswith("[cronjob") or low.startswith("[scheduled") or low.startswith("[system"):
        return False
    if "session_meta" in low or "heartbeat tick" in low:
        return False
    return True

def main():
    conn = sqlite3.connect(DB_PATH)
    cur = conn.cursor()
    cur.execute("""
    SELECT id, session_id, role, content, tool_calls, tool_name
    FROM messages
    ORDER BY session_id, id ASC;
    """)

    turns = []
    current_user = None
    tools_in_turn = set()
    last_session = None

    for mid, sid, role, content, tool_calls, tool_name in cur.fetchall():
        if sid != last_session:
            if current_user and tools_in_turn and is_valid_user_prompt(current_user):
                turns.append({
                    "session_id": last_session,
                    "prompt": current_user.strip(),
                    "tools": sorted(list(tools_in_turn))
                })
            current_user = None
            tools_in_turn = set()
            last_session = sid

        if role == "user":
            if current_user and tools_in_turn and is_valid_user_prompt(current_user):
                turns.append({
                    "session_id": sid,
                    "prompt": current_user.strip(),
                    "tools": sorted(list(tools_in_turn))
                })
            current_user = content
            tools_in_turn = set()
        elif role == "assistant" and tool_calls:
            try:
                calls = json.loads(tool_calls)
                for c in calls:
                    fn = c.get("function", {})
                    name = fn.get("name")
                    if name == "tool_call":
                        try:
                            args = json.loads(fn.get("arguments", "{}"))
                            for sub_c in args.get("calls", []):
                                if "name" in sub_c:
                                    tools_in_turn.add(sub_c["name"])
                        except Exception:
                            tools_in_turn.add(name)
                    elif name:
                        tools_in_turn.add(name)
            except Exception:
                pass
        elif role == "tool" and tool_name:
            tools_in_turn.add(tool_name)

    if current_user and tools_in_turn and is_valid_user_prompt(current_user):
        turns.append({
            "session_id": last_session,
            "prompt": current_user.strip(),
            "tools": sorted(list(tools_in_turn))
        })

    # Deduplicate by prompt text (keep unique prompts)
    seen_prompts = set()
    unique_pairs = []
    for t in turns:
        clean_p = redact_secrets(t["prompt"])
        # Normalization check
        p_key = clean_p[:120].strip().lower()
        if p_key in seen_prompts:
            continue
        seen_prompts.add(p_key)

        # Categorize tools into MCP vs native
        mcp_tools = [x for x in t["tools"] if "mcp__" in x]
        native_tools = [x for x in t["tools"] if "mcp__" not in x]

        unique_pairs.append({
            "session_id": t["session_id"],
            "user_prompt": clean_p,
            "target_tools": t["tools"],
            "mcp_tools": mcp_tools,
            "native_tools": native_tools,
            "has_mcp": len(mcp_tools) > 0
        })

    print(f"Total unique valid prompt->tool turns extracted: {len(unique_pairs)}")

    # Prefer pairs with diverse tools (ensure rich mix of MCP and Native)
    mcp_rich = [p for p in unique_pairs if p["has_mcp"]]
    native_only = [p for p in unique_pairs if not p["has_mcp"]]

    print(f"MCP-rich pairs: {len(mcp_rich)}, Native-only pairs: {len(native_only)}")

    # Seed random for determinism
    rng = random.Random(42)
    rng.shuffle(mcp_rich)
    rng.shuffle(native_only)

    # We need 150 items: 100 dev and 50 test
    # Ensure balanced representation: e.g. ~70% MCP-rich, ~30% native-only
    target_total = 150
    mcp_count = min(100, len(mcp_rich))
    native_count = target_total - mcp_count

    selected = mcp_rich[:mcp_count] + native_only[:native_count]
    rng.shuffle(selected)

    # Give deterministic IDs
    for idx, item in enumerate(selected):
        item["id"] = f"eval-{idx+1:03d}"

    dev_set = selected[:100]
    test_set = selected[100:150]

    with open(DEV_PATH, "w") as f:
        json.dump({
            "split": "dev",
            "count": len(dev_set),
            "description": "Dataset evaluasi 100 pasangan prompt -> target tools untuk development retrieval",
            "items": dev_set
        }, f, indent=2)

    with open(TEST_PATH, "w") as f:
        json.dump({
            "split": "test",
            "count": len(test_set),
            "description": "Dataset evaluasi 50 pasangan prompt -> target tools untuk testing final (JANGAN DIUJI SEBELUM RETRIEVAL FINAL)",
            "items": test_set
        }, f, indent=2)

    print(f"Dev set tersimpan ke: {DEV_PATH} ({len(dev_set)} items)")
    print(f"Test set tersimpan ke: {TEST_PATH} ({len(test_set)} items)")

    # Select 20 random samples from dev set for manual inspection
    samples_20 = rng.sample(dev_set, 20)
    samples_md = ["# 20 Sampel Pasangan Prompt -> Tool untuk Review Manual Manusia\n"]
    samples_md.append("> Diekstrak secara empiris dari riwayat nyata Hermes (`~/.hermes/state.db`) dengan rahasia yang telah diredaksi.\n")
    samples_md.append("| No | ID | Cuplikan Prompt User | Target Tools yang Dipanggil | Jenis Tool |")
    samples_md.append("| :--- | :--- | :--- | :--- | :--- |")

    for i, s in enumerate(samples_20, 1):
        prompt_snippet = s["user_prompt"].replace("\n", " ")[:100] + ("..." if len(s["user_prompt"]) > 100 else "")
        tools_snippet = ", ".join(f"`{t}`" for t in s["target_tools"][:4])
        if len(s["target_tools"]) > 4:
            tools_snippet += f" (+{len(s['target_tools'])-4} lainnya)"
        ttype = "MCP + Native" if s["mcp_tools"] and s["native_tools"] else ("MCP Only" if s["mcp_tools"] else "Native Only")
        samples_md.append(f"| {i} | `{s['id']}` | {prompt_snippet} | {tools_snippet} | {ttype} |")

    with open(SAMPLES_PATH, "w") as f:
        f.write("\n".join(samples_md))
    print(f"20 sampel review tersimpan ke: {SAMPLES_PATH}")

    # Also print the 20 samples to stdout
    print("\n" + "\n".join(samples_md))

if __name__ == "__main__":
    main()
