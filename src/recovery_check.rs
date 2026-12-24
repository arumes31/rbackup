//! Opt-in verification of the database dumps an operator expects in one recovery point.

use crate::repo::{self, Repo};
use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet};

pub fn check_dumps(repo: &Repo, host: &str, id: &str, expected: &[String]) -> Result<usize> {
    if expected.is_empty() {
        bail!("name at least one expected dump");
    }
    let mut paths = BTreeSet::new();
    for path in expected {
        if !path.starts_with("/_db/")
            || path.split('/').skip(1).any(|component| matches!(component, "" | "." | ".."))
            || path.contains('\\')
            || !repo::safe_path_any_sep(path)
            || !paths.insert(path.as_str())
        {
            bail!("expected a distinct, exact snapshot dump path under /_db/: {path:?}");
        }
    }

    let snapshot = repo.load_snapshot(host, id)?;
    let mut entries = BTreeMap::new();
    for entry in &snapshot.entries {
        if paths.contains(entry.path.as_str()) && entries.insert(entry.path.as_str(), entry).is_some() {
            bail!("duplicate entry for expected dump {:?}", entry.path);
        }
    }
    for path in paths {
        let entry = entries
            .get(path)
            .with_context(|| format!("expected dump {path:?} missing in {host}/{id}"))?;
        if entry.kind != 'f' || entry.size == 0 || entry.chunks.is_empty() || entry.hash.is_none() {
            bail!("expected dump {path:?} is not a nonempty regular file with a recorded hash");
        }
        let mut length = 0u64;
        repo::restore_file(repo, entry, &mut CountBytes(&mut length))
            .with_context(|| format!("verify expected dump {path:?} in {host}/{id}"))?;
        if length != entry.size {
            bail!("expected dump {path:?} does not match the recorded size");
        }
    }
    Ok(snapshot.warnings.len())
}

struct CountBytes<'a>(&'a mut u64);

impl std::io::Write for CountBytes<'_> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        *self.0 = self
            .0
            .checked_add(data.len() as u64)
            .ok_or_else(|| std::io::Error::other("dump length overflow"))?;
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::{Entry, Snapshot};
    use std::{fs, io::Write as _};

    const DUMP: &str = "/_db/app-db/postgres/app.dump";
    const SECOND: &str = "/_db/billing-db/mysql.sql";

    fn entry(repo: &Repo, path: &str, data: &[u8]) -> Entry {
        let chunk = repo.chunk_ids().of(data);
        repo.put_chunk(&chunk, &zstd::encode_all(data, 1).unwrap()).unwrap();
        Entry {
            path: path.into(),
            kind: 'f',
            mode: 0o600,
            uid: 0,
            gid: 0,
            mtime: 0,
            ctime: 0,
            ino: 1,
            size: data.len() as u64,
            target: None,
            chunks: vec![chunk],
            hash: Some(blake3::hash(data).to_hex().to_string()),
            sqlite: false,
            xattrs: vec![],
            sparse: false,
            wal: None,
        }
    }

    #[test]
    fn checks_named_dumps_in_the_selected_snapshot_only() {
        let temp = tempfile::tempdir().unwrap();
        let key: [u8; 32] = rand::random();
        let repository = Repo::open(temp.path(), key).unwrap();
        let first = entry(&repository, DUMP, b"test archive content");
        let second = entry(&repository, SECOND, b"test SQL content");
        let mut snapshot = Snapshot {
            host: "lab".into(),
            id: "first".into(),
            entries: vec![first.clone()],
            ..Default::default()
        };
        repository.save_snapshot(&snapshot).unwrap();
        snapshot.id = "second".into();
        snapshot.entries.push(second);
        snapshot.warnings.push("fixture warning".into());
        repository.save_snapshot(&snapshot).unwrap();
        snapshot.id = "files-only".into();
        snapshot.entries = vec![entry(&repository, "/file.txt", b"fixture file")];
        repository.save_snapshot(&snapshot).unwrap();
        drop(repository);

        let repository = Repo::open_read_only(temp.path(), key).unwrap();
        let want = [DUMP.into(), SECOND.into()];
        assert_eq!(check_dumps(&repository, "lab", "second", &want).unwrap(), 1);
        let missing = check_dumps(&repository, "lab", "first", &want).unwrap_err().to_string();
        assert!(missing.contains("missing in lab/first") && missing.contains(SECOND));
        assert!(check_dumps(&repository, "lab", "files-only", &want[..1]).is_err());
        assert_eq!(repository.load_snapshot("lab", "files-only").unwrap().entries.len(), 1);
        assert!(check_dumps(&repository, "lab", "second", &[]).is_err());
        assert!(check_dumps(&repository, "lab", "second", &[DUMP.into(), DUMP.into()]).is_err());
    }

    #[test]
    fn refuses_wrong_hash_size_or_missing_chunk() {
        let temp = tempfile::tempdir().unwrap();
        let repository = Repo::open(temp.path(), rand::random::<[u8; 32]>()).unwrap();
        let good = entry(&repository, DUMP, b"test archive content");
        for (wanted, change) in [("content hash mismatch", 0), ("recorded size", 1), ("verify expected dump", 2)] {
            let mut dump = good.clone();
            match change {
                0 => dump.hash = Some("0".repeat(64)),
                1 => dump.size += 1,
                _ => dump.chunks[0] = "0".repeat(64),
            }
            repository
                .save_snapshot(&Snapshot {
                    host: "lab".into(),
                    id: "candidate".into(),
                    entries: vec![dump],
                    ..Default::default()
                })
                .unwrap();
            let err = check_dumps(&repository, "lab", "candidate", &[DUMP.into()]).unwrap_err();
            assert!(format!("{err:#}").contains(wanted));
        }
    }

    #[test]
    fn read_only_check_leaves_a_pack_tail_untouched() {
        let temp = tempfile::tempdir().unwrap();
        let key: [u8; 32] = rand::random();
        let repository = Repo::open(temp.path(), key).unwrap();
        let dump = entry(&repository, DUMP, b"test archive content");
        repository
            .save_snapshot(&Snapshot {
                host: "lab".into(),
                id: "candidate".into(),
                entries: vec![dump],
                ..Default::default()
            })
            .unwrap();
        drop(repository);
        let pack = fs::read_dir(temp.path().join("packs")).unwrap().next().unwrap().unwrap().path();
        fs::OpenOptions::new()
            .append(true)
            .open(&pack)
            .unwrap()
            .write_all(b"incomplete trailing record")
            .unwrap();
        let before = fs::read(&pack).unwrap();
        let repository = Repo::open_read_only(temp.path(), key).unwrap();
        assert!(check_dumps(&repository, "lab", "candidate", &[DUMP.into()]).is_ok());
        assert_eq!(fs::read(&pack).unwrap(), before);
    }
}
