#!/usr/bin/env bash
# pre-commit-secret-scan.sh — block commits that contain secret patterns.
# Scans added/changed lines in staged files via `git diff --cached`.
# Exit 1 = commit blocked. Exit 0 = clean (or no staged changes).

set -u

# Secret patterns (extended regex, case-sensitive where relevant).
PATTERN='(github_pat_[A-Za-z0-9_]{20,}|ghp_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|ghu_[A-Za-z0-9]{20,}|ghs_[A-Za-z0-9]{20,}|ghr_[A-Za-z0-9]{20,}|sk-[A-Za-z0-9]{16,}|sbp_[A-Za-z0-9]{16,}|xox[baprs]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16}|ASIA[0-9A-Z]{16}|eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{5,}|BEGIN [A-Z ]*PRIVATE KEY)'

# Only scan added lines (starting with '+' but not '+++') in the cached diff.
matches=$(git diff --cached --diff-filter=ACMR --unified=0 -- . \
    | grep -E '^\+' | grep -v '^+++' | grep -E "$PATTERN" || true)

if [ -z "$matches" ]; then
    exit 0
fi

echo "ERROR: Possible secret(s) detected in staged changes. Commit blocked." >&2
echo "Matched lines (file context via 'git diff --cached'):" >&2
echo "---------------------------------------------------------------" >&2
echo "$matches" | head -50 >&2
echo "---------------------------------------------------------------" >&2
echo "If this is a false positive, commit with:" >&2
echo "  git commit --no-verify" >&2
echo "Otherwise remove the secret and follow docs/SECRETS.md (rotate first, then history)." >&2
exit 1
