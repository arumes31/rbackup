<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/banner-dark.svg">
  <img src=".github/assets/banner-light.svg" alt="rbackup: encrypted backups you can restore" width="100%">
</picture>

# rbackup

**Deduplicated, encrypted backups for your servers and databases, with weekly test restores.**

[Quick start](#quick-start) · [Operator guide](docs/operator-guide.md) · [Changelog](CHANGELOG.md) · [Issues](https://github.com/arumes31/rbackup/issues)

[![Rust version][badge-rust]](rust-toolchain.toml) [![CI status][badge-ci]][ci] [![License: MIT][badge-license]](LICENSE) [![Container image on GHCR][badge-ghcr]][ghcr] [![GitHub stars][badge-stars]](https://github.com/arumes31/rbackup)

</div>

<picture>
  <source media="(prefers-reduced-motion: reduce)" srcset=".github/assets/demo-tour-still.webp">
  <img src=".github/assets/demo-tour.webp" width="100%" alt="Four demo screenshots: backup jobs, restore points, file restore and the health view">
</picture>

<details>
<summary><b>Table of contents</b></summary>

- [Features](#features) and [how it works](#how-it-works)
- [Quick start](#quick-start) and [verifying the first backup](#verify-the-first-backup)
- [Installation](#installation): server image, Linux, Windows, macOS, FreeBSD and Kubernetes agents, and [what is not covered](#not-covered-by-design-for-now)
- [Configuration](#configuration) and [documentation](#documentation)
- [Contributing](#contributing), [community and support](#community-and-support), [star history](#star-history), [license](#license)

</details>

## Features

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/features-dark.svg">
  <img src=".github/assets/features-light.svg" width="100%" alt="Deduplicated: only new chunks leave the host. Encrypted: XChaCha20-Poly1305 for all stored data. Database-aware: PostgreSQL, MySQL, MongoDB, Redis and SQLite. Self-checking: daily chunk checks and weekly test restores. Point in time: log replay for PostgreSQL and MySQL. Server optional: the repository and its key restore files.">
</picture>

<table>
<tr><td width="50%" valign="top"><img src="assets/screenshots/home-backup-jobs.png" alt="Backup jobs of three demo hosts"><br><b>Backup jobs</b><br>One job per host with schedule, live progress and next run.</td><td width="50%" valign="top"><img src="assets/screenshots/host-databases.png" alt="Databases detected on a demo host"><br><b>Databases</b><br>Found natively or in Docker and dumped while they run.</td></tr>
<tr><td valign="top"><img src="assets/screenshots/restore-wizard.png" alt="File restore wizard"><br><b>File restore</b><br>To the original path, another directory or another host.</td><td valign="top"><img src="assets/screenshots/compare.png" alt="Comparison of two restore points"><br><b>Compare</b><br>See what changed between two restore points.</td></tr>
<tr><td valign="top"><img src="assets/screenshots/health.png" alt="Health view with maintenance runs"><br><b>Health</b><br>Damaged chunks are found on a schedule and healed by the next backup.</td><td valign="top"><img src="assets/screenshots/home-dark.png" alt="Web console in the dark theme"><br><b>Web console</b><br>Light and dark theme, admin and viewer accounts, audit log.</td></tr>
</table>

[See every view](docs/screenshots.md). All screenshots show made-up hosts and data.

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/how-it-works-dark.svg">
  <img src=".github/assets/how-it-works-light.svg" width="100%" alt="1. The agent on every host dials out to the server, cuts files into chunks and sends only the new ones. 2. The server, one Docker container, encrypts the chunks and runs the schedule, the web console, checks and test restores. 3. The repository is encrypted at rest and readable with only its key.">
</picture>

One Rust binary is both the server (scheduler, repository, web UI) and the agent on each host. Agents dial out, so hosts need no open ports. They ask which chunks of a file or database dump the server lacks, and send only those. The server encrypts every chunk into a repository that you can read with nothing but its key. [How rbackup works](docs/how-it-works.md) has the details: data path, backup types, retention and every job option.

## Quick start

1. You need a Linux server with Docker Compose and a private network, such as a VPN, to your hosts. Get the files and create the two directories. In `.env`, set `RBACKUP_LISTEN` to a **private** address of this server:
   ```sh
   git clone https://github.com/arumes31/rbackup.git && cd rbackup
   cp .env.example .env && ${EDITOR:-vi} .env
   sudo install -d -m 700 -o 10001 /srv/rbackup/data /srv/rbackup/keys
   ```
2. Start the server and read the password of the user `admin`:
   ```sh
   docker compose pull && docker compose up -d
   sudo cat /srv/rbackup/data/initial-admin-password
   ```
3. Open `http://<private address>:8470`, sign in, and add the first host. The script creates it under its ssh alias (or a second argument), so do not create it in the web UI. Run it in a clone of the repository, on a machine that reaches the server and the host over ssh:
   ```sh
   SERVER_SSH="<server ssh alias>" SERVER_URL="http://<private address>:8470" \
     scripts/deploy-agent.sh "<host ssh alias>"
   ```

> [!IMPORTANT]
> Export the repository key (**Settings → Repository key**) and store it offline. Without the key, nobody can read the backups.

### Verify the first backup

1. On a disposable host, choose a small test folder in **Home → Backup jobs → Edit**.
2. Select the job and choose **Start**. Check the completed session and open its new restore point.
3. Restore a test file to a separate directory and compare it with the original. For databases, follow [Verify the first database backup](docs/first-database-restore.md).

## Installation

Before you connect real hosts, read [Adapting to your environment](docs/operator-guide.md#adapting-to-your-environment). What each agent platform supports is in the [operator guide](docs/operator-guide.md#windows-macos-freebsd-and-kubernetes).

<details open>
<summary><b>Server: Docker image from GHCR</b></summary>

The image runs on `linux/amd64` and `linux/arm64` (e.g. a Raspberry Pi 4/5) and carries the Linux agents for both and the Windows agent. The [quick start](#quick-start) uses [`compose.yaml`](compose.yaml). The same server without Compose:

```sh
docker run -d --name rbackup --restart unless-stopped --network host \
  --cap-drop ALL --security-opt no-new-privileges:true \
  -e RBACKUP_LISTEN="<private address>:8470" -e RBACKUP_KEY=/keys/repo.key \
  -v /srv/rbackup/data:/data -v /srv/rbackup/keys:/keys \
  ghcr.io/arumes31/rbackup:latest
```

| Tag | Points to |
|---|---|
| `sha-<short>` | the build of one commit; pin this or a digest in production |
| `latest`, `edge` | the newest `main` commit that passed every CI job |
| `X.Y.Z`, `X.Y` | a release tag `vX.Y.Z` (none yet) |

**Update** after you saved the database and the keys. The archive holds the repository key, so protect it like the key:

```sh
docker compose stop
sudo sh -euc '. ./.env; umask 077; tar -czf /root/rbackup-state.tar.gz --exclude="$RBACKUP_DATA_DIR/repo" "$RBACKUP_DATA_DIR" "$RBACKUP_KEYS_DIR"'
docker compose pull && docker compose up -d
```

Without Compose, put your two folders into the `tar` command, pull the image, run `docker rm -f rbackup` and repeat the `docker run` command. The repository itself is too large for this archive; [copy backups](docs/operator-guide.md#copy-backups) mirror it. Older versions cannot read repositories of newer formats: see [Upgrading to 0.6.0](docs/how-it-works.md#upgrading-to-060-keyed-chunk-ids).
- **Check the origin** of images published since December 2026: `gh attestation verify oci://ghcr.io/arumes31/rbackup:<tag> --owner arumes31`
- **Build the image yourself:** set `RBACKUP_IMAGE=rbackup:local` in `.env`, then run `docker compose build && docker compose up -d`.

<details>
<summary><b>Troubleshooting</b></summary>

- **The container restarts again and again:** run `docker logs rbackup`. A bind error means that the address in `RBACKUP_LISTEN` is not up on this server (yet).
- **"Permission denied" for `/data` or `/keys`:** the container runs as uid 10001. Run `sudo chown -R 10001 /srv/rbackup/data /srv/rbackup/keys`.
- **`initial-admin-password` is missing:** the server writes it at the first start and removes it when you change the password.
- **Uploads are refused:** less than 5 GB is free. Change the limit in **Settings → General**.
- **Agents get the wrong server address:** set `RBACKUP_AGENT_URL` (see [Configuration](#configuration)).

</details>
</details>
<details>
<summary><b>Linux agent: .deb, .rpm and .apk packages</b></summary>

Download the `packages` artifact of a [CI run on main][ci-main] (needs a GitHub login) or build it with `scripts/packages.sh`. The packages (amd64 and arm64) install `/usr/bin/rbackup` and the agent service, not yet enabled. They are **not signed**, hence `--nosignature` and `--allow-untrusted`; check them against the CI artifact.

```sh
sudo dpkg -i rbackup_*_amd64.deb   # or: rpm -i --nosignature rbackup-*.x86_64.rpm / apk add --allow-untrusted rbackup_*_x86_64.apk
sudo rbackup enroll "http://<private address>:8470" "<token>"   # token: Add host in the UI, or: docker exec rbackup rbackup host-add <name>
sudo systemctl enable --now rbackup-agent   # Alpine: rc-update add rbackup-agent && rc-service rbackup-agent start
```

</details>
<details>
<summary><b>Linux agent: over ssh</b></summary>

`scripts/deploy-agent.sh <ssh alias> [host name]` installs the binary and the systemd or OpenRC service, and enrolls the host. It needs passwordless `sudo` on the host and `SERVER_SSH` and `SERVER_URL` from the [quick start](#quick-start). Run it again to update the agent, or use **Update agent** in the UI. `scripts/uninstall-agent.sh <ssh alias>` removes it.

</details>
<details>
<summary><b>Windows agent</b></summary>

Copy `rbackup.exe` from the server (`docker cp rbackup:/usr/local/share/rbackup/rbackup-windows-x86_64.exe rbackup.exe`) to the host, then run this in an elevated PowerShell:

```powershell
deploy\install-agent.ps1 -Exe .\rbackup.exe -Server "http://<private address>:8470" -Token "<token>"
```

</details>
<details>
<summary><b>macOS and FreeBSD agents</b></summary>

CI builds both as artifacts of a [run on main][ci-main]: `agent-macos` (aarch64) and `agent-freebsd` (x86_64). Copy the binary to `/usr/local/bin/rbackup`, run `sudo rbackup enroll "http://<private address>:8470" "<token>"`, and install the service: [`deploy/rbackup-agent.plist`](deploy/rbackup-agent.plist) on macOS, [`deploy/rbackup_agent.rc`](deploy/rbackup_agent.rc) on FreeBSD. The steps are in each file.

</details>
<details>
<summary><b>Kubernetes nodes</b></summary>

[`deploy/kubernetes/rbackup-agent.yaml`](deploy/kubernetes/rbackup-agent.yaml) runs one agent per node and backs up the volumes that the kubelet mounts there. Create the token Secret and set `RBACKUP_SERVER` as the file describes, then run `kubectl apply -f deploy/kubernetes/rbackup-agent.yaml`.

</details>

### Not covered (by design, for now)

- Device nodes, sockets and FIFOs are not backed up. Extended attributes are not written by `dr-restore` and are not part of downloaded archives. Hard links are stored as separate files; content is deduplicated anyway.
- Transport is plain HTTP inside a private VPN (e.g. WireGuard), which is already encrypted and authenticated. Agents authenticate with per-host keys. **Do not bind `RBACKUP_LISTEN` to a public address.** `scripts/deploy-agent.sh` checks the downloaded agent against a SHA-256 read over SSH from the server; the UI's one-line enroll command does not (it trusts the network).
- An agent can only fetch chunks of its own running restore job, and ask which chunks exist only while it runs a job (deduplication works across hosts, so a compromised agent can still test for chunks it can compute).

## Configuration

Compose reads these from `.env`. Schedules, retention, mail and users are set in the web UI.

| Variable | Default | Required | Description |
|---|---|---|---|
| `RBACKUP_LISTEN` | none | yes | Private address and port of the UI and API |
| `RBACKUP_DATA_DIR` | none | yes | Host directory for the repository and SQLite |
| `RBACKUP_KEYS_DIR` | none | yes | Host directory for the repository key |
| `RBACKUP_IMAGE` | `latest` on GHCR | no | Image to run; pin it in production |
| `RBACKUP_RETENTION_LOCK_DAYS` | `7` | no | Nobody can delete restore points younger than this; `0` = off |
| `TZ` | `UTC` | no | Container time zone. Schedules use **Settings → General** instead |

<details>
<summary><b>Variables of the binary and the scripts</b></summary>

Compose does not pass these on: add them to `environment:` in `compose.yaml` or to the agent's service.

| Variable | Default | Required | Description |
|---|---|---|---|
| `RBACKUP_LISTEN` | `0.0.0.0:8470` | no | Server: listen address; Compose sets it from `.env` |
| `RBACKUP_ADMIN_PASSWORD` | random | no | Server: password of `admin`, used only while no user exists |
| `RBACKUP_AGENT_URL` | `http://$RBACKUP_LISTEN` | no | Server: URL in the enroll command; set it for a wildcard listen address |
| `RBACKUP_DATA` | `/data` | no | Server: data directory inside the container |
| `RBACKUP_KEY` | `<data>/keys/repo.key` | no | Server: key file, created at the first start; Compose sets `/keys/repo.key` |
| `RBACKUP_CONTAINER_PREFIX` | empty | no | Agent: look for databases only in containers whose name starts with this |
| `RBACKUP_CHECKPOINT_SECS` | `300` | no | Agent: seconds between the resume points of a backup |
| `SERVER_SSH`, `SERVER_URL` | none | yes | `scripts/deploy-agent.sh`: ssh alias of the server, and its URL for agents |

</details>

<a name="operations"></a><a name="database-consistency"></a><a name="point-in-time-recovery"></a><a name="agent-lifecycle"></a><a name="windows-macos-freebsd-and-kubernetes"></a><a name="health-checks"></a><a name="web-ui"></a><a name="copy-backups"></a><a name="disaster-recovery"></a><a name="adapting-to-your-environment"></a><a name="screenshots"></a><a name="upgrading-to-060-keyed-chunk-ids"></a><a name="development"></a>

## Documentation

- [Operator guide](docs/operator-guide.md): databases, point-in-time recovery, agents, health checks, web UI, copies, [disaster recovery](docs/operator-guide.md#disaster-recovery)
- [How rbackup works](docs/how-it-works.md): data path, backup types, job options, retention, format upgrades
- [Verify the first database backup](docs/first-database-restore.md): capture, integrity and restore checks

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) explains how to build and test. New here? Look at the [good first issues](https://github.com/arumes31/rbackup/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22). Everyone follows the [Code of Conduct](CODE_OF_CONDUCT.md).

[![Contributors to rbackup](https://contrib.rocks/image?repo=arumes31/rbackup)](https://github.com/arumes31/rbackup/graphs/contributors)

## Community and support

- Questions, bugs and ideas: [open an issue](https://github.com/arumes31/rbackup/issues/new/choose).
- Security problems: report them privately, as [SECURITY.md](SECURITY.md) describes.

## Star history

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=arumes31/rbackup&type=Date&theme=dark">
  <img src="https://api.star-history.com/svg?repos=arumes31/rbackup&type=Date" width="600" alt="Star history of arumes31/rbackup">
</picture>

## License

[MIT](LICENSE) © arumes31. The binary and image include third-party crates under their own licenses (MIT, Apache-2.0, ISC, BSD, 0BSD, Zlib, Unicode-3.0, CDLA-Permissive-2.0); their notices are in [THIRD_PARTY_LICENSES.html](THIRD_PARTY_LICENSES.html) (regenerate with `scripts/third-party-licenses.sh`).

[ci]: https://github.com/arumes31/rbackup/actions/workflows/ci.yml
[ci-main]: https://github.com/arumes31/rbackup/actions/workflows/ci.yml?query=branch%3Amain
[ghcr]: https://github.com/arumes31/rbackup/pkgs/container/rbackup
[badge-rust]: https://img.shields.io/badge/dynamic/toml?url=https%3A%2F%2Fraw.githubusercontent.com%2Farumes31%2Frbackup%2Fmain%2Frust-toolchain.toml&query=%24.toolchain.channel&label=Rust&color=b7410e&style=flat-square&labelColor=black&logo=rust&logoColor=white
[badge-ci]: https://img.shields.io/github/actions/workflow/status/arumes31/rbackup/ci.yml?branch=main&style=flat-square&labelColor=black&logo=githubactions&logoColor=white&label=CI
[badge-license]: https://img.shields.io/github/license/arumes31/rbackup?style=flat-square&labelColor=black&color=2f7ed8&logo=opensourceinitiative&logoColor=white
[badge-ghcr]: https://img.shields.io/badge/GHCR-amd64%20%7C%20arm64-2496ed?style=flat-square&labelColor=black&logo=docker&logoColor=white
[badge-stars]: https://img.shields.io/github/stars/arumes31/rbackup?style=flat-square&labelColor=black&color=e0a800&logo=github&logoColor=white
