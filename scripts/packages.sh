#!/bin/sh
# .deb, .rpm and .apk packages (amd64 and arm64) from the binaries in an image built by the
# Dockerfile; each amd64 package is then installed in a matching distribution container.
# usage: IMAGE=rbackup:test scripts/packages.sh   (packages end up in dist/)
set -eu
IMAGE=${IMAGE:-rbackup:test}
NFPM=goreleaser/nfpm:v2.49.0
cd "$(dirname "$0")/.."
here=$(pwd -W 2>/dev/null || pwd)
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
rm -rf dist && mkdir -p dist/stage
ctr=$(docker create "$IMAGE")
trap 'docker rm -f "$ctr" >/dev/null 2>&1 || true' EXIT
for a in amd64:x86_64 arm64:aarch64; do
  arch=${a%%:*}
  docker cp "$ctr:/usr/local/share/rbackup/rbackup-${a##*:}" dist/stage/rbackup
  sed 's|/usr/local/bin/rbackup|/usr/bin/rbackup|' deploy/rbackup-agent.service > dist/stage/rbackup-agent.service
  sed 's|/usr/local/bin/rbackup|/usr/bin/rbackup|' deploy/rbackup-agent.openrc > dist/stage/rbackup-agent.openrc
  for p in deb rpm apk; do
    MSYS_NO_PATHCONV=1 docker run --rm -v "$here:/src" -w /src -e ARCH="$arch" -e VERSION="$VERSION" \
      "$NFPM" pkg -f packaging/nfpm.yaml -p "$p" -t dist/ >/dev/null
  done
done
rm -rf dist/stage
ls dist

# Install test: binary runs, service file in place.
check() { # image, install command
  MSYS_NO_PATHCONV=1 docker run --rm -v "$here/dist:/d:ro" "$1" sh -c "$2 && rbackup version" >/dev/null \
    || { echo "FAIL: package does not install on $1"; exit 1; }
}
check debian:stable-slim 'dpkg -i /d/rbackup_*_amd64.deb >/dev/null && test -f /usr/lib/systemd/system/rbackup-agent.service'
# unsigned packages: current rpm refuses them without --nosignature
check fedora:latest 'rpm -i --nosignature /d/rbackup-*.x86_64.rpm && test -f /usr/lib/systemd/system/rbackup-agent.service'
check alpine:3.22 'apk add -q --allow-untrusted /d/rbackup_*_x86_64.apk && test -x /etc/init.d/rbackup-agent'
echo "packages ok (Debian, Fedora, Alpine)"
