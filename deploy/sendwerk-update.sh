#!/usr/bin/env bash
# Pull the newest Sendwerk release, verify its published checksum, swap the
# binary and fail closed when the instance does not answer afterwards. Database
# migrations and organization authorization make binary-only rollback unsafe.
#
# Defaults match the unit in this repository. Override with environment
# variables for a second instance, for example:
#   SENDWERK_BIN=/opt/sendwerk-files/sendwerk
#   SENDWERK_SERVICE=sendwerk-files
#   SENDWERK_HEALTH_URL=http://127.0.0.1:8095/status
set -euo pipefail

BIN="${SENDWERK_BIN:-/opt/sendwerk/sendwerk}"
SERVICE="${SENDWERK_SERVICE:-sendwerk}"
HEALTH_URL="${SENDWERK_HEALTH_URL:-http://127.0.0.1:8093/status}"
REPO="${SENDWERK_REPO:-sebastianhochreiter/sendwerk}"
case "${SENDWERK_ARCH:-$(uname -m)}" in
  x86_64|amd64) DEFAULT_ASSET="sendwerk-x86_64-unknown-linux-musl" ;;
  aarch64|arm64) DEFAULT_ASSET="sendwerk-aarch64-unknown-linux-musl" ;;
  *) DEFAULT_ASSET="" ;;
esac
ASSET="${SENDWERK_ASSET:-$DEFAULT_ASSET}"
[ -n "$ASSET" ] || { echo "unsupported architecture $(uname -m); set SENDWERK_ASSET" >&2; exit 1; }
LOCK="${SENDWERK_UPDATE_LOCK:-/run/lock/sendwerk-update.lock}"
MAINTENANCE_FILE="${SENDWERK_UPDATE_MAINTENANCE_FILE:-/var/lib/sendwerk-update/${SERVICE}.maintenance}"
DROPIN="/etc/systemd/system/${SERVICE}.service.d/sendwerk-update.conf"

log() { logger -t sendwerk-update -- "$*" 2>/dev/null || true; echo "$*"; }

exec 9>"$LOCK"
flock -n 9 || { log "another update is running"; exit 0; }

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

BASE="https://github.com/${REPO}/releases/latest/download"
curl -fsSL --retry 3 --retry-delay 5 --connect-timeout 20 --max-time 300 \
  -o "$WORK/$ASSET" "$BASE/$ASSET"
curl -fsSL --retry 3 --retry-delay 5 --connect-timeout 20 --max-time 60 \
  -o "$WORK/$ASSET.sha256" "$BASE/$ASSET.sha256"

EXPECTED="$(awk '{print $1}' "$WORK/$ASSET.sha256")"
ACTUAL="$(sha256sum "$WORK/$ASSET" | awk '{print $1}')"
if [ -z "$EXPECTED" ] || [ "$EXPECTED" != "$ACTUAL" ]; then
  log "checksum mismatch: expected '$EXPECTED', got '$ACTUAL'; leaving $BIN untouched"
  exit 1
fi

CURRENT="$(sha256sum "$BIN" 2>/dev/null | awk '{print $1}' || true)"
if [ "$ACTUAL" = "$CURRENT" ] && [ ! -e "$MAINTENANCE_FILE" ]; then
  log "already current ($ACTUAL)"
  exit 0
fi

BACKUP="${BIN}.prev"
install -d -m 755 "$(dirname "$DROPIN")"
install -d -m 755 "$(dirname "$MAINTENANCE_FILE")"
printf '[Service]\nEnvironment=SENDWERK_UPDATE_MAINTENANCE_FILE=%s\n' "$MAINTENANCE_FILE" >"$DROPIN"
touch "$MAINTENANCE_FILE"
systemctl daemon-reload
systemctl stop "$SERVICE"
cp -p "$BIN" "$BACKUP"
install -m 755 -o root -g root "$WORK/$ASSET" "${BIN}.new"
mv -f "${BIN}.new" "$BIN"
systemctl start "$SERVICE"

healthy=0
for _ in 1 2 3 4 5 6 7 8 9 10; do
  sleep 1
  if curl -fsS --max-time 5 "$HEALTH_URL" 2>/dev/null | grep -q '"status":"ok"'; then
    healthy=1
    break
  fi
done

if [ "$healthy" != "1" ]; then
  log "health check failed after update; maintenance remains active (repair the new version or restore matching binary and data backup)"
  exit 1
fi

rm -f "$MAINTENANCE_FILE"
VERSION="$(curl -fsS --max-time 5 "$HEALTH_URL" | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')"
log "updated to ${VERSION:-unknown version} ($ACTUAL)"
