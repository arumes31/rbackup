# How rbackup works

[Back to the README](../README.md) · [Operator guide](operator-guide.md)

The parts, the data path and every per-job option. The short version is in the
[README](../README.md#how-it-works).

- **Server**: a Docker container that keeps its data (repository and SQLite) and the repository key in two host directories. The web UI and API listen on a private (VPN) address only.
- **Agent**: a static binary run by systemd or OpenRC on each host, for x86_64 and aarch64. It dials out to the server and long-polls for commands from a closed set: backup, restore, database load, point-in-time log upload and restore, detect, update, key rotation. Hosts need no open ports. It lowers its own CPU priority (nice 10) and uses the lowest best-effort I/O priority, on systemd and OpenRC hosts alike.
- **Data path**: the agent splits files into content-defined chunks (FastCDC, about 1 MiB), hashes them with BLAKE3 and uploads only chunks the server doesn't have yet, zstd-compressed. Existence checks, compression and uploads run in three worker threads; data that does not compress (media, archives) is stored with the fastest zstd level. Chunk IDs are keyed BLAKE3 hashes (the key is derived from the repository key and handed to the agents with each job), so the chunk file names do not reveal whether a known file is stored. The server re-checks each ID, encrypts the chunk with XChaCha20-Poly1305 and stores it under `repo/chunks/`; chunks smaller than 64 KiB (typically small files) are appended to pack files under `repo/packs/` to keep the file count down. Small chunk files of older repositories are moved into packs by the next maintenance run. **Repositories with packs cannot be read by versions before 0.5.0.** Snapshot manifests are stored encrypted under `repo/snapshots/<host>/`.
- **Backup types**:
  - Incremental (daily): files whose size, mtime, ctime and inode are unchanged reuse their previous chunk lists. The agent keeps the last committed manifest in `/var/lib/rbackup`, so the server sends it only when it is no longer the newest.
  - Full (weekly, Sunday by default): every file is read and hashed again.
  - Memory: the agent reads the parent manifest once (no second copy) and sizes its upload buffers and worker count from the free memory (one worker and small batches on hosts with little RAM), so small VPSes do not swap during backups. Progress is reported from a separate thread every 5 s, also while one huge file is read; Stop takes effect within seconds.
  - Interrupted runs resume: every 5 minutes the agent saves the entries it has uploaded; a retried backup does not read those files again (as long as the server still has their chunks).

  Every restore point can be restored on its own.
- **Captured per file**: content, owner, mode, times, symlink targets and extended attributes (POSIX ACLs, file capabilities, SELinux labels; also for unchanged files). Sparse files are restored with holes. On restore, ACLs a file would inherit from the target directory's default ACL are removed when the backup recorded none (backups made by 0.5.0+).
- **Restore targets**: a missing target folder is created for the agent only (mode 0700). On Windows it takes the permissions of the folder above it, so choose a folder that other users cannot read. A target that another user made in a folder everyone can write to, such as `/var/tmp`, is refused, and so is a path that leads through a link of another user. On Windows this holds for every link, junction and mounted volume on the path, also when you restore to the original location: restore to another folder and name its real path. A dry run reports the same refusals.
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
- **Schedule**: daily at 05:00 in the default time zone (Settings → General, UTC at first; a job can set its own), with a 0–15 minute random offset per host and at most 3 hosts at a time. If the agent is offline, the job is retried until 09:00 and then marked *missed*.

## Upgrading to 0.6.0: keyed chunk IDs

Repositories created by 0.6.0 use keyed chunk IDs from the start. Older repositories keep plain BLAKE3 IDs until you
press **Health → Migrate chunk IDs**:

1. Update the server, then every agent (agents before 0.6.0 cannot back up or restore from a keyed repository; the server refuses those jobs with a message to update).
2. Start the migration. It stores every chunk again under its keyed ID, rewrites every restore point and finally removes the old chunks, so it needs free space of about the repository's size. Backups and restores wait in the queue while it runs (a day's backup can be marked missed if it runs past the retry window).
3. It resumes by itself after a server restart. Restore points stay readable (also by `dr-restore`) at every step.

The repository's format is recorded in `repo/format` (`1` plain, `1to2` migrating, `2` keyed). **Repositories in format 2 cannot be read by versions before 0.6.0.**
