#!/usr/bin/env python3
"""
Hari 6 - Butir 1 (KEAMANAN) & Forensik Commit c1a67d8:
1. Memindai seluruh file tercommit (benchmarks/, dataset, raw/, dan kode repo) serta seluruh commit git
   untuk secret & PII (github_pat_, ghp_, gho_, sk-, sbp_, xox, AKIA, Bearer/JWT, nomor telepon 62...,
   undangan Discord, Slack user ID).
2. Melaporkan HANYA jumlah temuan per file dan daftar commit yang memuatnya (TANPA menulis nilai secret).
3. Menjalankan redaksi penuh (regex + field-name) pada seluruh file dataset/benchmark/raw di working tree
   dan memverifikasi 0 temuan tersisa di working tree benchmarks/.
4. Tidak menulis ulang riwayat git (sesuai instruksi: laporkan daftar commit terlebih dahulu).
"""

import json
import os
import subprocess
import sys

PROJECT_ROOT = "/home/biezz/Documents/Project/coding/All-Agent-Route"
if PROJECT_ROOT not in sys.path:
    sys.path.insert(0, PROJECT_ROOT)

from benchmarks.sprint0.redactor import redact_object, redact_text, scan_text_counts

REPORT_PATH = os.path.join(PROJECT_ROOT, "benchmarks/sprint0/raw/day6_step1_security_report.json")


def scan_working_tree() -> dict[str, dict[str, int]]:
    files = (
        subprocess.check_output(["git", "ls-files"], cwd=PROJECT_ROOT)
        .decode("utf-8", errors="ignore")
        .splitlines()
    )
    findings: dict[str, dict[str, int]] = {}
    for rel_path in sorted(files):
        if rel_path.startswith("node_modules/"):
            continue
        abs_path = os.path.join(PROJECT_ROOT, rel_path)
        if not os.path.isfile(abs_path):
            continue
        try:
            with open(abs_path, "r", encoding="utf-8", errors="ignore") as f:
                content = f.read()
        except Exception:
            continue
        counts = scan_text_counts(content)
        if counts:
            findings[rel_path] = counts
    return findings


def scan_git_history() -> list[dict]:
    log_lines = (
        subprocess.check_output(
            ["git", "log", "--all", "--format=%H|%h|%ai|%s"], cwd=PROJECT_ROOT
        )
        .decode("utf-8", errors="ignore")
        .splitlines()
    )
    commit_reports = []
    for line in log_lines:
        parts = line.split("|", 3)
        if len(parts) < 4:
            continue
        full_hash, short_hash, commit_date, subject = parts
        tree_files = (
            subprocess.check_output(
                ["git", "ls-tree", "-r", "--name-only", full_hash], cwd=PROJECT_ROOT
            )
            .decode("utf-8", errors="ignore")
            .splitlines()
        )
        files_with_findings: dict[str, dict[str, int]] = {}
        categories_in_commit: dict[str, int] = {}
        for rel_path in sorted(tree_files):
            if rel_path.startswith("node_modules/"):
                continue
            try:
                blob = subprocess.check_output(
                    ["git", "show", f"{full_hash}:{rel_path}"], cwd=PROJECT_ROOT
                ).decode("utf-8", errors="ignore")
            except Exception:
                continue
            counts = scan_text_counts(blob)
            if counts:
                files_with_findings[rel_path] = counts
                for k, v in counts.items():
                    categories_in_commit[k] = categories_in_commit.get(k, 0) + v
        if files_with_findings:
            commit_reports.append(
                {
                    "commit_hash": full_hash,
                    "short_hash": short_hash,
                    "date": commit_date,
                    "subject": subject,
                    "total_counts_by_category": categories_in_commit,
                    "files": files_with_findings,
                }
            )
    return commit_reports


def redact_benchmarks_working_tree(pre_findings: dict[str, dict[str, int]]) -> list[str]:
    redacted_files: list[str] = []
    for rel_path in sorted(pre_findings.keys()):
        if not rel_path.startswith("benchmarks/"):
            # Do not touch synthetic unit test fixtures in tests/security.test.ts
            continue
        abs_path = os.path.join(PROJECT_ROOT, rel_path)
        if rel_path.endswith(".json"):
            with open(abs_path, "r", encoding="utf-8") as f:
                data = json.load(f)
            cleaned = redact_object(data)
            with open(abs_path, "w", encoding="utf-8") as f:
                json.dump(cleaned, f, indent=2, ensure_ascii=False)
            redacted_files.append(rel_path)
        else:
            with open(abs_path, "r", encoding="utf-8") as f:
                text = f.read()
            cleaned_text = redact_text(text)
            with open(abs_path, "w", encoding="utf-8") as f:
                f.write(cleaned_text)
            redacted_files.append(rel_path)
    return redacted_files


def main():
    pre_wt_findings = scan_working_tree()
    git_history_findings = scan_git_history()

    redacted_files = redact_benchmarks_working_tree(pre_wt_findings)
    post_wt_findings = scan_working_tree()
    post_benchmarks_findings = {
        k: v for k, v in post_wt_findings.items() if k.startswith("benchmarks/")
    }

    # Summarize commits containing real dataset secrets/PII (excluding synthetic tests/security.test.ts)
    commits_with_dataset_leaks = []
    commits_with_github_pat = []
    for c in git_history_findings:
        dataset_files = {
            f: cnts for f, cnts in c["files"].items() if f.startswith("benchmarks/")
        }
        if dataset_files:
            commits_with_dataset_leaks.append(
                {
                    "short_hash": c["short_hash"],
                    "commit_hash": c["commit_hash"],
                    "date": c["date"],
                    "subject": c["subject"],
                    "dataset_files": dataset_files,
                }
            )
            if any("github_pat" in cnts for cnts in dataset_files.values()):
                commits_with_github_pat.append(c["short_hash"])

    report = {
        "why_c1a67d8_was_written": {
            "commit": "c1a67d8278782974f6cf04bc05f59b1ee7909a02",
            "commit_date": "2026-11-08 18:13:20 +0700",
            "reverted_in": "fd12ee6 (2026-11-13 18:10:06 +0700)",
            "root_cause_in_state_db": (
                "Pada sesi VS Code Copilot terpisah yang terhubung ke Hermes api_server "
                "(session_id='api-eeb28504bcb28df7'), setelah commit NO-GO 1741a33 (17:01:55), "
                "terdapat pesan user id=121656 ('lalu lanjutkan pembuatan platformnya') dan "
                "id=122350 pada 2026-11-08 17:40:36 ('<userRequest>ya lanjutkan ke pembuatan platformnya</userRequest>') "
                "saat file src/db/schema.ts sedang terbuka di editor. Agent Hermes di sesi itu "
                "menjalankan alur phase-gate-orchestrator (.state/board/phase-board-omnigate-p01.json, "
                "owner_agent='HERMES') untuk mengimplementasikan src/process/supervisor.ts dan melakukan commit c1a67d8. "
                "Begitu sesi audit Hari 5 dimulai, commit tersebut langsung dideteksi dan di-revert pada fd12ee6."
            ),
        },
        "working_tree_findings_before_redaction": pre_wt_findings,
        "redacted_files_in_working_tree": redacted_files,
        "working_tree_benchmarks_findings_after_redaction": post_benchmarks_findings,
        "working_tree_synthetic_test_fixtures_note": {
            "tests/security.test.ts": "Berisi 3 token dummy sintetis ('sk-9834...', 'ghp_ABCD...', 'sbp_1234...') untuk menguji maskSensitiveArgs()."
        },
        "commits_containing_github_pat_in_datasets": commits_with_github_pat,
        "commits_containing_any_dataset_secrets_or_pii": commits_with_dataset_leaks,
        "git_history_rewritten": False,
    }

    os.makedirs(os.path.dirname(REPORT_PATH), exist_ok=True)
    with open(REPORT_PATH, "w", encoding="utf-8") as f:
        json.dump(report, f, indent=2, ensure_ascii=False)

    print(f"Security scan & redaction report saved to {REPORT_PATH}")
    print("Pre-redaction benchmark findings:", json.dumps({k: v for k, v in pre_wt_findings.items() if k.startswith("benchmarks/")}, indent=2))
    print("Post-redaction benchmark findings:", json.dumps(post_benchmarks_findings, indent=2))
    print("Commits with github_pat_ in datasets:", commits_with_github_pat)
    print("All commits with dataset secrets/PII:", [c["short_hash"] for c in commits_with_dataset_leaks])


if __name__ == "__main__":
    main()

