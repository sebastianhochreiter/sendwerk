#!/usr/bin/env bash
# Die Durchläufe, die eine Einheitstest nicht abdeckt: echter HTTP-Verkehr,
# echte Signaturen, echte Chunks. Jedes Skript baut seine eigene Instanz auf
# seinem eigenen Port auf und räumt sie wieder ab; die Dateianfrage bekommt eine
# Instanz vom Runner, weil zwei Skripte dieselbe benutzen.
#
# Aufruf: tests/e2e/run.sh [pfad/zur/binary]
set -uo pipefail

BIN="${1:-target/x86_64-unknown-linux-musl/release/sendwerk}"
if [ ! -x "$BIN" ]; then
  echo "no binary at $BIN, build it first:" >&2
  echo "  cargo build --release --target x86_64-unknown-linux-musl" >&2
  exit 2
fi
BIN="$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")"
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
cd "$ROOT" || exit 2

total=0
failed=0
declare -a names=()

run() {
  local name="$1"
  shift
  total=$((total + 1))
  printf '\n== %s\n' "$name"
  if "$@"; then
    :
  else
    failed=$((failed + 1))
    names+=("$name")
  fi
}

run "Parallel downloads and memory" python3 "$HERE/download_bench.py" "$BIN"

# Startet eine Instanz, die sich die Anfrage-Durchläufe teilen.
start_request_instance() {
  local port="$1" work="$2"
  rm -rf "$work"
  mkdir -p "$work"
  SENDWERK_ADDR="127.0.0.1:$port" \
  SENDWERK_STORAGE="$work/chunks" \
  SENDWERK_DB="$work/db.redb" \
  SENDWERK_AUTH_REQUIRED=0 \
  SENDWERK_BASE_URL="http://127.0.0.1:$port" \
    "$BIN" >"$work/log" 2>&1 &
  echo $!
}

wait_ready() {
  local url="$1"
  for _ in $(seq 1 60); do
    curl -sf "$url/status" >/dev/null 2>&1 && return 0
    sleep 0.25
  done
  return 1
}

run "Downloadlimit und Fehlerseiten" python3 "$HERE/limitflow.py" "$BIN"
run "Virenscan vor dem Link" python3 "$HERE/scanflow.py" "$BIN"
run "Marke und Beschreibung" python3 "$HERE/brandflow.py" "$BIN"
run "Zugangscode per Mail" python3 "$HERE/codeflow.py" "$BIN"
run "OIDC mit echtem RSA und PKCE" python3 "$HERE/oidcflow.py" "$BIN"
if command -v node >/dev/null 2>&1; then
  if [[ "${GITHUB_ACTIONS:-}" == true ]]; then
    run "Playwright dependency audit" npm audit --prefix "$HERE" --audit-level=moderate
  fi
  run "Upload im Browser" node "$HERE/uploadflow.js" "$BIN"
  run "Verschluesselung im Browser" node "$HERE/e2eeflow.js" "$BIN"
fi
run "Webhook und OpenAPI" python3 "$HERE/hookflow.py" "$BIN"

# Zwei Instanzen, nicht eine: der zweite Durchlauf prüft die Bremse (20 Uploads
# je Stunde und Netzbereich), und die würde der erste Durchlauf schon verbraucht
# haben.
# Diese drei brauchen eine laufende Instanz und bekommen jede ihre eigene.
total=$((total + 3))
for pair in "8941:pwflow.py:Passwort, Vorschau, Download-Limit" \
            "8910:reqflow.py:Anfrage: Regeln" \
            "8931:reqflow2.py:Anfrage: Grenzen"; do
  port="${pair%%:*}"
  rest="${pair#*:}"
  script="${rest%%:*}"
  label="${rest#*:}"
  echo
  echo "== $label"
  PID="$(start_request_instance "$port" "/tmp/sendwerk-e2e-$port")"
  if wait_ready "http://127.0.0.1:$port"; then
    python3 "$HERE/$script" "http://127.0.0.1:$port" || { failed=$((failed + 1)); names+=("$label"); }
  else
    failed=$((failed + 1))
    names+=("$label: Instanz startete nicht")
    echo "the instance for $label did not come up" >&2
    tail -5 "/tmp/sendwerk-e2e-$port/log" >&2 || true
  fi
  kill "$PID" 2>/dev/null || true
  wait "$PID" 2>/dev/null || true
done

# Der Gast-Gutschein braucht die Anmeldepflicht, damit ein Transfer ohne
# Gutschein wirklich abgelehnt wird, und einen bekannten Zugangscode fuer den
# Einladenden. Der Gast selbst kommt nur mit dem Gutschein-Cookie durch.
total=$((total + 1))
echo
echo "== Gast-Gutschein"
work="/tmp/sendwerk-e2e-8935"
rm -rf "$work" && mkdir -p "$work"
SENDWERK_ADDR="127.0.0.1:8935" \
SENDWERK_STORAGE="$work/chunks" \
SENDWERK_DB="$work/db.redb" \
SENDWERK_AUTH_REQUIRED=1 \
SENDWERK_ACCESS_CODE="voucher-test-code" \
SENDWERK_BASE_URL="http://127.0.0.1:8935" \
  "$BIN" >"$work/log" 2>&1 &
PID=$!
if wait_ready "http://127.0.0.1:8935"; then
  python3 "$HERE/voucherflow.py" "http://127.0.0.1:8935" "voucher-test-code" \
    || { failed=$((failed + 1)); names+=("Gast-Gutschein"); }
else
  failed=$((failed + 1))
  names+=("Gast-Gutschein: Instanz startete nicht")
  echo "the voucher instance did not come up" >&2
  tail -5 "$work/log" >&2 || true
fi
kill "$PID" 2>/dev/null || true
wait "$PID" 2>/dev/null || true

echo
if [ "$failed" -eq 0 ]; then
  echo "$total von $total Durchläufen grün"
  exit 0
fi
printf '%s von %s Durchläufen rot:\n' "$failed" "$total"
printf '  - %s\n' "${names[@]}"
exit 1
