# Security policy

## Supported versions

rbackup has no tagged release yet. Fixes go to `main` and to the newest image, `ghcr.io/arumes31/rbackup:latest`. Older `sha-<commit>` images get no fixes: update the server first, then the agents (**Update agent** in the web UI).

## Report a vulnerability

Please report it privately: [open a security advisory](https://github.com/arumes31/rbackup/security/advisories/new). Do not use issues or pull requests.

Include the version (`rbackup version` or the image tag), what an attacker needs, the steps to reproduce it, and the impact. Remove keys, tokens, host names and backup data. Only the maintainers and you can read the report. We publish an advisory together with the fix and credit you if you like.

## What rbackup protects, and what it does not

- **Network:** the server speaks plain HTTP and belongs in a private, encrypted network (a VPN such as WireGuard). Never bind it to a public address. The one-line enroll command of the UI trusts that network; `scripts/deploy-agent.sh` checks the agent against a SHA-256 read over SSH.
- **Repository:** chunks and manifests are encrypted with XChaCha20-Poly1305, so a stolen copy without the key is unreadable. The server holds the key: whoever controls the server can read every backup.
- **Agents:** they run as root and carry out commands of the server from a closed set. Whoever controls the server can therefore write to the hosts through a restore. A compromised agent can read the chunks of its own running restore job and test for chunks that it can compute; it cannot read other hosts' restore points.
- **Agent updates:** the server signs them (Ed25519). This protects the way to the agent, not against a compromised server.
- **Retention lock:** restore points younger than `RBACKUP_RETENTION_LOCK_DAYS` cannot be deleted through the UI or by retention, so a stolen admin login cannot remove them. It does not stop somebody with access to the server's disk; keep a [copy](docs/operator-guide.md#copy-backups) elsewhere.
- **Exports and downloads** are not encrypted.
- **Packages** (`.deb`, `.rpm`, `.apk`) are not signed. Check them against the CI artifact.

These limits are known and need no report, but a way around a protection above does.
