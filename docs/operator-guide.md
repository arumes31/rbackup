# rbackup operator guide

[Back to the README](../README.md) · [How rbackup works](how-it-works.md) · [Verify the first database backup](first-database-restore.md)

## Database consistency

Before every backup the agent detects databases running natively or in Docker and captures them consistently:

| Engine | Method |
|---|---|
| PostgreSQL (incl. Immich) | `pg_dumpall --clean --if-exists`, streamed into the snapshot as `/_db/<container>/postgres.sql`; in addition each database as `/_db/<container>/postgres/<db>.dump` (`pg_dump -Fc -Z0`, per host option, on by default) so one database or one table can be restored |
| PostgreSQL under Patroni | same, connecting with `connect_address`, superuser and TLS settings from the Patroni config (read at dump time, never stored) |
| MySQL / MariaDB | `mariadb-dump`/`mysqldump --single-transaction` (`--lock-all-tables` for Aria images); a restore needs a client of MySQL 5.6 or MariaDB 5.5 at least |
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
- **Health:** maintenance runs, test restores, alerts, "verify now" (refused while a maintenance run is active), a forecast of when the backup disk is full (from the daily free-space samples of the last 30 days; also in the status bar below 60 days), packed chunks and damaged chunks waiting to be re-uploaded. **Verify now** and **Full verify** both apply configured retention and attempt repository cleanup before checking chunks; eligible restore points can be removed. **Full verify** checks all chunks rather than a sample. Neither action is a read-only inspection.
- **Settings:** defaults, SMTP with a test mail, users (admin / viewer) and repository key export (both ask for your password again), audit log.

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
| `compose.yaml`, `.github/workflows/ci.yml` | public GHCR image `ghcr.io/arumes31/rbackup:latest` | your registry, or build locally with `RBACKUP_IMAGE=rbackup:local` |
| `Dockerfile` | `org.opencontainers.image.source` label | your repository URL |
| `deploy/rbackup-agent.service`, `deploy/rbackup-agent.openrc` | start after `tailscaled` / `tailscale` | the service of your VPN (WireGuard, …), or remove it |
| `.env` (server, from `.env.example`) | `RBACKUP_LISTEN`, `RBACKUP_DATA_DIR`, `RBACKUP_KEYS_DIR` | your private address and directories |
| Settings → General | default time zone of the schedules (UTC at first; `TZ` does not change it) | your time zone |
| `deploy-agent.sh` environment | `SERVER_SSH`, `SERVER_URL` | your server's ssh alias and URL |
| Settings → E-mail alerts | SMTP host, sender, recipients | your mail server |
