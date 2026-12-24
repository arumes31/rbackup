mod agent;
mod clock;
mod plat;
mod proto;
mod recovery_check;
mod repo;
mod server;

use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

const USAGE: &str = "rbackup <command>
  server                         run the backup server (env RBACKUP_DATA, RBACKUP_LISTEN, RBACKUP_KEY)
  host-add <name>                create a host on the server and print its enrollment token
  agent                          run the agent (reads /etc/rbackup/agent.json;
                                 Windows: C:/ProgramData/rbackup/agent.json)
  enroll <server-url> <token>    enroll this machine with the server
  check                          start check of the agent (config + one authenticated poll)
  version
Disaster recovery (reads the repo directly, no server needed):
  dr-check-dumps <repo> <keyfile> <host> <snapshot> <dump-path>...
  dr-list <repo> <keyfile> [host]
  dr-restore <repo> <keyfile> <host> <snapshot> <path> <target-dir>";

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
    match a(0) {
        "server" => tokio::runtime::Runtime::new()?.block_on(server::run_server()),
        "host-add" => host_add(a(1)),
        "agent" => agent::run_agent(),
        "enroll" => agent::enroll(a(1), a(2)),
        "check" => agent::check(),
        "version" => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        "dr-check-dumps" => {
            if args.len() < 6 {
                bail!("{USAGE}");
            }
            let key = repo::parse_key(&std::fs::read_to_string(a(2)).context("read key file")?)?;
            let repo = repo::Repo::open_read_only(Path::new(a(1)), key)?;
            let warnings = recovery_check::check_dumps(&repo, a(3), a(4), &args[5..])?;
            if warnings > 0 {
                eprintln!("Snapshot recorded {warnings} warning(s); inspect the backup job before sign-off.");
            }
            println!(
                "{} expected DB dump(s) verified in {}/{}; no database import performed",
                args.len() - 5,
                a(3),
                a(4)
            );
            Ok(())
        }
        "dr-list" => dr_list(a(1), a(2), a(3)),
        "dr-restore" => dr_restore(a(1), a(2), a(3), a(4), a(5), a(6)),
        _ => {
            eprintln!("{USAGE}");
            std::process::exit(2);
        }
    }
}

fn host_add(name: &str) -> Result<()> {
    if !repo::valid_name(name) {
        bail!("invalid host name");
    }
    let data = PathBuf::from(std::env::var("RBACKUP_DATA").unwrap_or_else(|_| "/data".into()));
    let c = server::db::open(&data.join("db/rbackup.db"))?;
    let tok = hex::encode(rand::random::<[u8; 24]>());
    c.execute(
        "INSERT INTO hosts(name, enroll_token, created) VALUES (?1, ?2, ?3) ON CONFLICT(name) DO UPDATE SET enroll_token=excluded.enroll_token",
        rusqlite::params![name, tok, crate::clock::now()],
    )?;
    server::db::audit(&c, "cli", "host-add", name);
    println!("{tok}");
    Ok(())
}

fn open_repo(repo: &str, key: &str) -> Result<repo::Repo> {
    let k = repo::parse_key(&std::fs::read_to_string(key).context("read key file")?)?;
    if !Path::new(repo).join("snapshots").is_dir() {
        bail!("{repo} is not an rbackup repository");
    }
    repo::Repo::open(Path::new(repo), k)
}

fn dr_list(repo: &str, key: &str, host: &str) -> Result<()> {
    let r = open_repo(repo, key)?;
    let hosts = if host.is_empty() { r.hosts()? } else { vec![host.to_string()] };
    for h in hosts {
        for id in r.list_snapshots(&h)? {
            let s = r.load_snapshot(&h, &id)?;
            let size: u64 = s.entries.iter().map(|e| e.size).sum();
            println!("{h}\t{id}\t{}\t{} entries\t{size} bytes", s.kind, s.entries.len());
        }
    }
    Ok(())
}

fn dr_restore(repo: &str, key: &str, host: &str, snap: &str, path: &str, target: &str) -> Result<()> {
    if target.is_empty() || path.is_empty() {
        bail!("{USAGE}");
    }
    let r = open_repo(repo, key)?;
    let s = r.load_snapshot(host, snap)?;
    let sel = server::select_entries(&s, &[path.to_string()]);
    let (mut n, mut errors) = (0, 0);
    for e in &sel {
        let dst = agent::target_path(target, &e.path)?;
        let res: Result<()> = (|| {
            // a link restored earlier (from a manifest a compromised host wrote) must not redirect writes
            if agent::through_symlink(target, if e.kind == 'd' { &dst } else { dst.parent().unwrap_or(&dst) }) {
                bail!("refusing to restore through a symlink below the target");
            }
            match e.kind {
                'd' => std::fs::create_dir_all(&dst)?,
                'l' => {
                    if let Some(p) = dst.parent() {
                        std::fs::create_dir_all(p)?;
                    }
                    let _ = std::fs::remove_file(&dst);
                    plat::symlink(e.target.as_deref().unwrap_or(""), &dst)?;
                }
                'f' => {
                    if let Some(p) = dst.parent() {
                        std::fs::create_dir_all(p)?;
                    }
                    restore_regular_file_atomic(&dst, e.mode, |f| repo::restore_file(&r, e, f))?;
                    n += 1;
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(err) = res {
            errors += 1;
            eprintln!("{}: {err:#}", e.path);
        }
    }
    println!("restored {n} files to {target}, {errors} errors");
    if errors > 0 {
        bail!("{errors} errors");
    }
    Ok(())
}

// Stage next to the destination and atomically replace its directory entry. Never
// open the final name for writing: it may already be a local file link.
fn restore_regular_file_atomic(dst: &Path, mode: u32, write: impl FnOnce(&mut std::fs::File) -> Result<()>) -> Result<()> {
    let parent = dst.parent().context("missing restore directory")?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    write(temp.as_file_mut())?;
    plat::set_file_mode(temp.as_file(), mode)?;
    temp.as_file().sync_all()?;
    temp.persist(dst).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod dr_restore_tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn regular_restore_replaces_only_the_destination_entry() {
        use std::{io::Write, os::unix::fs::PermissionsExt};

        let root = tempfile::tempdir().unwrap();
        let other = root.path().join("other-operator-file");
        let dst = root.path().join("restore-result");
        std::fs::write(&other, "unchanged").unwrap();
        std::os::unix::fs::symlink(&other, &dst).unwrap();
        restore_regular_file_atomic(&dst, 0o640, |f| Ok(f.write_all(b"restored")?)).unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"unchanged");
        assert!(!dst.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&dst).unwrap(), b"restored");
        assert_eq!(dst.metadata().unwrap().permissions().mode() & 0o777, 0o640);
    }

    #[test]
    fn interrupted_regular_restore_preserves_previous_file() {
        use std::io::Write;
        let root = tempfile::tempdir().unwrap();
        let dst = root.path().join("restore-result");
        std::fs::write(&dst, "previous complete copy").unwrap();
        let result = restore_regular_file_atomic(&dst, 0o600, |f| {
            f.write_all(b"incomplete")?;
            bail!("synthetic restore error");
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&dst).unwrap(), b"previous complete copy");
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }
}
