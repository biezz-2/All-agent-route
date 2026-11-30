#!/usr/bin/env bash
# OmniGate production deploy — dipanggil GitHub Actions self-hosted runner
# (label biezz-4, job `deploy` di .github/workflows/ci.yml) setelah `verify`
# hijau pada push ke main/master.
#
# Alur: backup DB -> backup dist/ -> npm run build -> pm2 restart ->
# smoke test HTTP. Bila smoke test gagal: restore dist/ lama + restart
# pm2 lagi, lalu exit 1 (rollback build, BUKAN rollback DB — DB tidak
# pernah ditimpa oleh deploy).
#
# Env opsional:
#   OMNIGATE_DEPLOY_BASE_URL  default http://127.0.0.1:${OMNIGATE_PORT:-8640}
#                             (produksi: plain HTTP loopback :8640 —
#                             TLS diterminasi di reverse proxy di depan;
#                             lihat ecosystem.config.cjs)
set -euo pipefail

export PATH="/home/biezz/.local/node/bin:/home/biezz/.local/bin:$PATH"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$REPO_ROOT"

BASE_URL="${OMNIGATE_DEPLOY_BASE_URL:-http://127.0.0.1:${OMNIGATE_PORT:-8640}}"
BACKUP_DIR="$(mktemp -d /tmp/omnigate-deploy.XXXXXX)"
DIST_BACKED_UP=0

log() { echo "[deploy] $*"; }
fail() { log "GAGAL: $*" >&2; exit 1; }

restore_previous() {
  log "smoke test gagal — restore dist/ lama dan restart pm2 (rollback build)"
  if [ "$DIST_BACKED_UP" = "1" ] && [ -d "$BACKUP_DIR/dist" ]; then
    rm -rf dist
    cp -a "$BACKUP_DIR/dist" dist
  fi
  pm2 restart ecosystem.config.cjs --update-env || true
}

trap 'rm -rf "$BACKUP_DIR"' EXIT

command -v pm2 >/dev/null 2>&1 || fail "pm2 tidak ditemukan di PATH"
command -v curl >/dev/null 2>&1 || fail "curl tidak ditemukan di PATH"
command -v npm >/dev/null 2>&1 || fail "npm tidak ditemukan di PATH"

# --- 1. Backup database (SQLite WAL — aman saat daemon berjalan) -----------
log "1/6 backup database"
./scripts/backup-db.sh

# --- 2. Backup dist/ saat ini ----------------------------------------------
log "2/6 backup dist/ -> $BACKUP_DIR"
if [ -d dist ]; then
  cp -a dist "$BACKUP_DIR/dist"
  DIST_BACKED_UP=1
fi

# --- 3. Build ---------------------------------------------------------------
log "3/6 npm run build"
if ! npm run build; then
  restore_previous
  fail "npm run build"
fi

# --- 4. Restart PM2 ---------------------------------------------------------
log "4/6 pm2 restart ecosystem.config.cjs --update-env"
if ! pm2 restart ecosystem.config.cjs --update-env; then
  restore_previous
  fail "pm2 restart gagal"
fi

# --- 5. Smoke tests ---------------------------------------------------------
# Catatan: app butuh waktu bootstrap (pre-connect upstream, mis. supabase
# timeout 20s) sebelum Fastify listen — /health di-retry hingga 90 detik.
SMOKE_TMP="$(mktemp)"
trap 'rm -f "$SMOKE_TMP"; rm -rf "$BACKUP_DIR"' EXIT

http_code() { # $1=url  $2=extra curl args...
  local url="$1"; shift
  curl -sS -o /dev/null -w '%{http_code}' --max-time 10 "$@" "$url"
}

log "5/6 smoke test: GET /health (retry sampai 90s)"
HEALTH_OK=0
for _ in $(seq 1 45); do
  if [ "$(http_code "$BASE_URL/health" || echo 000)" = "200" ]; then
    HEALTH_OK=1
    break
  fi
  sleep 2
done
if [ "$HEALTH_OK" != "1" ]; then
  restore_previous
  fail "GET /health tidak return 200 dalam 90s"
fi

log "smoke test: POST /mcp tanpa token -> 401 + WWW-Authenticate"
MCP_CODE="$(curl -sS -o /dev/null -D "$SMOKE_TMP" -w '%{http_code}' --max-time 10 \
  -X POST "$BASE_URL/mcp" -H 'content-type: application/json' -d '{}' || echo 000)"
if [ "$MCP_CODE" != "401" ] || ! grep -qi '^WWW-Authenticate:.*Bearer' "$SMOKE_TMP"; then
  restore_previous
  fail "POST /mcp tanpa token: code=$MCP_CODE (harap 401 + WWW-Authenticate Bearer)"
fi

log "smoke test: POST /register tanpa auth -> 403 (DCR default OFF)"
REG_CODE="$(http_code "$BASE_URL/register" \
  -X POST -H 'content-type: application/json' -d '{}' || echo 000)"
if [ "$REG_CODE" != "403" ]; then
  restore_previous
  fail "POST /register: code=$REG_CODE (harap 403)"
fi

log "smoke test: Host: evil.invalid -> 403 (anti DNS-rebinding)"
HOST_CODE="$(http_code "$BASE_URL/health" -H 'Host: evil.invalid' || echo 000)"
if [ "$HOST_CODE" != "403" ]; then
  restore_previous
  fail "GET /health Host=evil.invalid: code=$HOST_CODE (harap 403)"
fi

# --- 6. Sukses ----------------------------------------------------------------
log "6/6 smoke test hijau — deploy selesai"
exit 0
