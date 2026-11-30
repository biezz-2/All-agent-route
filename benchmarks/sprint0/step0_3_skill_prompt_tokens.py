#!/usr/bin/env python3
"""
Sprint 0 - Step 0.3: Audit Token Porsi Skill di System Prompt vs Disk
Membedah porsi token nama + deskripsi skill di dalam system prompt aktif (11.218 token)
dibandingkan total token seluruh berkas SKILL.md di disk (156.567 token).
"""

import json
import os
import re
import tiktoken

PROJECT_DIR = "/home/biezz/Documents/Project/coding/All-Agent-Route"
PAYLOAD_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/raw/raw_request_payload.json")
SUMMARY_PATH = os.path.join(PROJECT_DIR, "benchmarks/sprint0/raw/system_audit_summary.json")

def main():
    enc = tiktoken.get_encoding("cl100k_base")
    
    with open(PAYLOAD_PATH) as f:
        data = json.load(f)
        
    sys_prompt = data.get("system_prompt", "")
    total_sys_tokens = len(enc.encode(sys_prompt))
    
    match = re.search(r"<available_skills>.*?</available_skills>", sys_prompt, re.DOTALL)
    skills_xml = match.group(0) if match else ""
    skills_xml_tokens = len(enc.encode(skills_xml))
    
    match_section = re.search(r"## Skills.*?(?=\n══════════════════════════════════════════════|\Z)", sys_prompt, re.DOTALL)
    skills_section = match_section.group(0) if match_section else skills_xml
    skills_section_tokens = len(enc.encode(skills_section))

    with open(SUMMARY_PATH) as f:
        summary = json.load(f)
        
    disk_skills_tokens = summary.get("disk_skills_total_tokens", 156567)
    disk_skills_count = summary.get("disk_skills_total_count", 67)

    result = {
        "system_prompt_total_tokens": total_sys_tokens,
        "skills_catalog_xml_only_chars": len(skills_xml),
        "skills_catalog_xml_only_tokens": skills_xml_tokens,
        "skills_section_with_preamble_chars": len(skills_section),
        "skills_section_with_preamble_tokens": skills_section_tokens,
        "percentage_of_system_prompt": round((skills_section_tokens / total_sys_tokens) * 100, 2),
        "disk_skills_total_count": disk_skills_count,
        "disk_skills_total_tokens": disk_skills_tokens,
        "ratio_prompt_to_disk": round((skills_section_tokens / disk_skills_tokens) * 100, 2)
    }

    out_file = os.path.join(PROJECT_DIR, "benchmarks/sprint0/raw/skill_tokens_breakdown.json")
    with open(out_file, "w") as f:
        json.dump(result, f, indent=2)

    print(f"System Prompt Total: {total_sys_tokens:,} tokens")
    print(f"Porsi Skill di System Prompt (<available_skills> XML): {skills_xml_tokens:,} tokens ({len(skills_xml):,} chars)")
    print(f"Porsi Skill di System Prompt (dengan preamble instruksi): {skills_section_tokens:,} tokens ({len(skills_section):,} chars)")
    print(f"Persentase Skill terhadap System Prompt: {result['percentage_of_system_prompt']}%")
    print(f"Total 67 Berkas SKILL.md di Disk: {disk_skills_tokens:,} tokens")
    print(f"Hanya {result['ratio_prompt_to_disk']}% isi berkas skill di disk yang masuk ke prompt.")
    print(f"Data disimpan ke: {out_file}")

if __name__ == "__main__":
    main()
