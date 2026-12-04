#!/bin/sh
# Regenerates THIRD_PARTY_LICENSES.html from Cargo.lock (cargo-about in Docker).
# Git Bash on Windows: MSYS_NO_PATHCONV=1
set -eu
cd "$(dirname "$0")/.."
docker run --rm -e OWNER="$(id -u):$(id -g)" -v "$PWD:/src" rust:1.99.1-alpine sh -ec '
  apk add -q musl-dev
  cd / && cargo install --locked --features cli --root /opt/about cargo-about@0.9.3
  cd /src && /opt/about/bin/cargo-about generate --fail about.hbs -o THIRD_PARTY_LICENSES.html
  chown "$OWNER" THIRD_PARTY_LICENSES.html'
