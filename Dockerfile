# Minifies the web UI (embedded into the binary); the repo keeps the readable sources.
# Build stages run on the build machine (BUILDPLATFORM); only the final stage is per target.
FROM --platform=$BUILDPLATFORM node:26.15.1-alpine@sha256:5f34ae846dc28d3666d2929d94301a3cf79ca946c36f467525ee869dfb171e33 AS web
WORKDIR /web
COPY web ./
RUN npm install -g --silent esbuild@0.28.2 && esbuild js/*.js app.css --minify --outdir=. --allow-overwrite --log-level=warning

# Builds static musl binaries for x86_64 and aarch64 (server and agent on both).
FROM --platform=$BUILDPLATFORM ghcr.io/rust-cross/cargo-zigbuild:0.25.1@sha256:e98041d7748fa23021dc2ceabd710cf86548bdec7e934da7cc6c152f15566e69 AS build
WORKDIR /src
COPY rust-toolchain.toml ./
RUN rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-pc-windows-gnu
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY --from=web /web ./web
RUN cargo zigbuild --locked --release --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl \
      --target x86_64-pc-windows-gnu && \
    mkdir -p /out/amd64 /out/arm64 && \
    cp target/x86_64-unknown-linux-musl/release/rbackup /out/amd64/ && \
    cp target/aarch64-unknown-linux-musl/release/rbackup /out/arm64/ && \
    cp target/x86_64-pc-windows-gnu/release/rbackup.exe /out/

FROM alpine:3.25.1@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e
# set by BuildKit: amd64 or arm64
ARG TARGETARCH
LABEL org.opencontainers.image.title="rbackup" \
      org.opencontainers.image.source="https://github.com/arumes31/rbackup" \
      org.opencontainers.image.description="Deduplicating backup server with web UI and host agents" \
      org.opencontainers.image.licenses="MIT"
COPY LICENSE THIRD_PARTY_LICENSES.html /usr/share/licenses/rbackup/
# Require the fixed BusyBox family on both release architectures (CVE-2026-124747).
RUN apk upgrade --no-cache \
 && apk add --no-cache --upgrade 'busybox>=1.38.0-r13' 'busybox-binsh>=1.38.0-r13' 'ssl_client>=1.38.0-r13' \
 && adduser -D -H -u 10001 rbackup && mkdir -p /data /usr/local/share/rbackup && chown rbackup /data
COPY --from=build /out/${TARGETARCH}/rbackup /usr/local/bin/rbackup
# agent binaries for both architectures (self-update and deploy), whatever the server runs on
COPY --from=build /out/amd64/rbackup /usr/local/share/rbackup/rbackup-x86_64
COPY --from=build /out/arm64/rbackup /usr/local/share/rbackup/rbackup-aarch64
# Windows agent (self-update, and to copy to a Windows host)
COPY --from=build /out/rbackup.exe /usr/local/share/rbackup/rbackup-windows-x86_64.exe
USER 10001
# Check the actual target filesystem, not the build argument or image metadata.
# QEMU can run foreign binaries on CI, so a smoke command alone is not enough.
RUN set -eu; \
    case "$(apk --print-arch)" in \
      x86_64) expected="62 0" ;; \
      aarch64) expected="183 0" ;; \
      *) echo "Unsupported image architecture" >&2; exit 1 ;; \
    esac; \
    machine="$(od -An -t u1 -j 18 -N 2 /usr/local/bin/rbackup | awk '{$1=$1; print}')"; \
    if [ "$machine" != "$expected" ]; then echo "rbackup entrypoint does not match the image architecture" >&2; exit 1; fi; \
    /usr/local/bin/rbackup version >/dev/null
ENV RBACKUP_DATA=/data
EXPOSE 8470
HEALTHCHECK --interval=60s --timeout=5s CMD wget -qO- "http://${RBACKUP_LISTEN:-127.0.0.1:8470}/healthz" >/dev/null || exit 1
ENTRYPOINT ["/usr/local/bin/rbackup"]
CMD ["server"]
