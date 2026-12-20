#!/usr/bin/env bash
# Install only CI tools, checking the upstream release asset digest before extraction.
set -euo pipefail
tool="$1"
dest="$2"
case "$tool" in
  actionlint)
    url=https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz
    digest=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8 ;;
  gitleaks)
    url=https://github.com/gitleaks/gitleaks/releases/download/v8.30.0/gitleaks_8.30.0_linux_x64.tar.gz
    digest=79a3ab579b53f71efd634f3aaf7e04a0fa0cf206b7ed434638d1547a2470a66e ;;
  trivy)
    url=https://github.com/aquasecurity/trivy/releases/download/v0.77.0/trivy_0.77.0_Linux-64bit.tar.gz
    digest=c9504e6ff8184b91e8e7266c84ad8538f76347f1e5488e07cb083855883cd9a6 ;;
  *) echo "Unsupported CI tool" >&2; exit 2 ;;
esac
test "$(uname -m)" = x86_64
mkdir -p "$dest"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location --retry 3 "$url" -o "$work/tool.tar.gz"
printf '%s  %s\n' "$digest" "$work/tool.tar.gz" | sha256sum --check
tar -xzf "$work/tool.tar.gz" -C "$work" "$tool"
install -m 0755 "$work/$tool" "$dest/$tool"
