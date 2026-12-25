# Changelog

This file lists the changes that users notice. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

No release has been tagged yet: every commit on `main` that passes CI is published as `ghcr.io/arumes31/rbackup:latest`.
The numbers below are the versions that `Cargo.toml` and `rbackup version` had, with the day on which each was set.

## [Unreleased]

`rbackup version` has said 0.6.0 since 2026-12-05.

### Added

- Keyed chunk IDs (repository format 2), so chunk file names do not reveal whether a known file is stored. **Health → Migrate chunk IDs** converts older repositories in place.
- Retention lock: restore points younger than `RBACKUP_RETENTION_LOCK_DAYS` (7 by default) cannot be deleted.
- Job options: GFS retention, bandwidth windows, ignored files and Docker volumes by name.
- Copy backups to a directory or an S3 bucket, and export of a folder or restore point to a copy target.
- Point-in-time recovery for PostgreSQL and MySQL/MariaDB in Docker.
- Interrupted file restores resume, database loads show their progress, and a timeline shows a host's restore points.
- Agents for Windows (VSS), macOS (APFS) and FreeBSD (ZFS), and a Kubernetes DaemonSet.
- `.deb`, `.rpm` and `.apk` packages, and a server image for amd64 and arm64.
- `rbackup dr-check-dumps` checks that a restore point holds the expected database dumps, without a server or database.
- MIT license and third-party notices.
- `.env.example`, the image tag `edge`, build provenance attestations and a workflow for release tags.
- Contribution guide, code of conduct, security policy, changelog and issue forms.

### Changed

- The web UI is minified in the image and sent compressed.
- Daily maintenance also takes care of the SQLite database.
- Backups and restores wait while the repository is cleaned up or migrated.
- File names that are not valid UTF-8 are reported and skipped. A missing include folder is a warning.
- The README is shorter; the details moved to `docs/`.

### Fixed

- Restore points show the final amount of new data instead of an earlier count.
- Schedules close to midnight start on the right day.
- Several races between cleanup, uploads and running restores could lose chunks.
- A folder of the repository that cannot be read is an error and no longer counts as empty.
- An unchanged SQLite database was recorded with the size of the live file instead of its copy, so a `.tar.zst` download of its folder could contain a broken database and miss the files after it, without an error. Restores were not affected. Downloads from older restore points are complete now, too.
- A download that fails half-way is reported as failed. Until now an incomplete archive could look complete.
- `dr-restore` replaces each file in one step, so an interrupted restore keeps the previous file.

### Security

- Restores to the original location refuse symlinks that do not belong to root, and `dr-restore` refuses symlinks below its target.
- Backups read each file through one open handle and never follow a link that replaced it.
- Restores hold the checked folder open and set owner, mode and attributes on the open file. A new target folder is readable by the agent only, and a target that another user prepared in a shared folder such as `/var/tmp`, or that leads through another user's link, is refused.
- Windows: restores refuse links, junctions and mounted volumes on the way, database copies are staged in the protected folder, and the installer takes over an existing data folder. The first installer left that folder readable for every local user, and updating the agent does not close it: run the current `install-agent.ps1` once more with `-Exe` only, then rotate the host's agent key.
- Point-in-time recovery no longer trusts links in the log spool or in a base backup.
- MySQL and MariaDB dumps are loaded with client commands turned off (`--binary-mode`), which needs a client of MySQL 5.6 or MariaDB 5.5 at least.
- The server closes its database folder to other local users at every start.
- Agents can fetch only the chunks of their own running restore job, and look up chunks only during a job.
- Limits for request bodies, uploads and decompression; login delay per user name.
- Adding and deleting users and changing a password ask for your own password again. Scripts that call `/api/users` have to send it as `current_password`.
- Security headers on every response, and `Secure` cookies behind an HTTPS proxy.
- Database passwords no longer appear in process arguments or error messages.
- Updated dependencies with known vulnerabilities (among them `lettre` and `serde_json`) and the BusyBox packages of the image.

## 0.5.2 - 2026-12-01

### Security

- Agents can commit only the restore point of the backup job they were given.
- Restores into a directory refuse paths that go through a symlink below it.
- Smaller body limits before authentication, and the same login time for unknown user names.
- `initial-admin-password` is readable only by its owner.

## 0.5.1 - 2026-11-29

### Changed

- The default time zone is UTC.
- Compose requires the data and key directories, and values of the original setup left the repository.

### Fixed

- A failed write to a pack file no longer misplaces later data.
- Maintenance runs one at a time. Retention always keeps the newest unprotected restore point.
- Database restores check that every chunk exists before they load anything.

### Security

- A password change ends the other sessions of the user. Key files are readable only by their owner.
- `ed25519-dalek` 3 (RUSTSEC-2026-0620).

## 0.5.0 - 2026-11-27

### Added

- Agent updates signed by the server, with a start check and an automatic rollback; key rotation; host health.
- Parallel uploads, resumed backups, extended attributes, sparse files, and btrfs, ZFS and LVM snapshots.
- Pack files for small chunks. **Versions before 0.5.0 cannot read repositories with packs.**
- Damaged chunks heal with the next backup, and a forecast shows when the backup disk is full.
- A dump per PostgreSQL database, to restore one database or table, and downloads that resume.
- Web UI: calendar, charts, file versions, preview, alerts with notes, themes and bulk actions.

### Changed

- Backups need less memory on small hosts.

## 0.4.0 - 2026-11-27

### Added

- Console-style web UI with a ribbon, a navigation tree, session details and restore wizards.

## 0.3.1 - 2026-11-26

### Changed

- The dashboard shows only recent problems that are not solved.

## 0.3.0 - 2026-11-26

### Added

- First version in this repository: server, agent and web UI with deduplicated, encrypted backups, consistent database dumps, daily schedule, retention, verification, test restores, e-mail alerts and disaster recovery commands.

[Unreleased]: https://github.com/arumes31/rbackup/commits/main
