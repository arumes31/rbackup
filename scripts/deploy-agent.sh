#!/bin/sh
# Install or update the rbackup agent on a host over SSH.
#   scripts/deploy-agent.sh <ssh-alias> [rbackup-host-name]
# Uses the SSH config of the operator; the server must be running on $SERVER_SSH.
set -eu
SSH_HOST=$1
NAME=${2:-$1}
SERVER_SSH=${SERVER_SSH:?set SERVER_SSH (ssh alias of the server host)}
SERVER_URL=${SERVER_URL:?set SERVER_URL (agent URL of the server, e.g. http://<private-ip>:8470)}
here=$(cd "$(dirname "$0")/.." && pwd)
# the name goes into a remote shell command: letters, digits, '.', '-', '_' only
case $NAME in ''|.*|*[!A-Za-z0-9._-]*) echo "invalid host name: $NAME" >&2; exit 1 ;; esac
ARCH=$(ssh "$SSH_HOST" uname -m)
case $ARCH in x86_64|aarch64) ;; *) echo "$SSH_HOST: unsupported architecture $ARCH" >&2; exit 1 ;; esac
# Checksum of the binary, read over SSH from the server itself: the download over plain HTTP
# is checked against it before it runs as root.
SHA=$(ssh "$SERVER_SSH" "docker exec rbackup sha256sum /usr/local/share/rbackup/rbackup-$ARCH" | cut -d' ' -f1)
case $SHA in *[!0-9a-f]*|'') echo "cannot read the agent checksum from the server" >&2; exit 1 ;; esac

if ssh "$SSH_HOST" 'sudo -n test -f /etc/rbackup/agent.json'; then
  TOKEN=""
  echo "$SSH_HOST: already enrolled, updating binary"
else
  TOKEN=$(ssh "$SERVER_SSH" "docker exec rbackup rbackup host-add '$NAME'")
  echo "$SSH_HOST: enrolling as $NAME"
fi

{
  echo "SERVER_URL='$SERVER_URL'; TOKEN='$TOKEN'; SHA='$SHA'"
  # Strip CR (octal 015) so a Windows checkout cannot break the OpenRC shebang.
  echo "SYSTEMD_UNIT='$(tr -d '\015' < "$here/deploy/rbackup-agent.service")'"
  echo "OPENRC_UNIT='$(tr -d '\015' < "$here/deploy/rbackup-agent.openrc")'"
  cat <<'REMOTE'
set -eu
arch=$(uname -m)
url="$SERVER_URL/agent/binary?arch=$arch"
tmp=/usr/local/bin/rbackup.new
if command -v curl >/dev/null; then curl -fsS "$url" -o "$tmp"; else wget -qO "$tmp" "$url"; fi
if [ "$(sha256sum "$tmp" | cut -d' ' -f1)" != "$SHA" ]; then rm -f "$tmp"; echo "agent binary checksum mismatch" >&2; exit 1; fi
chmod 755 "$tmp"
"$tmp" version >/dev/null
mv "$tmp" /usr/local/bin/rbackup
# a manual deploy replaces any self-update in progress (no rollback to an older binary later)
rm -f /var/lib/rbackup/update.json /usr/local/bin/rbackup.old
if [ -n "$TOKEN" ]; then /usr/local/bin/rbackup enroll "$SERVER_URL" "$TOKEN"; fi
if command -v systemctl >/dev/null && [ -d /run/systemd/system ]; then
  printf '%s\n' "$SYSTEMD_UNIT" > /etc/systemd/system/rbackup-agent.service
  systemctl daemon-reload
  systemctl enable rbackup-agent >/dev/null 2>&1
  systemctl restart rbackup-agent
  systemctl is-active rbackup-agent
else
  printf '%s\n' "$OPENRC_UNIT" > /etc/init.d/rbackup-agent
  chmod 755 /etc/init.d/rbackup-agent
  rc-update add rbackup-agent default >/dev/null 2>&1 || true
  rc-service rbackup-agent restart
fi
echo "agent $(/usr/local/bin/rbackup version) running"
REMOTE
} | ssh "$SSH_HOST" 'sudo -n sh -s'
