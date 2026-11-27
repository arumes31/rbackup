#!/bin/sh
# Remove the rbackup agent from a host over SSH (service, binary, config, state).
#   scripts/uninstall-agent.sh <ssh-alias>
# Restore points of the host stay on the server; delete them and the host in the UI if wanted.
set -eu
SSH_HOST=${1:?usage: $0 <ssh-alias>}

ssh "$SSH_HOST" 'sudo -n sh -s' <<'REMOTE'
set -u
if command -v systemctl >/dev/null && [ -d /run/systemd/system ]; then
  systemctl disable --now rbackup-agent >/dev/null 2>&1 || true
  rm -f /etc/systemd/system/rbackup-agent.service
  systemctl daemon-reload
elif [ -x /etc/init.d/rbackup-agent ]; then
  rc-service rbackup-agent stop >/dev/null 2>&1 || true
  rc-update del rbackup-agent default >/dev/null 2>&1 || true
  rm -f /etc/init.d/rbackup-agent
fi
rm -f /usr/local/bin/rbackup /usr/local/bin/rbackup.new /usr/local/bin/rbackup.old /var/log/rbackup-agent.log
rm -rf /etc/rbackup /var/lib/rbackup /var/tmp/rbackup-*
echo "rbackup agent removed from $(hostname)"
REMOTE
