# Sendwerk in a container.
#
# The build stage compiles the static musl binary, the runtime stage holds
# nothing but the binary and an empty data directory. No shell tools from the
# build end up in the image, and nothing in it runs as root.
#
#   docker build -t sendwerk .
#   docker run -d -p 8080:8080 -v sendwerk-data:/data sendwerk
#
# The volume is not optional. It carries the redb file with accounts, transfers
# and sessions; without it every restart loses the instance.

# Base images come from the AWS public mirror of the Docker official images, and
# the build stage is the slim variant. The full rust image has one 209 MB layer
# that stalled at the same byte, again and again, on the CI runners, whichever
# registry served it, and this build gates every merge. The slim image has no
# such layer; musl-tools and pkg-config are installed below anyway.
FROM public.ecr.aws/docker/library/rust:1.100-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS build

# ring assembles C, so the musl target needs a musl C compiler even though the
# result is a static Rust binary.
# Keep the release compiler aligned with CI. The pinned base provides rustup.
ENV RUSTUP_TOOLCHAIN=1.100.1
RUN apt-get update \
 && apt-get install -y --no-install-recommends musl-tools pkg-config \
 && rm -rf /var/lib/apt/lists/* \
 && rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal --target x86_64-unknown-linux-musl

WORKDIR /src
COPY .cargo ./.cargo
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
ENV CC_x86_64_unknown_linux_musl=musl-gcc
RUN cargo build --release --locked --target x86_64-unknown-linux-musl \
 && strip target/x86_64-unknown-linux-musl/release/sendwerk

FROM public.ecr.aws/docker/library/alpine:3.22@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f

# The base image is rebuilt rarely; security fixes for openssl and busybox land
# in the package index first. Upgrading here means the image is never older than
# its fixes (found by the Trivy scan in security.yml).
RUN apk upgrade --no-cache \
 && addgroup -g 10001 sendwerk \
 && adduser -D -H -u 10001 -G sendwerk sendwerk \
 && mkdir -p /data \
 && chown sendwerk:sendwerk /data

COPY --from=build /src/target/x86_64-unknown-linux-musl/release/sendwerk /usr/local/bin/sendwerk

# Sign in is on by default here, because a container on a hosting platform is
# reachable from the internet the moment it starts. The first start then makes an
# access code, stores it in /data/access-code.txt and prints it once, so there is
# a way in without anyone preparing an environment variable beforehand.
ENV SENDWERK_ADDR=0.0.0.0:8080 \
    SENDWERK_STORAGE=/data/chunks \
    SENDWERK_DB=/data/transfers.db \
    SENDWERK_AUTH_REQUIRED=1

VOLUME ["/data"]
EXPOSE 8080
USER sendwerk
WORKDIR /data

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s \
  CMD wget -qO- http://127.0.0.1:8080/status || exit 1

ENTRYPOINT ["/usr/local/bin/sendwerk"]
