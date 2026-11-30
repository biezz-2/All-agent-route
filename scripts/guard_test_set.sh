#!/usr/bin/env bash
# scripts/guard_test_set.sh
# Guard untuk mencegah staging/edit file eval test set tanpa flag --final.
#
# Cara pakai (manual activation):
#   git config core.hooksPath hooks
#   chmod +x hooks/guard_test_set.sh
#   # Pasang sebagai pre-commit hook -> hooks/pre-commit, atau pakai manual:
#   ./scripts/guard_test_set.sh staged      # cek file yang sedang staged
#   ./scripts/guard_test_set.sh worktree    # cek semua perubahan di git status
#
# Exit 0 = aman, Exit 1 = ada file test set yang berubah tanpa --final.

set -u

TEST_FILES=(
  "benchmarks/sprint0/eval_test_clean_50.json"
  "benchmarks/sprint0/eval_test_50.json"
)

ALLOWED=0
ARGS=("$@")
for a in "${ARGS[@]}"; do
  if [ "$a" = "--final" ]; then
    ALLOWED=1
  fi
done

MODE="${1:-staged}"

collect_changed() {
  case "$MODE" in
    worktree)
      git status --porcelain | sed 's/^...//' | sed 's/^"//;s/"$//' | sed 's/.* -> //'
      ;;
    staged|*)
      git diff --cached --name-only
      ;;
  esac
}

HITS=()
while IFS= read -r f; do
  [ -z "$f" ] && continue
  for tf in "${TEST_FILES[@]}"; do
    if [ "$f" = "$tf" ]; then
      HITS+=("$f")
    fi
  done
done < <(collect_changed)

if [ ${#HITS[@]} -eq 0 ]; then
  exit 0
fi

if [ "$ALLOWED" -eq 1 ]; then
  echo "guard_test_set: --final disetujui, file test set berikut diizinkan berubah:"
  printf '  %s\n' "${HITS[@]}"
  exit 0
fi

{
  echo "BLOCKED: file eval test set tidak boleh diubah/distage tanpa flag --final."
  printf '  %s\n' "${HITS[@]}"
  echo "Jika memang final run yang disengaja, jalankan ulang dengan --final."
} >&2
exit 1
