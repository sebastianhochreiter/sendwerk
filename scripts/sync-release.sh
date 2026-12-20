#!/usr/bin/env bash
set -euo pipefail
repo=sebastianhochreiter/sendwerk
latest() { gh api "repos/$repo/releases/latest" --jq .tag_name; }

if [[ $1 == verify ]]; then
  tag=$(latest)
  [[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]
  if [[ -n ${EVENT_TAG:-} && $EVENT_TAG != "$tag" ]]; then exit 0; fi
  # The last release before multi-platform images cannot be backfilled.
  if [[ $(printf '%s\n' v0.9.1 "$tag" | sort -V | head -1) != v0.9.1 ]]; then exit 0; fi
  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  if [[ $GITHUB_EVENT_NAME == release ]]; then
    # The GitHub UI can publish before the tag build finishes.
    # The checks completion hook will reconcile the finished build.
    count=$(gh release view "$tag" --json assets --jq '[.assets[].name | select(endswith(".sigstore.json"))] | length')
    if ((count < 2)); then echo 'Waiting for signed artifacts from checks'; exit 0; fi
  fi
  gh release download "$tag" --dir "$tmp" -p 'sendwerk-*-unknown-linux-musl*' -p sendwerk-sbom.cdx.json
  (
    cd "$tmp"
    jq -e '.bomFormat == "CycloneDX"' sendwerk-sbom.cdx.json
    bins=(sendwerk-{x86_64,aarch64}-unknown-linux-musl)
    # Older tags did not ship the optional minimal variant. If the tagged
    # workflow supports it, both signed native variants are mandatory.
    workflow=$(gh api "repos/$repo/contents/.github/workflows/checks.yml?ref=$tag" --jq .content | base64 -d)
    if [[ $workflow == *sendwerk-minimal-* ]]; then
      bins+=(sendwerk-minimal-{x86_64,aarch64}-unknown-linux-musl)
    fi
    for bin in "${bins[@]}"; do
      test "$(sha256sum "$bin")" = "$(cat "$bin.sha256")"
      cosign verify-blob --bundle "$bin.sigstore.json" \
        --certificate-identity "https://github.com/$repo/.github/workflows/checks.yml@refs/tags/$tag" \
        --certificate-oidc-issuer https://token.actions.githubusercontent.com "$bin"
    done
  )
  image="ghcr.io/$repo:$tag"
  digest=$(docker buildx imagetools inspect "$image" | awk '/^Digest:/ {print $2}')
  [[ $digest =~ ^sha256:[a-f0-9]{64}$ ]]
  docker buildx imagetools inspect --raw "ghcr.io/$repo@$digest" |
    jq -e '[.manifests[].platform | select(.os=="linux").architecture] | sort == ["amd64","arm64"]'
  # Copy without executing the downloaded image. Each platform must contain
  # the exact binary verified above, even if a registry tag was moved.
  for pair in amd64:x86_64 arm64:aarch64; do
    arch=${pair%:*}
    bin=sendwerk-${pair#*:}-unknown-linux-musl
    id=$(docker create --pull=always --platform "linux/$arch" "ghcr.io/$repo@$digest")
    docker cp "$id:/usr/local/bin/sendwerk" "$tmp/$arch"
    docker rm "$id"
    cmp "$tmp/$arch" "$tmp/$bin"
  done
  size=$(stat -c %s "$tmp/sendwerk-x86_64-unknown-linux-musl")
  python3 scripts/release_sync.py render "$tag" "$size" "$digest"
  git diff --check
  echo "STABLE_TAG=$tag" >> "$GITHUB_ENV"
  exit 0
fi

[[ $1 == publish ]]
: "${GH_TOKEN:?Set RELEASE_SYNC_TOKEN as documented in deploy/APPSTORES.md}"
tag=${STABLE_TAG:?}
gh auth setup-git
git config --global user.name 'sendwerk-release'
git config --global user.email 'github-actions[bot]@users.noreply.github.com'

sync_pr() (
  remote=$1
  shift
  git add -u -- "$@"
  git diff --cached --quiet && exit 0
  git diff --cached --check
  branch="release-sync/$tag-$(git write-tree)"
  git switch -c "$branch"
  git commit -m "Sync Sendwerk $tag release metadata"
  if git ls-remote --exit-code origin "refs/heads/$branch" >/dev/null; then
    git fetch origin "refs/heads/$branch"
    # Never merge a reused branch with different content or ancestry.
    test "$(git rev-parse FETCH_HEAD^{tree})" = "$(git rev-parse HEAD^{tree})"
    test "$(git rev-parse FETCH_HEAD^)" = "$(git rev-parse HEAD^)"
    sha=$(git rev-parse FETCH_HEAD)
  else
    git push origin "HEAD:refs/heads/$branch"
    sha=$(git rev-parse HEAD)
  fi
  pr=$(gh pr list -R "$remote" -H "$branch" -B main --json number --jq '.[0].number // empty')
  if [[ -z $pr ]]; then
    pr=$(gh pr create -R "$remote" -H "$branch" -B main --title "Sync Sendwerk $tag" \
      --body "Generated from the verified binaries and multi-platform image for $tag.")
  fi
  # Fine-grained personal tokens support the Actions API. The Checks API
  # would require a GitHub App. Match the exact PR head and workflow file.
  workflows='[".github/workflows/checks.yml",".github/workflows/quality.yml",".github/workflows/codeql.yml"]'
  if [[ $remote != "$repo" ]]; then workflows='[".github/workflows/test.yml"]'; fi
  # The CodeRabbit verdict gate is a pull_request_target workflow and therefore
  # not part of the pull_request runs above. Read its run through the Actions API
  # (RELEASE_SYNC_TOKEN has Actions read but no Checks permission). It is required
  # on the main repo and may wait up to 90 minutes for the OSS review quota.
  for attempt in {1..460}; do
    runs=$(gh api "repos/$remote/actions/runs?head_sha=$sha&event=pull_request" --jq '.workflow_runs')
    if jq -e 'any(.[]; .status=="completed" and .conclusion!="success" and .conclusion!="skipped")' \
        <<<"$runs" >/dev/null; then
      echo "::error::Failed checks on $pr"; exit 1
    fi
    if jq -e --argjson workflows "$workflows" '
        . as $runs |
        all($workflows[]; . as $workflow |
          any($runs[]; .path==$workflow and .conclusion=="success")) and
        all($runs[]; .status=="completed")' <<<"$runs" >/dev/null; then
      verdict=not-required
      if [[ $remote == "$repo" ]]; then
        verdict=$(gh api "repos/$remote/actions/runs?head_sha=$sha&event=pull_request_target" --jq '
          [.workflow_runs[] | select(.path == ".github/workflows/coderabbit-gate.yml")][0] |
          if . == null then "missing" else "\(.status) \(.conclusion)" end')
      fi
      if [[ $verdict == "not-required" || $verdict == "completed success" ]]; then
        test "$(latest)" = "$tag"
        test "$(gh api "repos/$remote/branches/main" --jq .commit.sha)" = "$(git rev-parse HEAD^)"
        gh api -X PUT "repos/$remote/pulls/${pr##*/}/merge" -f sha="$sha" -f merge_method=squash |
          jq -e '.merged == true'
        exit 0
      fi
      if [[ $verdict == completed\ * && $verdict != "completed success" ]]; then
        echo "::error::CodeRabbit verdict failed on $pr ($verdict)"
        exit 1
      fi
      echo "Waiting for CodeRabbit verdict on $pr ($verdict)"
    fi
    sleep 12
  done
  echo "::error::Timed out on $pr"; exit 1
)

sync_pr "$repo" README.md DEPLOY.md docs deploy docker-compose.yml
store="$RUNNER_TEMP/sendwerk-appstore"
gh repo clone "$repo-appstore" "$store" -- --depth 1 --branch main
python3 scripts/release_sync.py store "$tag" "$store"
cd "$store"
sync_pr "$repo-appstore" apps/sendwerk/config.json apps/sendwerk/docker-compose.json README.md
