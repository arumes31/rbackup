<p align="center">
  <picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/banner-dark.svg">
  <img src=".github/assets/banner-light.svg" alt="rbackup — Encrypted backups you can restore" width="100%">
</picture>
</p>

# rbackup

Deduplicating, encrypted backup system for a fleet of Linux servers. One Rust binary
provides the server (scheduler, repository, web UI) and the agent that runs on each host.

- **Small transfers:** only chunks the server has never seen are uploaded, so daily backups move little data.
- **Consistent databases:** PostgreSQL, MySQL/MariaDB, MongoDB, Redis and SQLite are dumped online, natively or in Docker.
- **Checked, not hoped for:** every chunk is verified on a schedule and test restores run weekly; damaged chunks heal on the next backup.
- **Recoverable without the server:** a copy of the repository and its key is enough to list and restore files.

<p align="center">
  <img src="assets/readme/how-it-works.svg" width="100%" alt="Agents on each host dial out to the server and long-poll for commands, ask which chunks are new and upload only those. The server encrypts them into the repository and keeps sessions and alerts in SQLite.">
</p>

## Screenshots

All taken from the demo environment of `scripts/screenshots.sh` (made-up hosts and data).

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset=".github/assets/demo-tour-still.webp">
  <img src=".github/assets/demo-tour.webp" width="100%" alt="Four existing demo screenshots: backup jobs, restore points, file restore and the health view">
</picture>

<details>
<summary><b>Every view</b> (click to expand)</summary>

| | |
|---|---|
| ![Login](assets/screenshots/login.png) Login | ![Dark theme](assets/screenshots/home-dark.png) Dark theme |
| ![Last 24 hours](assets/screenshots/home-last-24-hours.png) Last 24 hours | ![Restore points per host](assets/screenshots/restore-points.png) Restore points |
| ![Host restore points](assets/screenshots/host-snapshots.png) Host: restore points | ![Host charts](assets/screenshots/host-charts.png) Host: charts |
| ![Host sessions](assets/screenshots/host-jobs.png) Host: sessions | ![Host restores](assets/screenshots/host-restores.png) Host: restores |
| ![Host job settings](assets/screenshots/host-config.png) Host: job settings | ![Detected databases](assets/screenshots/host-databases.png) Host: databases & services |
| ![Restore point browser](assets/screenshots/browser-folder.png) Restore point browser | ![Database dumps in a restore point](assets/screenshots/browser-database-dumps.png) Database dumps |
| ![File restore wizard](assets/screenshots/restore-wizard.png) Restore wizard | ![Compare two restore points](assets/screenshots/compare.png) Compare restore points |
| ![History](assets/screenshots/history.png) History | ![Session details](assets/screenshots/session-details.png) Session details |
| ![Calendar](assets/screenshots/calendar.png) Calendar | ![Health](assets/screenshots/health.png) Health |
| ![Alerts](assets/screenshots/alerts.png) Alerts | ![General settings](assets/screenshots/settings-general.png) Settings: general |
| ![E-mail alerts](assets/screenshots/settings-mail.png) Settings: e-mail alerts | ![Users](assets/screenshots/settings-users.png) Settings: users |
| ![Repository key](assets/screenshots/settings-key.png) Settings: repository key | ![Audit log](assets/screenshots/settings-audit.png) Settings: audit log |

</details>

## Quick start

```sh
# on the server host
D=/srv/rbackup; mkdir -p $D/data $D/keys && chown 10001 $D/data $D/keys
cat > .env <<EOF
RBACKUP_IMAGE=rbackup:local
RBACKUP_LISTEN=<private address>:8470
RBACKUP_DATA_DIR=$D/data
RBACKUP_KEYS_DIR=$D/keys
TZ=<your time zone>
EOF
docker compose build && docker compose up -d
cat $D/data/initial-admin-password

# from the operator machine (uses ~/.ssh/config), per host:
SERVER_SSH=<server ssh alias> SERVER_URL=http://<private address>:8470 scripts/deploy-agent.sh <ssh-alias>
```

Without ssh, install a package on the host instead (built by CI as the `packages` artifact, or
locally with `scripts/packages.sh`): `.deb`, `.rpm` and `.apk` for amd64 and arm64 put the binary in
`/usr/bin/rbackup` and the agent service in place, not yet enabled. The packages are not signed
(hence `--nosignature` and `--allow-untrusted`); check them against the CI artifact:

```sh
sudo dpkg -i rbackup_*_amd64.deb            # or: rpm -i --nosignature rbackup-*.rpm / apk add --allow-untrusted rbackup_*.apk
sudo rbackup enroll http://<server>:8470 <token>   # token: Add host in the UI, or rbackup host-add
sudo systemctl enable --now rbackup-agent   # Alpine: rc-update add rbackup-agent && rc-service rbackup-agent start
```

The server image is published for linux/amd64 and linux/arm64 (e.g. a Raspberry Pi 4/5); both
carry agent binaries for both architectures.

Running `deploy-agent.sh` again on an enrolled host updates the agent binary. The UI also has
**Update agent**, which makes the agent fetch the server's build for its own architecture and restart.
Before running it yourself, see [Adapting to your environment](#adapting-to-your-environment).

### Verify the first backup

1. On a disposable host, choose a small test folder in **Home → Backup jobs → Edit**.
2. Select the job and choose **Start**. Check the completed session and open its
   new restore point.
3. Restore a test file to a separate directory and compare it with the original.
   Export the repository key and keep it offline before relying on the backup.

The default Compose image is `ghcr.io/arumes31/rbackup:latest` for
`linux/amd64` and `linux/arm64`. Omit `RBACKUP_IMAGE=rbackup:local` and use
`docker compose pull && docker compose up -d` if you want to use that image instead
of the source build above. Back up the data and keys before replacing an existing
server. This does not enroll agents for you.

## How it works

- **Server**: a Docker container that keeps its data (repository and SQLite) and the repository key in two host directories. The web UI and API listen on a private (VPN) address only.
- **Agent**: a static binary run by systemd or OpenRC on each host, for x86_64 and aarch64. It dials out to the server and long-polls for commands from a closed set: backup, restore, DB reload, detect, update, key rotation. Hosts need no open ports. It runs at the lowest CPU and idle I/O priority (set by the agent itself, so OpenRC hosts get it too).
- **Data path**: the agent splits files into content-defined chunks (FastCDC, about 1 MiB), hashes them with BLAKE3 and uploads only chunks the server doesn't have yet, zstd-compressed. Existence checks, compression and uploads run in three worker threads; data that does not compress (media, archives) is stored with the fastest zstd level. Chunk IDs are keyed BLAKE3 hashes (the key is derived from the repository key and handed to the agents with each job), so the chunk file names do not reveal whether a known file is stored. The server re-checks each ID, encrypts the chunk with XChaCha20-Poly1305 and stores it under `repo/chunks/`; chunks smaller than 64 KiB (typically small files) are appended to pack files under `repo/packs/` to keep the file count down. Small chunk files of older repositories are moved into packs by the next maintenance run. **Repositories with packs cannot be read by versions before 0.5.0.** Snapshot manifests are stored encrypted under `repo/snapshots/<host>/`.
- **Backup types**:
  - Incremental (daily): files whose size, mtime, ctime and inode are unchanged reuse their previous chunk lists. The agent keeps the last committed manifest in `/var/lib/rbackup`, so the server sends it only when it is no longer the newest.
  - Full (weekly, Sunday by default): every file is read and hashed again.
  - Memory: the agent reads the parent manifest once (no second copy) and sizes its upload buffers and worker count from the free memory (one worker and small batches on hosts with little RAM), so small VPSes do not swap during backups. Progress is reported from a separate thread every 5 s, also while one huge file is read; Stop takes effect within seconds.
  - Interrupted runs resume: every 5 minutes the agent saves the entries it has uploaded; a retried backup does not read those files again (as long as the server still has their chunks).

  Every restore point can be restored on its own.
- **Captured per file**: content, owner, mode, times, symlink targets and extended attributes (POSIX ACLs, file capabilities, SELinux labels; also for unchanged files). Sparse files are restored with holes. On restore, ACLs a file would inherit from the target directory's default ACL are removed when the backup recorded none (backups made by 0.5.0+).
- **Per host** (Job settings → Storage and network):
  - bandwidth limit for uploads and restores, plus optional time windows (`mon-fri 08:00-18:00 20000`, `* 22:00-06:00 0`; first match wins, 0 = unlimited) that change the limit during a running backup or restore (agents 0.6.0+);
  - stay on one filesystem (other filesystems mounted below an include are skipped);
  - read from filesystem snapshots: btrfs and ZFS snapshots, or LVM snapshots when the volume group has free space (10% of the volume, at least 1 GiB). Each filesystem is snapshotted just before the walk and the snapshot is removed afterwards; others are read live. Nested btrfs subvolumes are not part of a snapshot. Off by default.
- **Docker**: each restore point records the running containers, their images and mounts (not their environment, which holds passwords). The restore point browser shows which container used a folder.
- **Docker volumes by name**: `volume:<name>` (or `volume:*` for all) in the include or exclude list is resolved to the volume's mount point at backup time.
- **Ignored files** (per job): name patterns such as `*.tmp` or absolute path patterns such as `/home/*/.cache` (`*`, `?`) are never backed up. New and existing jobs start with common temp and editor files (`*.tmp`, `*.swp`, `*~`, `~$*`, `*.part`, ...); remove any you want backed up.
- **Includes/excludes**: an explicit include wins over a default exclude that covers it (e.g. including `/mnt/usb1` although `/mnt` is excluded by default). Pseudo/network filesystems and swap files are always skipped; files deleted during the walk are not reported.
- **Resilience**: the agent retries failed requests (server restart, network blip, 503 during maintenance) for up to 5 minutes.
- **Retention**: the 14 newest restore points per host, configurable per host. Protected restore points are never pruned and count towards the limit; the newest unprotected one is always kept, even when protected ones fill the limit. Data no longer referenced is removed by the daily maintenance GC.
- **GFS retention** (optional, per job): also keep the newest restore point of each of the last N days, ISO weeks, months and years (in the job's time zone), on top of the newest N.
- **Retention lock**: restore points younger than 7 days cannot be deleted, neither by retention nor by an admin in the UI, so a stolen admin login cannot wipe the recent backups. It is set only on the server (`RBACKUP_RETENTION_LOCK_DAYS`, 0 = off).
- **Schedule**: daily at 05:00 in the configured time zone (UTC by default), with a 0–15 minute random offset per host and at most 3 hosts at a time. If the agent is offline, the job is retried until 09:00 and then marked *missed*.

### Upgrading to 0.6.0: keyed chunk IDs

Repositories created by 0.6.0 use keyed chunk IDs from the start. Older repositories keep plain BLAKE3 IDs until you
press **Health → Migrate chunk IDs**:

1. Update the server, then every agent (agents before 0.6.0 cannot back up or restore from a keyed repository; the server refuses those jobs with a message to update).
2. Start the migration. It stores every chunk again under its keyed ID, rewrites every restore point and finally removes the old chunks, so it needs free space of about the repository's size. Backups and restores wait in the queue while it runs (a day's backup can be marked missed if it runs past the retry window).
3. It resumes by itself after a server restart. Restore points stay readable (also by `dr-restore`) at every step.

The repository's format is recorded in `repo/format` (`1` plain, `1to2` migrating, `2` keyed). **Repositories in format 2 cannot be read by versions before 0.6.0.**

<a name="database-consistency"></a>
<a name="point-in-time-recovery"></a>
<a name="agent-lifecycle"></a>
<a name="windows-macos-freebsd-and-kubernetes"></a>
<a name="health-checks"></a>
<a name="web-ui"></a>
<a name="copy-backups"></a>
<a name="disaster-recovery"></a>
<a name="adapting-to-your-environment"></a>

## Operations

Use the [operator guide](docs/operator-guide.md) for database consistency and PITR,
agent updates and supported host platforms, maintenance and verification, the web UI,
repository copies and disaster recovery. Before connecting real hosts, follow the
[deployment settings](docs/operator-guide.md#adapting-to-your-environment).

## Development

```sh
# unit tests + clippy (in Docker)
docker run --rm -v "$PWD:/src" -w /src rust:1.99.1-alpine sh -c 'apk add musl-dev && cargo clippy --all-targets -- -D warnings && cargo test'
# image + end-to-end test (server, agent, Postgres, MariaDB, SQLite, then the browser tests)
docker build -t rbackup:test . && sh scripts/test-integration.sh   # Git Bash on Windows: MSYS_NO_PATHCONV=1
```

The web UI is plain ES modules in `web/js/` (no build step), embedded into the binary and served at `/js/<name>`.
`web/js/util.js` holds the DOM-free helpers; `tests/ui/unit/` tests them with `node --test` and ESLint
(`eslint.config.mjs`) checks `web/js` (both in CI, job "web UI").
`tests/ui/` holds Playwright tests (grid, wizards, roles, console features); the integration script runs them in the
Playwright Docker image against its test environment.

CI runs on GitHub-hosted runners: fmt, clippy, tests, cargo-deny, image build, end-to-end test and Trivy. On `main` it also publishes `ghcr.io/arumes31/rbackup`.

## Not covered (by design, for now)

- Device nodes, sockets and FIFOs are not backed up. Extended attributes are not written by `dr-restore` and are not part of downloaded archives.
- Hard links are stored as separate files; content is deduplicated anyway.
- Transport is plain HTTP inside a private VPN (e.g. WireGuard), which is already encrypted and authenticated. Agents authenticate with per-host keys. Do not bind `RBACKUP_LISTEN` to a public address. `scripts/deploy-agent.sh` checks the downloaded agent against a SHA-256 read over SSH from the server; the UI's one-line enroll command does not (it trusts the network).
- An agent can only fetch chunks of its own running restore job, and ask which chunks exist only while it runs a job (deduplication works across hosts, so a compromised agent can still test for chunks it can compute).

## License

[MIT](LICENSE) © arumes31. The binary and image include third-party crates under their own licenses
(MIT, Apache-2.0, ISC, BSD, 0BSD, Zlib, Unicode-3.0, CDLA-Permissive-2.0); their notices are in
[THIRD_PARTY_LICENSES.html](THIRD_PARTY_LICENSES.html) (regenerate with `scripts/third-party-licenses.sh`).
