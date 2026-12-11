<p align="center">
  <img src="assets/readme/hero.svg" width="100%" alt="rbackup: deduplicating, encrypted backups for a fleet of Linux servers. Files are cut into content-defined chunks and only new chunks are uploaded, compressed and encrypted into the repository.">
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

![Backup jobs: one job per host with status, last result, next run and the selected host's session](assets/screenshots/home-backup-jobs.png)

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

## Database consistency

Before every backup the agent detects databases running natively or in Docker and captures them consistently:

| Engine | Method |
|---|---|
| PostgreSQL (incl. Immich) | `pg_dumpall --clean --if-exists`, streamed into the snapshot as `/_db/<container>/postgres.sql`; in addition each database as `/_db/<container>/postgres/<db>.dump` (`pg_dump -Fc -Z0`, per host option, on by default) so one database or one table can be restored |
| PostgreSQL under Patroni | same, connecting with `connect_address`, superuser and TLS settings from the Patroni config (read at dump time, never stored) |
| MySQL / MariaDB | `mariadb-dump`/`mysqldump --single-transaction` (`--lock-all-tables` for Aria images) |
| MongoDB | `mongodump --archive` |
| Redis / Valkey | `BGSAVE` (password from env or `--requirepass`), then the fresh RDB file is backed up |
| SQLite (any file with the SQLite header) | online backup API copy; incrementals reuse the copy while the database file and its `-wal` are unchanged (WAL writes change the `-wal`), otherwise it is copied again; old `-wal`/`-shm` files are left out |

`RBACKUP_CONTAINER_PREFIX` (agent environment) limits detection to containers whose name starts with it, for hosts where unrelated projects share one Docker daemon (the integration test uses it).

A container counts as a database only when a database **server process** runs in it; app or
backup containers that merely ship `pg_dumpall` are ignored.

- After a successful dump, the raw data directory of that database is excluded.
- A dump that fails or exits non-zero is *not* stored. Instead the raw files are kept, and the run ends with a warning and an e-mail alert.
- For anything without a consistent online method, list the container or systemd unit under **Stop during backup**. It is stopped for the file walk and always restarted afterwards.

### Point-in-time recovery

Optional, per database container (**Job settings → Application-aware processing**), for
PostgreSQL and MySQL/MariaDB in Docker:

- The agent starts a helper container `rbackup-pitr-<container>` from the database's own image, in the database container's network, that streams the transaction log into `/var/lib/rbackup/pitr/<container>` on the host: `pg_receivewal` (no replication slot, so a stopped agent never fills the database's disk; a gap shows up when a restore needs the missing log) or `mariadb-binlog`/`mysqlbinlog --raw --stop-never`. It restarts with Docker and survives agent restarts; switching the option off removes it at the next backup.
- Every *interval* minutes (default 15) a log upload sends the spool as a log manifest (repository `pitr/<host>/`, encrypted and deduplicated like everything else; copy backups include it) and deletes the complete files. Uploads older than the oldest restore point are pruned with it.
- Backups add a base: `pg_basebackup` as `/_db/<container>/pitr-base.tar` for PostgreSQL; MySQL/MariaDB dumps record their binlog position (`--master-data=2` / `--source-data=2`). MySQL/MariaDB need binary logging (`--log-bin`).
- **Databases & services → Restore to a point in time** picks the newest restore point before the chosen second plus the logs after it. PostgreSQL: a new data directory on the target host with `recovery.signal`, `restore_command` and `recovery_target_time` set; start PostgreSQL of the same major version on it and it opens at that time (the running database is not touched). MySQL/MariaDB: the dump is loaded into the target container and the binlogs are replayed until that time.
- When the agent itself runs in a container, mount `/var/lib/rbackup/pitr` at the same path inside it as on the Docker host (the helper bind-mounts the host path).

## Agent lifecycle

- **Health:** with every poll the agent reports load, memory, root disk, uptime, OS, kernel, architecture and its clock. The host page shows them; a clock more than 30 s off and agents whose version differs from the server are flagged in the job grid and the status bar.
- **Update agent:** the server signs the agent binaries it hands out (Ed25519, key in `<data>/keys/agent-sign.key`). Agents pin the public key at enrollment; agents enrolled before 0.5.0 pin it at their first update, so that one update is not verified. The signature protects the binary between server and agent; it does not protect against a compromised server. **Back up `agent-sign.key` together with the repository key**: a server rebuilt without it creates a new key, and agents then refuse updates until their `sign_key` in `/etc/rbackup/agent.json` is removed.
- Before the new binary replaces the running agent it must run `version` and `rbackup check` (reads the config and authenticates one poll). The old binary is kept as `rbackup.old` until the new one has polled; if the new binary fails to start three times in a quick restart loop before that, the old one is put back (starts far apart, such as reboots while the server is unreachable, do not count). Self-update never installs an older version than the running one (a replayed old signed binary); downgrade with `scripts/deploy-agent.sh`, which also clears an update in progress.
- Agents older than 0.5.0 ignore the per-host bandwidth, one-filesystem, snapshot and per-database options; the session log says so until the agent is updated.
- **Rotate key:** the new agent key travels with the command and is stored only as a hash. The old key keeps working until the agent uses the new one.
- A restarted agent's running jobs are marked failed at once instead of after 30 minutes without progress.
- Jobs an old agent would misread (unknown commands, options it would ignore) are refused with a message to update the agent first.
- **Uninstall:** `scripts/uninstall-agent.sh <ssh-alias>` removes the service, binary, config and state. The host's restore points stay on the server.

### Windows, macOS, FreeBSD and Kubernetes

The agent also runs on Windows, macOS and FreeBSD (CI builds and tests the macOS and FreeBSD
agents and uploads them as artifacts; the image carries the Windows build). Install by hand:

- **Windows** (elevated PowerShell): `deploy\install-agent.ps1 -Exe .\rbackup.exe -Server http://<server>:8470 -Token <token>`
  copies the binary to `Program Files\rbackup`, enrolls (config in `C:\ProgramData\rbackup`) and
  registers the scheduled task `rbackup-agent` (SYSTEM, at boot, started again when it exits).
  Includes name a drive: `C:\Users` is stored as `/C:/Users`, the form restore points use; an
  include without a drive is skipped with a warning. With filesystem snapshots on, each drive
  is read from a Volume Shadow Copy. Restored into a directory, `/C:/Users/x` becomes
  `<dir>/C/Users/x`, so Windows restore points also restore on Linux and the other way round.
- **macOS:** copy the binary to `/usr/local/bin/rbackup`, `sudo rbackup enroll ...`, then load
  `deploy/rbackup-agent.plist` as a launch daemon (steps in the file). Snapshots are APFS local
  snapshots (`tmutil`) of the data volume, which shows at `/` through firmlinks; files of the
  sealed system volume are not in them.
- **FreeBSD:** binary to `/usr/local/bin/rbackup`, enroll, and `deploy/rbackup_agent.rc` as
  `/usr/local/etc/rc.d/rbackup_agent`. ZFS datasets are snapshotted as on Linux.
- **Kubernetes:** `deploy/kubernetes/rbackup-agent.yaml` runs the agent on every node (one host
  per node, enrolled from a Secret of per-node tokens) and backs up volumes where the kubelet
  mounts them; setup steps are in the file.

Not on these systems: extended attributes and ACLs, I/O priority (Linux only); owners and Unix
modes on Windows (only the read-only flag); point-in-time recovery and Docker database dumps
(Linux hosts). **Update agent** needs the matching build on the server: the image carries
Windows x86_64; add others as `/usr/local/share/rbackup/rbackup-<macos|freebsd>-<arch>`.

## Health checks

1. **Each run:** every chunk referenced by the new snapshot must exist on the server before the snapshot is committed. Dump exit codes are checked, and stopped services must restart.
2. **Daily maintenance** (after the backups):
   - retention;
   - GC;
   - decrypting and re-hashing a random 5% of all chunks (100% on the 1st of the month);
   - SQLite upkeep: WAL checkpoint and `ANALYZE` daily, `VACUUM` with the monthly full verification.
3. **Weekly test restore (Sunday):** for each host, 25 random files plus every DB dump are restored and hash-verified, and each dump's header is checked.
4. **Self-healing:** a chunk that fails verification (or the check after an unclean shutdown) is removed and recorded. Until it is back, the server leaves the files that used it out of the parent it sends, so the next backup reads them again and uploads the chunk anew; that also repairs older restore points that share it.
5. **Continuous:** agent online status, no successful backup for more than 26 h, and free space on the backup disk. Uploads are refused below `min_free_gb` so other services on the disk are not starved.

Failures show up on the dashboard and are mailed via SMTP (Settings → E-mail alerts).

## Web UI

The UI is laid out like a backup console. Views update live: the server pushes a change event (server-sent events, `/api/events`) whenever a session changes, so progress and results appear without waiting for a refresh. Across the top is a ribbon of actions that apply to the selected item. On the left is a navigation tree with four workspaces (Home, History, Health, Settings). Most views split into a grid on top and a details pane below for the selected session, with a status bar at the bottom.

- **Home → Backup jobs:** one backup job per host, showing status, last result, next run, restore points and sizes. The ribbon has Start, Full backup, Stop, Retry, Edit, Disable/Enable, Delete, Update agent, Detect DBs, Enroll token and Add host. The details pane shows the selected host's last or current session: a progress bar, summary, data and status, and the action log.
- **Home → Restore points:** restore points per host. **Last 24 hours:** running, successful, warning and failed sessions.
- **History:** all sessions, filterable by type (backup, restore, maintenance, other) and by text. **Calendar:** each day's backups coloured by the worst result, planned runs for the days ahead; a day opens its sessions.
- **Console:** breadcrumbs, back/forward buttons, a compact (icons-only) ribbon, light/dark/automatic theme, sortable grid columns and a resizable split between grid and details (all remembered in the browser). Tick several hosts on the job grid for bulk Start, Update agent, Disable or Enable. The navigation tree works with the arrow keys.
- **Banners:** disk full within 30 days, repository key never exported, agents older than the server, a newer server version (reload), live updates disconnected.
- **Session details:** log filter (warnings, errors) and search, a "Follow log" switch, live read/upload sparklines while a session runs, warning paths that open the folder in the restore point, and maintenance runs shown as phases (retention, GC, packing, verification, test restores).
- **Charts:** per host (restore point size and new data, duration, files) and for the repository (growth, free disk and the trend until the disk is full), plus deduplication and compression ratios on Health.
- **Alerts:** acknowledge with a note, a detail page per alert with links to its session or host.
- **Restore wizards:** file restore goes through restore point → target → options → summary. Database restore goes through dump → target → typed confirmation → summary.
- **Enroll command:** uses `RBACKUP_AGENT_URL`, or `http://$RBACKUP_LISTEN` when that is not a wildcard address. Agents can then enroll even when the UI is opened through a reverse proxy with SSO in front.
- **Host pages:**
  - restore points on a timeline (full backups filled, increments as rings, protected ones outlined; each dot opens its restore point) and in a grid with protect, compare (diff) and delete;
  - jobs;
  - configuration: schedule, time zone, retention, full-backup day, includes/excludes, stop-during-backup, pause;
  - detected databases.
- **Restore point browser:**
  - folders, search and per-entry metadata;
  - download a file, or a folder as `.tar.zst` or `.zip`;
  - preview text files and images (PDF in a new tab; HTML and SVG are shown as text, never rendered), and every version of a file across the restore points with download or restore of any version;
  - pick items in several folders (the selection is kept while browsing, with its size) and restore them together; restore history per host on its Restores tab;
  - restore selected paths to the original location or an alternate directory, on the same host or another one, with an overwrite policy; optionally without owner/permissions/extended attributes, or as a dry run that only lists what would happen. Progress shows bytes, percentage and time left;
  - load a DB dump into a container or native service, after a typed confirmation; a per-database dump restores one database (which must exist) or a single table of it. The agent first checks that the server has every chunk of the dump, so a damaged dump is refused before anything is dropped or loaded.
  - single files download with HTTP range support, so interrupted downloads resume (`curl -C -`); folder archives are generated on the fly and are not resumable.
  - **Export to copy target** writes the folder, or the whole restore point, as `.tar.zst` or `.zip` to a copy target (directory or S3, multipart for large archives) as a server job: `exports/<host>-<restore point>-<folder>.<format>`. Exports are not encrypted; copy backups leave the `exports/` folder alone.
- **Sessions:** live log and progress, stop. A file restore interrupted by an agent restart continues on its own (up to three times); a failed or stopped one has **Resume**. Both skip files the interrupted run restored completely (same size and modification time; files get those only after their last byte). Database loads show the bytes sent, the percentage and the time left. Backups show bytes read and uploaded with their rates, and how many files were unchanged, resumed, new, changed or deleted.
- **Health:** maintenance runs, test restores, alerts, "verify now" (refused while a maintenance run is active), a forecast of when the backup disk is full (from the daily free-space samples of the last 30 days; also in the status bar below 60 days), packed chunks and damaged chunks waiting to be re-uploaded.
- **Settings:** defaults, SMTP with a test mail, users (admin / viewer), repository key export (re-asks for the password), audit log.

Viewers can browse everything but cannot download, preview, restore or change anything; they do not see the
SMTP account or S3 access keys. Sessions are stored (hashed) in SQLite and survive server restarts;
a login lasts 12 hours (the browser cookie's lifetime); on the server a session also ends after 12
hours without requests. Password checks for one user name run one at a time
with a delay after each failure (about one guess per second per name, also for the key export), and a
password change ends the user's other sessions. Every response carries a restrictive
Content-Security-Policy, `X-Frame-Options: DENY`, `nosniff` and `Referrer-Policy: no-referrer`; behind
a TLS reverse proxy that sends `X-Forwarded-Proto: https` the session cookie is marked `Secure` (set
HSTS at the proxy).

Agents run on systemd and OpenRC (e.g. Alpine) hosts, x86_64 and aarch64.

## Copy backups

**Settings → Copy backups** mirrors the encrypted repository to a second place after each daily maintenance run (and on
**Run now**): a directory (USB disk, NFS mount, ...) or an S3 bucket (AWS, MinIO, Backblaze B2, Wasabi; signature V4,
path-style for self-hosted stores). Each copy is named and can be disabled. **Test** writes, reads back and removes a
small file with the settings in the dialog.

- Only changed files are sent (by size and modification time); files gone from the repository (pruned restore points, rewritten packs) are removed from the copy afterwards. Snapshots are copied after the data they reference, so a copy interrupted half-way is still consistent.
- The copy holds only encrypted data. With the repository key it is a complete repository: a directory copy opens directly with `rbackup dr-list <copy> <keyfile>`; an S3 copy after downloading it (e.g. `aws s3 sync` or `mc mirror`).
- GC is skipped for the day while a copy runs; a failed copy raises an alert. The S3 secret key is stored in the server's database and never sent back to the browser.

## Disaster recovery

Export the repository key (Settings → Repository key) and keep it offline. **Without the key the backups cannot be read.** With a copy of the `repo` folder in the data directory and the key, no server or database is needed:

```sh
rbackup dr-list    <repo> <keyfile> [host]
rbackup dr-restore <repo> <keyfile> <host> <snapshot> <path> <target-dir>
```

If only the SQLite database is lost, the server rebuilds the restore-point list from the repository at startup.

## Adapting to your environment

These values are tied to the original setup; change them when you run your own copy:

| Where | What | Change to |
|---|---|---|
| `compose.yaml`, `.github/workflows/ci.yml` | image `ghcr.io/arumes31/rbackup` (private registry) | your registry, or build locally with `RBACKUP_IMAGE=rbackup:local` |
| `Dockerfile` | `org.opencontainers.image.source` label | your repository URL |
| `deploy/rbackup-agent.service`, `deploy/rbackup-agent.openrc` | start after `tailscaled` / `tailscale` | the service of your VPN (WireGuard, …), or remove it |
| `.env` (server) | `RBACKUP_LISTEN`, `RBACKUP_DATA_DIR`, `RBACKUP_KEYS_DIR`, `TZ` | your private address, directories and time zone |
| `deploy-agent.sh` environment | `SERVER_SSH`, `SERVER_URL` | your server's ssh alias and URL |
| Settings → E-mail alerts | SMTP host, sender, recipients | your mail server |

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
