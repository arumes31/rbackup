#!/bin/sh
# The agent needs enrolling before it can start: only make the service known.
if command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ]; then
  systemctl daemon-reload || true
fi
echo "rbackup installed. Agent: rbackup enroll <server URL> <token>, then enable the rbackup-agent service."
exit 0
