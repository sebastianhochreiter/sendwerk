#!/usr/bin/env bash
# Exercise the publish path with real Git and simulated GitHub responses.
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp" RUNNER_TEMP="$tmp" PATH="$tmp:$PATH"
export GH_TOKEN=offline STABLE_TAG=v0.9.1
git config --global user.name test
git config --global user.email test@example.com
mkdir "$tmp/work"
cp -r scripts deploy docs docker-compose.yml README.md DEPLOY.md "$tmp/work/"
cd "$tmp/work"
git init -q -b main
git add .
git commit -qm initial
git clone -q --bare . "$tmp/local.git"
git remote add origin "$tmp/local.git"
echo update >> README.md
cat > "$tmp/gh" <<'STUB'
#!/usr/bin/env bash
set -eu
case "$1 $2 ${3:-}" in
  'auth setup-git '|'pr list -R') ;;
  'pr create -R') echo https://github.com/example/example/pull/42 ;;
  'api '*'/releases/latest --jq') echo "$STABLE_TAG" ;;
  'api '*'/actions/runs?'*)
    jq -n --arg status "$RESULT" '["checks","quality","codeql"] | map({status:"completed",path:(".github/workflows/"+. + ".yml"),conclusion:$status})' ;;
  'api '*'/actions/runs?*event=pull_request_target'*) printf '%s\n' "${VERDICT:-completed success}" ;;
  'api '*'/branches/main --jq') git rev-parse main ;;
  'api -X PUT')
    test "$4" = repos/sebastianhochreiter/sendwerk/pulls/42/merge
    test "$6" = "sha=$(git rev-parse FETCH_HEAD)"
    touch "$HOME/merged"
    echo '{"merged":true}' ;;
  'repo clone sebastianhochreiter/sendwerk-appstore')
    # Stop at the second repo. Its metadata is covered in the Python tests.
    touch "$HOME/store"
    exit 23 ;;
  *) echo "Unexpected command: $*" >&2; exit 1 ;;
esac
STUB
chmod +x "$tmp/gh"
if RESULT=failure bash scripts/sync-release.sh publish >"$tmp/failure.log"; then exit 1; fi
grep -q "Failed checks on" "$tmp/failure.log"
test ! -f "$tmp/merged"
test ! -f "$tmp/store"
git switch main
echo update >> README.md
git branch -D "$(git branch --list 'release-sync/*' | xargs)"
if RESULT=success VERDICT="completed failure" bash scripts/sync-release.sh publish >"$tmp/verdict.log"; then exit 1; fi
grep -q "CodeRabbit verdict failed" "$tmp/verdict.log"
test ! -f "$tmp/merged"
test ! -f "$tmp/store"
git switch main
echo update >> README.md
git branch -D "$(git branch --list 'release-sync/*' | xargs)"
code=0
RESULT=success bash scripts/sync-release.sh publish || code=$?
test "$code" = 23
test -f "$tmp/merged"
test -f "$tmp/store"
