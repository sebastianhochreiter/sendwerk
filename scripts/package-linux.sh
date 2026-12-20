#!/usr/bin/env bash
# Run on each native runner. The container and the download use the same bytes.
set -euo pipefail
case "$(uname -m)" in
  x86_64) arch=amd64 ;;
  aarch64) arch=arm64 ;;
  *) exit 1 ;;
esac
target="$(uname -m)-unknown-linux-musl"
mkdir -p dist
install -m 755 "target/$target/release/sendwerk" "dist/sendwerk-$target"
(cd dist && sha256sum "sendwerk-$target" > "sendwerk-$target.sha256")
# Reuse the production runtime stage, replacing only the source of the binary.
grep -q '^COPY --from=build .* /usr/local/bin/sendwerk$' Dockerfile
sed -n '/^FROM .*\/alpine:/,$p' Dockerfile |
  sed "s|^COPY --from=build .* /usr/local/bin/sendwerk$|COPY sendwerk-$target /usr/local/bin/sendwerk|" |
  docker build -t "sendwerk:$arch" -f - dist
test "$(docker image inspect "sendwerk:$arch" --format '{{.Architecture}}')" = "$arch"
docker run -d --name smoke -p 127.0.0.1:8080:8080 "sendwerk:$arch"
trap 'docker rm -f smoke' EXIT
# Docker may accept the TCP connection before Sendwerk binds the port.
ready=false
for attempt in {1..30}; do
  if curl -fs --max-time 2 http://127.0.0.1:8080/status | grep -q '"status":"ok"'; then
    ready=true
    break
  fi
  sleep 1
done
if [[ $ready != true ]]; then
  docker inspect --format '{{.State.Status}} exit={{.State.ExitCode}}' smoke
  exit 1
fi
if [[ $GITHUB_REF == refs/tags/v* ]]; then
  docker save "sendwerk:$arch" | gzip > "dist/$arch.tar.gz"
fi

# Build a separate, SAML-free static release without replacing the full asset.
cargo build --release --locked -p sendwerk-api --no-default-features --target "$target"
minimal="sendwerk-minimal-$target"
install -m 755 "target/$target/release/sendwerk" "dist/$minimal"
bytes=$(stat -c %s "dist/$minimal")
echo "Minimal $target: $bytes bytes"
test "$bytes" -le $((5 * 1024 * 1024))
out="$(ldd "dist/$minimal" 2>&1 || true)"
grep -qE 'not a dynamic executable|statically linked' <<< "$out"
(cd dist && sha256sum "$minimal" > "$minimal.sha256")
sed -n '/^FROM .*\/alpine:/,$p' Dockerfile |
  sed "s|^COPY --from=build .* /usr/local/bin/sendwerk$|COPY $minimal /usr/local/bin/sendwerk|" |
  docker build -t "sendwerk-minimal:$arch" -f - dist
docker rm -f smoke
docker run -d --name smoke -p 127.0.0.1:8080:8080 "sendwerk-minimal:$arch"
ready=false
for attempt in {1..30}; do
  if curl -fs --max-time 2 http://127.0.0.1:8080/status | grep -q '"status":"ok"'; then
    ready=true
    break
  fi
  sleep 1
done
test "$ready" = true
