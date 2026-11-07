#!/usr/bin/env python3
"""
Sprint 0 - Step 0.2: Audit System Instructions (~128K)
Decomposes system instructions into components:
- Platform rules
- Memory & profile
- Skills catalog (names + descriptions)
- Agent declarations
- Full SKILL.md contents on disk
- Ranks skills by token and marks 5-10 core candidates vs offload candidates.
"""

import os
import json
import sqlite3
import glob
import re
import tiktoken

DB_PATH = os.path.expanduser("~/.hermes/state.db")

def run_system_audit():
    enc = tiktoken.get_encoding("cl100k_base")

    # 1. Inspect Hermes Base System Prompt from state.db
    conn = sqlite3.connect(DB_PATH)
    c = conn.cursor()
    c.execute('SELECT prompt FROM system_prompts WHERE hash = "3151d67eb7fb854ad36b42164cff1f60fdc9e377257537045ad537ab61b88dac"')
    hermes_sys = c.fetchone()[0]

    hermes_sections = {}
    
    # Extract AGENTS.md
    agents_match = re.search(r'(# SYSTEM\.MD — MASTER AGENT OPERATING PROTOCOL.*?)(?=## Skills)', hermes_sys, re.DOTALL)
    hermes_sections["AGENTS_master_protocol"] = agents_match.group(1) if agents_match else ""

    # Extract Skills Catalog
    skills_match = re.search(r'(## Skills.*?)(?=══════════════════════════════════════════════)', hermes_sys, re.DOTALL)
    hermes_sections["skills_catalog_in_prompt"] = skills_match.group(1) if skills_match else ""

    # Extract Memory
    mem_match = re.search(r'(══════════════════════════════════════════════\nMEMORY.*?)(?=══════════════════════════════════════════════\nUSER PROFILE)', hermes_sys, re.DOTALL)
    hermes_sections["memory_personal_notes"] = mem_match.group(1) if mem_match else ""

    # Extract User Profile
    user_match = re.search(r'(══════════════════════════════════════════════\nUSER PROFILE.*?)(?=Active Hermes profile:)', hermes_sys, re.DOTALL)
    hermes_sections["user_profile"] = user_match.group(1) if user_match else ""

    # Composio / LangGraph integration headers
    integ_match = re.search(r'(# Composio Integration.*?)(?=# SYSTEM\.MD)', hermes_sys, re.DOTALL)
    hermes_sections["composio_langgraph_headers"] = integ_match.group(1) if integ_match else ""

    # Remainder / Environment / Persona
    env_match = re.search(r'(Active Hermes profile:.*$)', hermes_sys, re.DOTALL)
    hermes_sections["runtime_env_and_persona"] = env_match.group(1) if env_match else ""

    hermes_breakdown = {}
    for k, v in hermes_sections.items():
        hermes_breakdown[k] = {
            "chars": len(v),
            "tokens_cl100k": len(enc.encode(v)) if v else 0
        }

    # 2. Inspect VS Code Copilot Prompt Wrapper (from message 111238)
    c.execute('SELECT content FROM messages WHERE id = 111238')
    copilot_msg = c.fetchone()[0]

    copilot_tags = {
        "instructions_platform_rules": r'<instructions>(.*?)</instructions>',
        "tool_use_instructions": r'<toolUseInstructions>(.*?)</toolUseInstructions>',
        "edit_file_instructions": r'<editFileInstructions>(.*?)</editFileInstructions>',
        "notebook_instructions": r'<notebookInstructions>(.*?)</notebookInstructions>',
        "output_formatting": r'<outputFormatting>(.*?)</outputFormatting>',
        "memory_instructions": r'<memoryInstructions>(.*?)</memoryInstructions>',
        "skills_catalog": r'<skills>(.*?)</skills>',
        "agents_catalog": r'<agents>(.*?)</agents>',
        "attachments": r'<attachment\s+filePath=.*?</attachment>'
    }

    copilot_breakdown = {}
    for tag_name, pattern in copilot_tags.items():
        matches = re.findall(pattern, copilot_msg, re.DOTALL)
        combined = "".join(matches)
        copilot_breakdown[tag_name] = {
            "count": len(matches),
            "chars": len(combined),
            "tokens_cl100k": len(enc.encode(combined)) if combined else 0
        }

    # 3. Audit all SKILL.md on disk and rank by tokens
    skill_files = glob.glob(os.path.expanduser("~/hermes-biezz/skills/**/SKILL.md"), recursive=True)
    if not skill_files:
        skill_files = glob.glob(os.path.expanduser("~/**/SKILL.md"), recursive=True)

    ranked_skills = []
    total_skill_chars = 0
    total_skill_tokens = 0

    for s_path in skill_files:
        try:
            with open(s_path, 'r', encoding='utf-8', errors='ignore') as f:
                content = f.read()
            s_chars = len(content)
            s_tok = len(enc.encode(content))
            skill_name = os.path.basename(os.path.dirname(s_path))
            ranked_skills.append({
                "name": skill_name,
                "path": s_path,
                "chars": s_chars,
                "tokens_cl100k": s_tok
            })
            total_skill_chars += s_chars
            total_skill_tokens += s_tok
        except Exception:
            pass

    ranked_skills.sort(key=lambda x: -x["tokens_cl100k"])

    # 4. Mark Core Candidates (Top 5-10 frequently used in coding/repo tasks) vs Offload Candidates
    # Core criteria: fundamental dev tools (github, testing, code review, systematic debugging, devops)
    CORE_NAMES = {
        "github", "test-driven-development", "requesting-code-review",
        "systematic-debugging", "simplify-code", "codebase-inspection",
        "master-agent-protocol", "claude-code"
    }

    for s in ranked_skills:
        if s["name"] in CORE_NAMES:
            s["classification"] = "CORE"
        else:
            s["classification"] = "OFFLOAD"

    core_tokens = sum(s["tokens_cl100k"] for s in ranked_skills if s["classification"] == "CORE")
    offload_tokens = sum(s["tokens_cl100k"] for s in ranked_skills if s["classification"] == "OFFLOAD")

    result = {
        "hermes_system_prompt_total_tokens": len(enc.encode(hermes_sys)),
        "hermes_breakdown": hermes_breakdown,
        "copilot_wrapper_total_tokens": len(enc.encode(copilot_msg)),
        "copilot_breakdown": copilot_breakdown,
        "disk_skills_total_count": len(ranked_skills),
        "disk_skills_total_tokens": total_skill_tokens,
        "disk_skills_total_chars": total_skill_chars,
        "core_skills_tokens": core_tokens,
        "offload_skills_tokens": offload_tokens,
        "ranked_skills_top20": ranked_skills[:20],
        "core_skills_list": [s for s in ranked_skills if s["classification"] == "CORE"]
    }

    out_file = "/home/biezz/Documents/Project/coding/All-Agent-Route/benchmarks/sprint0/raw/system_audit_summary.json"
    with open(out_file, "w") as f:
        json.dump(result, f, indent=2)

    print(f"System audit completed. Output saved to {out_file}")
    print(f"Total skills on disk: {len(ranked_skills)} ({total_skill_tokens} tokens)")
    print(f"Core skills ({len(result['core_skills_list'])}): {core_tokens} tokens")
    print(f"Offload skills ({len(ranked_skills) - len(result['core_skills_list'])}): {offload_tokens} tokens")
    return result

if __name__ == "__main__":
    run_system_audit()
