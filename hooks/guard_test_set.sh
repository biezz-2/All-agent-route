#!/usr/bin/env bash
# hooks/guard_test_set.sh
# Thin wrapper -> scripts/guard_test_set.sh (implementasi di sana).
# Meneruskan semua argumen apa adanya (termasuk --final, staged, worktree).

set -u
ROOT="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"
exec "$ROOT/scripts/guard_test_set.sh" "$@"
