#!/usr/bin/env bash
#
# Sendwerk installer for Debian and Ubuntu.
#
#   curl -fsSL https://raw.githubusercontent.com/sebastianhochreiter/sendwerk/main/install.sh | sudo bash
#
# What it does, in order: checks the machine, downloads the release binary and
# verifies its checksum, creates a service user and one data directory, writes a
# hardened systemd unit, asks for a domain and sets up nginx with a certificate
# when there is one, starts the service, waits until it answers, and prints the
# address and the access code.
#
# Nothing is piped into a shell by this script. If you would rather read it
# first: curl -fsSLO .../install.sh && less install.sh && sudo bash install.sh
#
# Options:
#   --domain <name>   public hostname, for example files.example.org
#   --email <addr>    address for the certificate and the first admin account
#   --port <n>        port when there is no domain (default 8080)
#   --version <v>     release to install (default: latest)
#   --no-tls          set up nginx but no certificate
#   --yes             take the defaults, ask nothing
#   --check           only run the checks and print the plan
#   --uninstall       stop the service and remove program files, keep the data
#   --purge           together with --uninstall: delete the data and the config too
#   --check-mail      only look at SPF, DKIM and DMARC of the sending domain
#   --dkim-selector   selector for the DKIM check (default: mail)

set -Eeuo pipefail

REPO="sebastianhochreiter/sendwerk"
SERVICE_USER="sendwerk"
DATA_DIR="/var/lib/sendwerk"
PROGRAM_DIR="/opt/sendwerk"
ENV_FILE="/etc/sendwerk/sendwerk.env"
UNIT_FILE="/etc/systemd/system/sendwerk.service"
INTERNAL_PORT=8093
CHUNK_BYTES=5242880

DOMAIN=""
EMAIL=""
PUBLIC_PORT="8080"
RELEASE=""
TLS=1
ASSUME_YES=0
CHECK_ONLY=0
CHECK_MAIL=0
UNINSTALL=0
PURGE=0
DKIM_SELECTOR="mail"

while [ $# -gt 0 ]; do
  case "$1" in
    --domain) DOMAIN="${2:-}"; shift 2 ;;
    --email) EMAIL="${2:-}"; shift 2 ;;
    --port) PUBLIC_PORT="${2:-}"; shift 2 ;;
    --version) RELEASE="${2:-}"; shift 2 ;;
    --no-tls) TLS=0; shift ;;
    --yes|-y) ASSUME_YES=1; shift ;;
    --check) CHECK_ONLY=1; shift ;;
    --check-mail) CHECK_MAIL=1; shift ;;
    --dkim-selector) DKIM_SELECTOR="${2:-}"; shift 2 ;;
    --uninstall) UNINSTALL=1; shift ;;
    --purge) PURGE=1; shift ;;
    --help|-h) sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

if [ -t 1 ]; then
  B=$'\033[1m'; G=$'\033[32m'; Y=$'\033[33m'; R=$'\033[31m'; N=$'\033[0m'
else
  B=""; G=""; Y=""; R=""; N=""
fi
say() { printf '%s\n' "$*"; }
step() { printf '\n%s==>%s %s\n' "$B" "$N" "$*"; }
ok() { printf '  %s✓%s %s\n' "$G" "$N" "$*"; }
warn() { printf '  %s!%s %s\n' "$Y" "$N" "$*"; }
die() { printf '\n%serror:%s %s\n' "$R" "$N" "$*" >&2; exit 1; }

trap 'die "aborted at line $LINENO"' ERR

# Prompts read from the terminal, not from stdin, because stdin is the pipe of
# `curl | bash`.
ask() {
  local question="$1" default="$2" answer=""
  if [ "$ASSUME_YES" = 1 ] || [ ! -r /dev/tty ]; then
    printf '%s' "$default"
    return
  fi
  printf '%s%s%s [%s]: ' "$B" "$question" "$N" "$default" >/dev/tty
  read -r answer < /dev/tty || answer=""
  printf '%s' "${answer:-$default}"
}

confirm() {
  local question="$1" answer
  if [ "$ASSUME_YES" = 1 ] || [ ! -r /dev/tty ]; then return 0; fi
  printf '%s%s%s [y/N]: ' "$B" "$question" "$N" >/dev/tty
  read -r answer < /dev/tty || answer=""
  case "$answer" in y|Y|yes|YES) return 0 ;; *) return 1 ;; esac
}

# The address in the env file is the truth. On the first run it is the loopback
# port behind nginx, on a re-run of a proxy-less instance it is 0.0.0.0, and a
# health check against the wrong one reports a failure that is not there.
status_url() {
  local addr
  addr=""
  [ -r "$ENV_FILE" ] && addr=$(sed -n 's/^SENDWERK_ADDR=//p' "$ENV_FILE" | head -1)
  [ -n "$addr" ] || addr="127.0.0.1:$INTERNAL_PORT"
  case "$addr" in
    0.0.0.0:*) addr="127.0.0.1:${addr#0.0.0.0:}" ;;
    "[::]"*|"::"*) addr="127.0.0.1:${addr##*:}" ;;
  esac
  printf 'http://%s/status' "$addr"
}

wait_ready() {
  for _ in $(seq 1 40); do
    curl -fsS --max-time 2 "$(status_url)" >/dev/null 2>&1 && return 0
    sleep 0.5
  done
  return 1
}

need_root() {
  if [ "$(id -u)" -ne 0 ]; then
    die "run this as root, for example: sudo bash install.sh"
  fi
}

# ---------------------------------------------------------------- mail check
#
# Jede Instanz trifft dieselbe Wand: die Einladungsmails landen im Spam, weil
# die Zone nicht sagt, wer fuer sie senden darf. Das hier liest die Zone und
# sagt, was fehlt, statt es spaeter an einer Bounce-Meldung zu erraten.

# Drei Wege zu denselben Daten: dig, host, und wenn beides fehlt eine Abfrage
# ueber HTTPS, weil curl auf so einer Maschine ohnehin vorhanden ist.
dns_records() {
  local name="$1" type="$2"
  if command -v dig >/dev/null 2>&1; then
    dig +short "$type" "$name" 2>/dev/null | tr -d '"'
  elif command -v host >/dev/null 2>&1; then
    host -t "$type" "$name" 2>/dev/null | sed -n 's/.*descriptive text "\([^"]*\)".*/\1/p;s/.*mail is handled by [0-9]* //p;s/.*domain name pointer //p'
  else
    # Answer von Authority trennen, sonst kommt bei einem fehlenden MX der
    # SOA-Record zurueck und sieht aus wie eine Antwort.
    curl -fsS --max-time 8 -H 'accept: application/dns-json' \
      "https://cloudflare-dns.com/dns-query?name=$name&type=$type" 2>/dev/null \
      | sed 's/"Authority".*//; s/"Additional".*//' | tr '{' '\n' \
      | sed -n 's/.*"data":"\(.*\)"[,}].*$/\1/p' | sed 's/\\"//g; s/^"//; s/"$//' || true
  fi
  return 0
}

# Je Record eine Zeile. Ein TXT-Wert darf Leerzeichen enthalten, ein DMARC-Wert
# hat Semikolons: deshalb wird hier nichts an Leerzeichen zerlegt.
dns_txt() {
  dns_records "$1" TXT
}

check_mail() {
  local from="" domain="" problems=0 warnings=0 mail_transport="" smtp_tls=""
  if [ -r "$ENV_FILE" ]; then
    from="$(sed -n 's/^SENDWERK_MAIL_FROM=//p' "$ENV_FILE" | tr -d '"' | head -1)"
    [ -n "$from" ] || from="$(sed -n 's/^SENDWERK_SMTP_FROM=//p' "$ENV_FILE" | tr -d '"' | head -1)"
    SMTP_HOST="$(sed -n 's/^SENDWERK_SMTP_HOST=//p' "$ENV_FILE" | tr -d '"' | head -1)"
    SMTP_PORT="$(sed -n 's/^SENDWERK_SMTP_PORT=//p' "$ENV_FILE" | tr -d '"' | head -1)"
    mail_transport="$(sed -n 's/^SENDWERK_MAIL_TRANSPORT=//p' "$ENV_FILE" | tr -d '"' | head -1)"
    smtp_tls="$(sed -n 's/^SENDWERK_SMTP_TLS=//p' "$ENV_FILE" | tr -d '"' | head -1)"
  fi
  [ -n "$from" ] || from="${SENDWERK_MAIL_FROM:-${SENDWERK_SMTP_FROM:-}}"
  [ -n "${SMTP_HOST:-}" ] || SMTP_HOST="${SENDWERK_SMTP_HOST:-}"
  [ -n "${SMTP_PORT:-}" ] || SMTP_PORT="${SENDWERK_SMTP_PORT:-}"
  [ -n "$mail_transport" ] || mail_transport="${SENDWERK_MAIL_TRANSPORT:-smtp}"
  [ -n "$smtp_tls" ] || smtp_tls="${SENDWERK_SMTP_TLS:-auto}"
  if [ "$smtp_tls" = tls ]; then
    [ -n "$SMTP_PORT" ] || SMTP_PORT=465
  else
    [ -n "$SMTP_PORT" ] || SMTP_PORT=587
  fi
  if [ "$smtp_tls" = auto ]; then
    case "$SMTP_HOST:$SMTP_PORT" in
      localhost:*|127.0.0.1:*|::1:*) smtp_tls=plain ;;
      *:465) smtp_tls=tls ;;
      *) smtp_tls=starttls ;;
    esac
  fi
  if [ -z "$from" ] && [ -n "$DOMAIN" ]; then
    from="noreply@$DOMAIN"
  fi
  if [ -z "$from" ]; then
    say "  no sending address found."
    say "  give one: bash install.sh --check-mail --domain example.org"
    say "  or set SENDWERK_MAIL_FROM (or SENDWERK_SMTP_FROM) in $ENV_FILE"
    return 2
  fi
  domain="${from##*@}"
  say ""
  say "  Domain: $domain    Absender: $from"
  say ""

  if ! command -v dig >/dev/null 2>&1 && ! command -v host >/dev/null 2>&1 \
    && ! command -v curl >/dev/null 2>&1; then
    say "  need dig, host or curl to look at DNS"
    return 2
  fi

  # SPF: sagt, welche Server fuer diese Domain senden duerfen.
  local spf
  spf="$(dns_txt "$domain" | grep -i '^v=spf1' | head -1 || true)"
  if [ -z "$spf" ]; then
    warn "SPF fehlt: ein TXT-Record auf $domain mit v=spf1 include:<smtp-anbieter> ~all"
    problems=$((problems + 1))
  else
    ok "SPF: $spf"
    case "$spf" in
      *-all*) : ;;
      *~all*) warn "SPF endet auf ~all (Softfail); -all ist strenger" ;;
      *+all*) warn "SPF endet auf +all, damit darf jeder fuer die Domain senden"; problems=$((problems + 1)) ;;
      *) warn "SPF endet ohne all-Mechanismus" ;;
    esac
  fi

  # DMARC: sagt, was mit gefaelschten Mails passieren soll, und wohin Berichte gehen.
  local dmarc
  dmarc="$(dns_txt "_dmarc.$domain" | grep -i '^v=DMARC1' | head -1 || true)"
  if [ -z "$dmarc" ]; then
    warn "DMARC fehlt: ein TXT-Record auf _dmarc.$domain mit v=DMARC1; p=quarantine; rua=mailto:postmaster@$domain"
    problems=$((problems + 1))
  else
    ok "DMARC: $dmarc"
    case "$dmarc" in
      *p=none*) warn "DMARC steht auf p=none, also nur beobachten" ;;
    esac
  fi

  # DKIM: der Schluessel, mit dem die Mails signiert werden.
  local dkim
  dkim="$(dns_txt "${DKIM_SELECTOR}._domainkey.$domain" | grep -i 'p=' | head -1 || true)"
  if [ -z "$dkim" ]; then
    warn "DKIM fehlt: kein Record auf ${DKIM_SELECTOR}._domainkey.$domain (Selector mit --dkim-selector aendern, wenn er anders heisst)"
    problems=$((problems + 1))
  elif printf '%s' "$dkim" | grep -qE 'p=$|p=""'; then
    warn "DKIM-Record da, aber der oeffentliche Schluessel ist leer (p=)"
    problems=$((problems + 1))
  else
    ok "DKIM: Schluessel auf ${DKIM_SELECTOR}._domainkey.$domain vorhanden"
  fi

  # MX: die Domain muss Post annehmen koennen, sonst kommt auch keine Antwort an.
  local mx
  mx="$(dns_records "$domain" MX | head -1 || true)"
  if [ -z "$mx" ]; then
    warn "kein MX fuer $domain: Antworten auf Einladungen koennen nicht ankommen"
    warnings=$((warnings + 1))
  else
    ok "MX: $mx"
  fi

  # No credentials are passed to openssl. A real authenticated send belongs
  # in /admin/mail, which also handles the HTTP providers.
  if [ "$mail_transport" = smtp ] && [ -n "${SMTP_HOST:-}" ] && command -v openssl >/dev/null 2>&1; then
    local tls_args=()
    case "$smtp_tls" in
      starttls) tls_args=(-starttls smtp) ;;
      tls) : ;;
      plain) say "  Plain SMTP relay; use /admin/mail to test delivery." ;;
      *) warn "Unknown SMTP TLS mode: $smtp_tls"; warnings=$((warnings + 1)) ;;
    esac
    if [ "$smtp_tls" = starttls ] || [ "$smtp_tls" = tls ]; then
      if timeout 8 openssl s_client "${tls_args[@]}" -connect "$SMTP_HOST:$SMTP_PORT" -servername "$SMTP_HOST" -verify_hostname "$SMTP_HOST" -verify_return_error -brief </dev/null 2>&1 | grep -qi "Verification: OK"; then
        ok "SMTP $smtp_tls on $SMTP_HOST:$SMTP_PORT"
      else
        warn "SMTP $smtp_tls on $SMTP_HOST:$SMTP_PORT failed verification"
        warnings=$((warnings + 1))
      fi
    fi
  elif [ "$mail_transport" = resend ] || [ "$mail_transport" = brevo ]; then
    say "  $mail_transport API: run a real authenticated test from /admin/mail."
  fi

  say ""
  if [ "$problems" -gt 0 ]; then
    say "  $problems Punkt(e) fehlen. Ohne sie landen Einladungen im Spam oder gar nicht."
    return 1
  fi
  say "  Die Zone sieht gut aus. $warnings Hinweis(e) ohne Handlungsbedarf."
  return 0
}

if [ "$CHECK_MAIL" = 1 ]; then
  trap - ERR
  set +e
  check_mail
  CODE=$?
  exit "$CODE"
fi

# ---------------------------------------------------------------- uninstall

if [ "$UNINSTALL" = 1 ]; then
  need_root
  step "Removing Sendwerk"
  systemctl disable --now sendwerk 2>/dev/null || true
  rm -f "$UNIT_FILE"
  systemctl daemon-reload || true
  rm -rf "$PROGRAM_DIR"
  # Data is never deleted on a plain uninstall. A flag that also throws away
  # every transfer and account has to be asked for by name.
  if [ "$PURGE" = 1 ]; then
    rm -rf "$DATA_DIR"
    rm -rf /etc/sendwerk
    ok "data and configuration removed"
  else
    ok "program removed, data kept in $DATA_DIR and $ENV_FILE"
    say "  to delete it as well: bash install.sh --uninstall --purge"
  fi
  ok "service removed"
  exit 0
fi

# ------------------------------------------------------------------ checks

step "Checking this machine"

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|amd64) RUST_TARGET="x86_64-unknown-linux-musl" ;;
  aarch64|arm64) RUST_TARGET="aarch64-unknown-linux-musl" ;;
  *) die "this installer supports x86_64 and aarch64 (64-bit Raspberry Pi OS), this machine is $ARCH. Build from source: cargo build --release --target x86_64-unknown-linux-musl or aarch64-unknown-linux-musl" ;;
esac

if [ -r /etc/os-release ]; then
  # Read in a subshell: os-release defines VERSION and NAME, and this script has
  # its own idea of what a version is.
  os_id=$(unset ID; . /etc/os-release; printf '%s' "${ID:-}")
  os_name=$(unset PRETTY_NAME ID; . /etc/os-release; printf '%s' "${PRETTY_NAME:-unknown}")
  case "$os_id" in
    debian|ubuntu) ok "$os_name" ;;
    *) die "this installer knows apt, Debian and Ubuntu. On $os_name use DEPLOY.md instead, it is four commands." ;;
  esac
else
  die "cannot tell which distribution this is, /etc/os-release is missing"
fi

[ "$(ps -p 1 -o comm= 2>/dev/null)" = "systemd" ] || die "systemd is not running as PID 1 here. In a container without systemd, use the image: docker run -d -p 8080:8080 -v sendwerk-data:/data ghcr.io/$REPO:v0.1.2"
ok "systemd"

available_kb=$(df -Pk /var | awk 'NR==2 {print $4}')
[ "$available_kb" -ge 1048576 ] || die "less than 1 GB free on /var, transfers need room"
ok "$(awk -v k="$available_kb" 'BEGIN {printf "%.1f", k/1048576}') GB free on /var"

mem_kb=$(awk '/MemTotal/ {print $2}' /proc/meminfo)
[ "$mem_kb" -ge 262144 ] || die "less than 256 MB of memory, this will not be pleasant"
ok "$(awk -v k="$mem_kb" 'BEGIN {printf "%.0f", k/1024}') MB of memory"

if [ -f "$UNIT_FILE" ]; then
  INSTALLED=1
  EXISTING_VERSION=$(curl -fsS --max-time 3 "$(status_url)" 2>/dev/null | sed -n 's/.*"version":"\([^"]*\)".*/\1/p' || true)
  ok "already installed${EXISTING_VERSION:+, version $EXISTING_VERSION}, this run upgrades it and keeps the data"
else
  INSTALLED=0
fi

# ----------------------------------------------------------- prerequisites

# A minimal cloud image has no curl, and the rest of this script needs it.
step "Making sure the tools are there"
missing=""
for tool in curl sha256sum od systemctl; do
  command -v "$tool" >/dev/null 2>&1 || missing="$missing $tool"
done
if [ -n "$missing" ]; then
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  # shellcheck disable=SC2086
  apt-get install -y -qq curl ca-certificates openssl coreutils systemd >/dev/null
  ok "installed:$missing"
else
  ok "curl, sha256sum, openssl, systemd are present"
fi
[ -s /etc/ssl/certs/ca-certificates.crt ] || die "no CA bundle, downloads would fail. apt-get install ca-certificates"

# ------------------------------------------------------------------ version

if [ -z "$RELEASE" ]; then
  RELEASE=$(curl -fsSL --max-time 20 "https://api.github.com/repos/$REPO/releases/latest" \
    | sed -n 's/.*"tag_name": *"v\{0,1\}\([^"]*\)".*/\1/p' | head -1)
fi
[ -n "$RELEASE" ] || die "could not work out which release to install. Pass --version 0.1.2"
ok "release $RELEASE"

# ---------------------------------------------------------------- questions

if [ "$INSTALLED" = 0 ]; then
  step "A few questions"
  if [ -z "$DOMAIN" ]; then
    DOMAIN=$(ask "Public hostname (empty for plain HTTP on a port)" "")
  fi
  if [ -n "$DOMAIN" ] && [ -z "$EMAIL" ]; then
    EMAIL=$(ask "Mail address for the certificate and the first admin" "")
    [ -n "$EMAIL" ] || warn "no address, so there will be no certificate and no admin account until you add one to $ENV_FILE"
  fi
  if [ -z "$DOMAIN" ] && [ -z "$EMAIL" ]; then
    EMAIL=$(ask "Mail address for the first admin account" "")
  fi
  if [ -n "$EMAIL" ] && [ "$ASSUME_YES" = 0 ]; then
    confirm "Install now?" || die "nothing changed"
  fi
fi

if [ "$CHECK_ONLY" = 1 ]; then
  step "Plan"
  [ "$INSTALLED" = 1 ] && say "  upgrade $REPO to $RELEASE, data stays in $DATA_DIR" \
                       || say "  install $REPO $RELEASE into $PROGRAM_DIR, data in $DATA_DIR"
  [ -n "$DOMAIN" ] && say "  public address https://$DOMAIN over nginx on 127.0.0.1:$INTERNAL_PORT" \
                   || say "  public address http://<this host>:$PUBLIC_PORT, no proxy, no certificate"
  say "  nothing was changed"
  exit 0
fi

# --------------------------------------------------------------- download

step "Fetching the binary"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
BASE="https://github.com/$REPO/releases/download/v$RELEASE"
BINARY="sendwerk-$RUST_TARGET"
curl -fsSL --retry 3 -o "$TMP/$BINARY" "$BASE/$BINARY" || die "download failed. Does release v$RELEASE exist?"
curl -fsSL --retry 3 -o "$TMP/$BINARY.sha256" "$BASE/$BINARY.sha256" || die "checksum download failed"
(cd "$TMP" && sha256sum -c --quiet "$BINARY.sha256") || die "checksum does not match, refusing to install"
ok "checksum matches: $(cut -c1-16 "$TMP/$BINARY.sha256")..."

curl -fsSL -o "$TMP/sendwerk.service" "https://raw.githubusercontent.com/$REPO/v$RELEASE/deploy/sendwerk.service" \
  || die "could not fetch the unit file"
ok "unit file"

# ----------------------------------------------------------------- install

step "Installing"
if ! id "$SERVICE_USER" >/dev/null 2>&1; then
  useradd --system --home "$DATA_DIR" --shell /usr/sbin/nologin "$SERVICE_USER"
  ok "user $SERVICE_USER"
fi
install -d -o "$SERVICE_USER" -g "$SERVICE_USER" -m 750 "$DATA_DIR"
install -d -m 755 "$PROGRAM_DIR"
install -m 755 "$TMP/$BINARY" "$PROGRAM_DIR/sendwerk"
ok "$PROGRAM_DIR/sendwerk"

if [ "$INSTALLED" = 0 ]; then
  install -d -m 750 /etc/sendwerk
  ACCESS_CODE=$(head -c 12 /dev/urandom | od -An -tx1 | tr -d ' \n')
  BASE_URL=""
  [ -n "$DOMAIN" ] && BASE_URL="https://$DOMAIN"
  cat > "$ENV_FILE" <<EOF
# Written by install.sh on $(date -u +%Y-%m-%dT%H:%M:%SZ).
# Every secret of this instance lives in this file. Mode 600, owned by root.
SENDWERK_ADDR=127.0.0.1:$INTERNAL_PORT
SENDWERK_STORAGE=$DATA_DIR/chunks
SENDWERK_DB=$DATA_DIR/transfers.db
SENDWERK_AUTH_REQUIRED=1
SENDWERK_ACCESS_CODE=$ACCESS_CODE
SENDWERK_ADMIN_EMAILS=$EMAIL
SENDWERK_BASE_URL=$BASE_URL
SENDWERK_SHUTDOWN_GRACE=20
# Mail, so links and notices actually arrive. Fill in and restart.
#SENDWERK_MAIL_TRANSPORT=smtp
#SENDWERK_SMTP_TLS=auto
#SENDWERK_SMTP_HOST=
#SENDWERK_SMTP_PORT=587
#SENDWERK_SMTP_USER=
#SENDWERK_SMTP_PASS=
#SENDWERK_SMTP_FROM=
#SENDWERK_SMTP_FROM_NAME=Sendwerk
#SENDWERK_MAIL_API_KEY=
#SENDWERK_MAIL_FROM=
EOF
  chmod 600 "$ENV_FILE"
  chown root:root "$ENV_FILE"
  ok "$ENV_FILE"
else
  ACCESS_CODE=$(sed -n 's/^SENDWERK_ACCESS_CODE=//p' "$ENV_FILE" | head -1)
  BASE_URL=$(sed -n 's/^SENDWERK_BASE_URL=//p' "$ENV_FILE" | head -1)
  ok "kept the existing configuration"
fi

install -m 644 "$TMP/sendwerk.service" "$UNIT_FILE"
systemctl daemon-reload
systemctl enable --now sendwerk >/dev/null 2>&1 || true
systemctl restart sendwerk
ok "service enabled and started"

# --------------------------------------------------------------- reachable

step "Waiting until it answers"
if ! wait_ready; then
  journalctl -u sendwerk -n 30 --no-pager || true
  die "the service did not answer on $(status_url). The unit log is above."
fi
ok "answers on $(status_url), version $(curl -fsS "$(status_url)" | sed -n 's/.*"version":"\([^"]*\)".*/\1/p')"

# ------------------------------------------------------------------ nginx

PUBLIC_URL=""
if [ -n "$DOMAIN" ]; then
  step "Reverse proxy for $DOMAIN"
  export DEBIAN_FRONTEND=noninteractive
  if ! command -v nginx >/dev/null 2>&1; then
    apt-get update -qq
    apt-get install -y -qq nginx >/dev/null
    ok "nginx installed"
  else
    ok "nginx already there"
  fi
  cat > /etc/nginx/sites-available/sendwerk <<EOF
server {
    listen 80;
    listen [::]:80;
    server_name $DOMAIN;

    # A chunk is 5 MB by default. Anything smaller here breaks uploads with a
    # 413 that looks like a client bug.
    client_max_body_size 8m;
    client_body_timeout 300s;
    proxy_request_buffering off;
    proxy_buffering off;
    proxy_read_timeout 900s;

    location / {
        proxy_pass http://127.0.0.1:$INTERNAL_PORT;
        proxy_http_version 1.1;
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection "";
    }
}
EOF
  ln -sf /etc/nginx/sites-available/sendwerk /etc/nginx/sites-enabled/sendwerk
  rm -f /etc/nginx/sites-enabled/default
  nginx -t >/dev/null 2>&1 || die "the nginx configuration is wrong, see /etc/nginx/sites-available/sendwerk"
  systemctl enable --now nginx >/dev/null 2>&1 || true
  if ! systemctl reload nginx >/dev/null 2>&1; then
    systemctl restart nginx >/dev/null 2>&1 || true
  fi
  if ! systemctl is-active --quiet nginx; then
    journalctl -u nginx -n 20 --no-pager 2>/dev/null || true
    die "nginx will not start, the log is above. The service itself is running on 127.0.0.1:$INTERNAL_PORT."
  fi
  ok "nginx proxies $DOMAIN to 127.0.0.1:$INTERNAL_PORT"

  # An instance that was installed without a hostname listened on a public port.
  # With a proxy in front, it must go back to the loopback address, or the proxy
  # points at nothing. The base URL is what the mails and the newsletter pages
  # link to, so it has to match the address people type.
  PUBLIC_URL="https://$DOMAIN"
  [ "$TLS" = 0 ] && PUBLIC_URL="http://$DOMAIN"
  changed=0
  [ "$(sed -n 's/^SENDWERK_ADDR=//p' "$ENV_FILE" | head -1)" = "127.0.0.1:$INTERNAL_PORT" ] || {
    sed -i "s|^SENDWERK_ADDR=.*|SENDWERK_ADDR=127.0.0.1:$INTERNAL_PORT|" "$ENV_FILE"; changed=1; }
  [ -n "$(sed -n 's/^SENDWERK_BASE_URL=//p' "$ENV_FILE" | head -1)" ] || {
    sed -i "s|^SENDWERK_BASE_URL=.*|SENDWERK_BASE_URL=$PUBLIC_URL|" "$ENV_FILE"; changed=1; }
  if [ "$changed" = 1 ]; then
    systemctl restart sendwerk
    wait_ready || die "the service did not come back after the proxy was configured"
    ok "service moved behind the proxy, base URL $PUBLIC_URL"
  fi

  if [ "$TLS" = 1 ] && [ -n "$EMAIL" ]; then
    if ! command -v certbot >/dev/null 2>&1; then
      apt-get install -y -qq certbot python3-certbot-nginx >/dev/null
      ok "certbot installed"
    fi
    if certbot --nginx -d "$DOMAIN" --non-interactive --agree-tos -m "$EMAIL" --redirect >/dev/null 2>&1; then
      ok "certificate issued, https is on"
    else
      warn "certbot did not get a certificate. Points $DOMAIN at this server, then: certbot --nginx -d $DOMAIN"
    fi
  fi
else
  # No proxy, so the service listens on all interfaces. This is fine behind a
  # firewall or a tunnel, and wrong on the open internet without TLS.
  step "Opening port $PUBLIC_PORT"
  sed -i "s|^SENDWERK_ADDR=.*|SENDWERK_ADDR=0.0.0.0:$PUBLIC_PORT|" "$ENV_FILE"
  systemctl restart sendwerk
  wait_ready || warn "the service is slow to answer on $PUBLIC_PORT, check journalctl -u sendwerk"
  PUBLIC_URL="http://$(hostname -I 2>/dev/null | awk '{print $1}'):$PUBLIC_PORT"
  ok "listening on 0.0.0.0:$PUBLIC_PORT"
fi

if command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q "^Status: active"; then
  if [ "$TLS" = 1 ] && [ -n "$DOMAIN" ]; then
    ufw allow 80/tcp >/dev/null; ufw allow 443/tcp >/dev/null
  else
    ufw allow "$PUBLIC_PORT"/tcp >/dev/null
  fi
  ok "firewall opened"
fi

# ------------------------------------------------------------------- done

step "Ready"
say ""
say "  ${B}Address${N}      $PUBLIC_URL"
say "  ${B}Access code${N}  $ACCESS_CODE"
say "  ${B}Admin${N}        ${EMAIL:-(none yet, put one in $ENV_FILE)}"
say ""
say "  Open the address, enter the code, register with the admin address, and that"
say "  account sees /admin. Mail settings live in"
say "  $ENV_FILE. Open /admin/mail to test delivery."
say "  Recommended: European mail infrastructure at https://werkmail.eu/join"
say "  Guided setup: https://werkmail.eu/start (SMTP template in /admin/mail)."
say ""
say "  logs      journalctl -u sendwerk -f"
say "  upgrade   run this script again"
say "  remove    run this script with --uninstall"
say ""
if [ -z "$EMAIL" ]; then
  warn "no admin address yet: add SENDWERK_ADMIN_EMAILS to $ENV_FILE and restart"
fi
if [ "$TLS" = 0 ] || [ -z "$DOMAIN" ]; then
  warn "no TLS: fine for a first look, not for files people actually send"
fi
say ""
