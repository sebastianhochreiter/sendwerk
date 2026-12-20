#!/usr/bin/env bash
# Run only on a fresh CI runner. Fixture secrets exist solely in this process.
set -euo pipefail
binary="$(realpath "$1")"
test -x "$binary"
test -n "$RUNNER_TEMP"
project="sendwerk-authentik-$(openssl rand -hex 6)"
compose=(docker compose --project-name "$project" -f tests/e2e/authentik.compose.yml)
export AUTHENTIK_DISPOSABLE=1
export FIXTURE_DB_PASSWORD FIXTURE_SECRET_KEY AUTHENTIK_TOKEN AUTHENTIK_TEST_PASSWORD
FIXTURE_DB_PASSWORD="$(openssl rand -hex 24)"
FIXTURE_SECRET_KEY="$(openssl rand -hex 32)"
AUTHENTIK_TOKEN="$(openssl rand -hex 32)"
AUTHENTIK_TEST_PASSWORD="$(openssl rand -hex 24)"
for name in FIXTURE_DB_PASSWORD FIXTURE_SECRET_KEY AUTHENTIK_TOKEN AUTHENTIK_TEST_PASSWORD; do
  printf '::add-mask::%s\n' "${!name}"
done
cleanup() {
  "${compose[@]}" down -v --remove-orphans
}
trap cleanup EXIT
"${compose[@]}" up -d
AUTHENTIK_PROVIDER_ID="$(node tests/e2e/provision_authentik.js)"
export AUTHENTIK_PROVIDER_ID
node tests/e2e/saml_authentik.js "$binary"
