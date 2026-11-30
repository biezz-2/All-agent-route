#!/usr/bin/env bash
# OmniGate DB backup — sqlite3 `.backup` (online-safe di WAL mode) +
# PRAGMA integrity_check pada hasil backup + rotasi >14 hari.
#
# Path DB (urutan prioritas):
#   $OMNIGATE_DB  ->  $OMNIGATE_DB_PATH  ->  ~/.omnigate/omnigate.db
# Direktori backup: $OMNIGATE_BACKUP_DIR (default ~/.omnigate/backups/).
#
# Fallback: bila CLI `sqlite3` tidak tersedia, backup dilakukan via
# better-sqlite3 dari node_modules repo (butuh `node` di PATH).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

DB_PATH="${OMNIGATE_DB:-${OMNIGATE_DB_PATH:-$HOME/.omnigate/omnigate.db}}"
BACKUP_DIR="${OMNIGATE_BACKUP_DIR:-$HOME/.omnigate/backups}"
STAMP="$(date +%Y%m%d-%H%M%S)"
OUT="$BACKUP_DIR/omnigate-$STAMP.db"

if [ ! -f "$DB_PATH" ]; then
  echo "[backup-db] DB tidak ditemukan: $DB_PATH — tidak ada yang dibackup." >&2
  exit 0
fi

mkdir -p "$BACKUP_DIR"
chmod 700 "$BACKUP_DIR" 2>/dev/null || true

if command -v sqlite3 >/dev/null 2>&1; then
  sqlite3 "$DB_PATH" ".backup '$OUT'"
  CHECK="$(sqlite3 "$OUT" 'PRAGMA integrity_check;')"
else
  NODE_BIN="$(command -v node || true)"
  if [ -z "$NODE_BIN" ]; then
    echo "[backup-db] GAGAL: sqlite3 CLI tidak ada dan node tidak ditemukan di PATH." >&2
    exit 1
  fi
  # argv[1]=repo root, argv[2]=DB sumber, argv[3]=tujuan backup.
  "$NODE_BIN" -e '
const path = require("path");
const Database = require(path.join(process.argv[1], "node_modules", "better-sqlite3"));
(async () => {
  const src = new Database(process.argv[2], { readonly: true });
  await src.backup(process.argv[3]);
  src.close();
  const out = new Database(process.argv[3], { readonly: true });
  const res = out.pragma("integrity_check", { simple: true });
  out.close();
  if (res !== "ok") {
    console.error("integrity_check gagal:", res);
    process.exit(1);
  }
})().catch((e) => { console.error(e); process.exit(1); });
' "$REPO_ROOT" "$DB_PATH" "$OUT"
  CHECK="ok"
fi

if [ "$CHECK" != "ok" ]; then
  echo "[backup-db] GAGAL: integrity_check pada $OUT -> $CHECK" >&2
  rm -f "$OUT"
  exit 1
fi

# Rotasi: hapus backup lebih tua dari 14 hari.
find "$BACKUP_DIR" -type f -name 'omnigate-*.db*' -mtime +14 -delete 2>/dev/null || true

echo "[backup-db] OK: $OUT (integrity_check=ok)"
