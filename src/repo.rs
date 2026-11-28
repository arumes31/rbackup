//! On-disk repository: encrypted content-addressed chunks plus encrypted snapshot manifests.
//!
//! Layout (everything needed for disaster recovery lives here, SQLite is only a cache):
//!   chunks/<2 hex>/<64 hex>        = MAGIC | nonce(24) | XChaCha20-Poly1305(zstd(chunk)), AAD = hash
//!   snapshots/<host>/<id>.snap     = MAGIC | nonce(24) | XChaCha20-Poly1305(zstd(json Snapshot)), AAD = "snap:<host>/<id>"
//! The key (32 bytes, hex) is kept outside the repo directory.

use anyhow::{Context, Result, anyhow, bail};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 4] = b"RBK1";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: String,
    /// 'f' file, 'd' dir, 'l' symlink
    pub kind: char,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// nanoseconds since epoch
    pub mtime: i64,
    pub ctime: i64,
    pub ino: u64,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub chunks: Vec<String>,
    /// blake3 of the whole file content
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
    /// Captured through the SQLite online backup API. WAL writes do not change the main
    /// file's mtime/ctime, so such entries are never reused by incrementals.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sqlite: bool,
    /// Extended attributes (incl. POSIX ACLs and file capabilities): (name, hex value).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub xattrs: Vec<(String, String)>,
    /// Fewer blocks allocated than the size: restored with holes instead of written zeros.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sparse: bool,
}

/// A Docker container running at backup time and its mounts (host source, container path).
/// No environment or command line: those hold passwords.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Container {
    pub name: String,
    pub image: String,
    pub mounts: Vec<(String, String)>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Snapshot {
    pub id: String,
    pub host: String,
    pub kind: String,
    pub started: i64,
    pub finished: i64,
    pub parent: Option<String>,
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub containers: Vec<Container>,
}

pub fn hash_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

pub fn valid_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// Host names and snapshot ids become path components: keep them boring.
pub fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
        && !s.starts_with('.')
}

pub struct Repo {
    root: PathBuf,
    cipher: XChaCha20Poly1305,
}

pub fn load_or_create_key(path: &Path) -> Result<[u8; 32]> {
    if !path.exists() {
        let mut k = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut k);
        if let Some(p) = path.parent() {
            fs::create_dir_all(p)?;
        }
        write_atomic(path, hex::encode(k).as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        }
    }
    parse_key(&fs::read_to_string(path).with_context(|| format!("read key {}", path.display()))?)
}

pub fn parse_key(s: &str) -> Result<[u8; 32]> {
    let v = hex::decode(s.trim()).context("key is not hex")?;
    v.try_into().map_err(|_| anyhow!("key must be 32 bytes"))
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    write_file(path, data, true)
}

/// Write via temp file + rename. Without `durable` the fsyncs are skipped: chunks are made
/// durable in bulk by `Repo::sync` before a snapshot referencing them is committed.
fn write_file(path: &Path, data: &[u8], durable: bool) -> Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow!("no parent"))?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".tmp-{}", rand::random::<u64>()));
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(data)?;
        if durable {
            f.sync_all()?;
        }
    }
    fs::rename(&tmp, path)?;
    // Persist the rename itself.
    if durable && let Ok(d) = fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

impl Repo {
    pub fn open(root: &Path, key: [u8; 32]) -> Result<Repo> {
        fs::create_dir_all(root.join("chunks"))?;
        fs::create_dir_all(root.join("snapshots"))?;
        Ok(Repo {
            root: root.to_path_buf(),
            cipher: XChaCha20Poly1305::new(&key.into()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn seal(&self, plain: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        let mut nonce = [0u8; 24];
        rand::thread_rng().fill_bytes(&mut nonce);
        let ct = self
            .cipher
            .encrypt(XNonce::from_slice(&nonce), Payload { msg: plain, aad })
            .map_err(|_| anyhow!("encrypt failed"))?;
        let mut out = Vec::with_capacity(4 + 24 + ct.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    fn open_sealed(&self, data: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        if data.len() < 28 || &data[..4] != MAGIC {
            bail!("bad object header");
        }
        self.cipher
            .decrypt(XNonce::from_slice(&data[4..28]), Payload { msg: &data[28..], aad })
            .map_err(|_| anyhow!("decrypt/authentication failed"))
    }

    /// Flush everything written to the repo filesystem (one syncfs instead of an fsync per chunk).
    pub fn sync(&self) -> Result<()> {
        let d = fs::File::open(&self.root)?;
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: valid open file descriptor.
            if unsafe { libc::syncfs(d.as_raw_fd()) } != 0 {
                bail!("syncfs: {}", std::io::Error::last_os_error());
            }
        }
        #[cfg(not(target_os = "linux"))]
        d.sync_all()?;
        Ok(())
    }

    /// After an unclean shutdown, chunks written since the last sync may be damaged. Check
    /// every chunk modified within `max_age` and delete broken ones (they get re-uploaded).
    pub fn check_recent(&self, max_age: std::time::Duration) -> Result<(u64, u64)> {
        let cutoff = std::time::SystemTime::now() - max_age;
        let (mut checked, mut removed) = (0, 0);
        for e in walkdir::WalkDir::new(self.root.join("chunks")).min_depth(2).max_depth(2) {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if !valid_hash(&name)
                || e.metadata()
                    .map(|m| m.modified().map(|t| t < cutoff).unwrap_or(true))
                    .unwrap_or(true)
            {
                continue;
            }
            checked += 1;
            if self.get_chunk(&name).is_err() {
                fs::remove_file(e.path())?;
                removed += 1;
            }
        }
        Ok((checked, removed))
    }

    pub fn chunk_path(&self, h: &str) -> PathBuf {
        self.root.join("chunks").join(&h[..2]).join(h)
    }

    pub fn has_chunk(&self, h: &str) -> bool {
        valid_hash(h) && self.chunk_path(h).exists()
    }

    /// Store a zstd-compressed chunk after checking it really hashes to `h`.
    /// Returns the number of bytes written (0 if it already existed).
    pub fn put_chunk(&self, h: &str, compressed: &[u8]) -> Result<u64> {
        if !valid_hash(h) {
            bail!("invalid hash");
        }
        let plain = zstd::decode_all(compressed).context("chunk is not valid zstd")?;
        if hash_hex(&plain) != h {
            bail!("chunk content does not match its hash");
        }
        let p = self.chunk_path(h);
        if p.exists() {
            return Ok(0);
        }
        let sealed = self.seal(compressed, h.as_bytes())?;
        write_file(&p, &sealed, false)?;
        Ok(sealed.len() as u64)
    }

    pub fn get_chunk_compressed(&self, h: &str) -> Result<Vec<u8>> {
        if !valid_hash(h) {
            bail!("invalid hash");
        }
        let data = fs::read(self.chunk_path(h)).with_context(|| format!("chunk {h} missing"))?;
        self.open_sealed(&data, h.as_bytes())
    }

    pub fn get_chunk(&self, h: &str) -> Result<Vec<u8>> {
        let plain = zstd::decode_all(&self.get_chunk_compressed(h)?[..])?;
        if hash_hex(&plain) != h {
            bail!("chunk {h} is corrupt");
        }
        Ok(plain)
    }

    fn snap_path(&self, host: &str, id: &str) -> Result<PathBuf> {
        if !valid_name(host) || !valid_name(id) {
            bail!("invalid host or snapshot id");
        }
        Ok(self.root.join("snapshots").join(host).join(format!("{id}.snap")))
    }

    pub fn save_snapshot(&self, s: &Snapshot) -> Result<()> {
        let p = self.snap_path(&s.host, &s.id)?;
        let json = serde_json::to_vec(s)?;
        let z = zstd::encode_all(&json[..], 3)?;
        let sealed = self.seal(&z, format!("snap:{}/{}", s.host, s.id).as_bytes())?;
        write_atomic(&p, &sealed)
    }

    pub fn load_snapshot(&self, host: &str, id: &str) -> Result<Snapshot> {
        let p = self.snap_path(host, id)?;
        let data = fs::read(&p).with_context(|| format!("snapshot {host}/{id} missing"))?;
        let z = self.open_sealed(&data, format!("snap:{host}/{id}").as_bytes())?;
        Ok(serde_json::from_slice(&zstd::decode_all(&z[..])?)?)
    }

    pub fn delete_snapshot(&self, host: &str, id: &str) -> Result<()> {
        let p = self.snap_path(host, id)?;
        if p.exists() {
            fs::remove_file(p)?;
        }
        Ok(())
    }

    pub fn hosts(&self) -> Result<Vec<String>> {
        let mut v = vec![];
        for e in fs::read_dir(self.root.join("snapshots"))? {
            let e = e?;
            if e.file_type()?.is_dir() {
                v.push(e.file_name().to_string_lossy().into_owned());
            }
        }
        v.sort();
        Ok(v)
    }

    /// Snapshot ids of a host, oldest first (ids are sortable timestamps).
    pub fn list_snapshots(&self, host: &str) -> Result<Vec<String>> {
        let dir = self.root.join("snapshots").join(host);
        let mut v = vec![];
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd {
                let n = e?.file_name().to_string_lossy().into_owned();
                if let Some(id) = n.strip_suffix(".snap") {
                    v.push(id.to_string());
                }
            }
        }
        v.sort();
        Ok(v)
    }

    /// Delete chunks not referenced by any snapshot. Caller must hold the repo write lock
    /// (no backup running), otherwise freshly uploaded chunks could be removed.
    pub fn gc(&self) -> Result<(u64, u64)> {
        let mut referenced = HashSet::new();
        for host in self.hosts()? {
            for id in self.list_snapshots(&host)? {
                let s = self.load_snapshot(&host, &id)?;
                for e in s.entries {
                    referenced.extend(e.chunks);
                }
            }
        }
        let (mut n, mut bytes) = (0u64, 0u64);
        for e in walkdir::WalkDir::new(self.root.join("chunks")).min_depth(2).max_depth(2) {
            let e = e?;
            let name = e.file_name().to_string_lossy();
            if name.starts_with(".tmp-") || !referenced.contains(name.as_ref()) {
                bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
                fs::remove_file(e.path())?;
                n += 1;
            }
        }
        Ok((n, bytes))
    }

    /// All chunk hashes currently stored.
    pub fn all_chunks(&self) -> Result<Vec<String>> {
        let mut v = vec![];
        for e in walkdir::WalkDir::new(self.root.join("chunks")).min_depth(2).max_depth(2) {
            let n = e?.file_name().to_string_lossy().into_owned();
            if valid_hash(&n) {
                v.push(n);
            }
        }
        Ok(v)
    }

    /// Total bytes used by chunks.
    pub fn size(&self) -> u64 {
        walkdir::WalkDir::new(self.root.join("chunks"))
            .into_iter()
            .filter_map(|e| e.ok())
            .filter_map(|e| e.metadata().ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .sum()
    }
}

/// Reassemble a file from the repo into `out`, checking the whole-file hash when present.
pub fn restore_file(repo: &Repo, e: &Entry, out: &mut dyn Write) -> Result<()> {
    let mut hasher = blake3::Hasher::new();
    for c in &e.chunks {
        let data = repo.get_chunk(c)?;
        hasher.update(&data);
        out.write_all(&data)?;
    }
    if let Some(h) = &e.hash
        && hasher.finalize().to_hex().as_str() != h
    {
        bail!("{}: content hash mismatch", e.path);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo() -> (tempfile::TempDir, Repo) {
        let d = tempfile::tempdir().unwrap();
        let r = Repo::open(&d.path().join("repo"), [7u8; 32]).unwrap();
        (d, r)
    }

    #[test]
    fn chunk_roundtrip_and_tamper() {
        let (_d, r) = repo();
        let data = b"hello world".repeat(100);
        let h = hash_hex(&data);
        let z = zstd::encode_all(&data[..], 3).unwrap();
        assert!(r.put_chunk(&h, &z).unwrap() > 0);
        assert_eq!(r.put_chunk(&h, &z).unwrap(), 0, "dedup");
        assert_eq!(r.get_chunk(&h).unwrap(), data);
        // wrong hash is rejected
        assert!(r.put_chunk(&hash_hex(b"x"), &z).is_err());
        // tampering is detected
        let p = r.chunk_path(&h);
        let mut raw = fs::read(&p).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 1;
        fs::write(&p, raw).unwrap();
        assert!(r.get_chunk(&h).is_err());
        // the startup check removes it so it gets re-uploaded
        r.sync().unwrap();
        assert_eq!(r.check_recent(std::time::Duration::from_secs(3600)).unwrap(), (1, 1));
        assert!(!r.has_chunk(&h));
    }

    #[test]
    fn snapshots_and_gc() {
        let (_d, r) = repo();
        let keep = b"keep".to_vec();
        let drop = b"drop".to_vec();
        for c in [&keep, &drop] {
            r.put_chunk(&hash_hex(c), &zstd::encode_all(&c[..], 1).unwrap()).unwrap();
        }
        let e = |c: &Vec<u8>| Entry {
            path: "/f".into(),
            kind: 'f',
            mode: 0o644,
            uid: 0,
            gid: 0,
            mtime: 0,
            ctime: 0,
            ino: 1,
            size: c.len() as u64,
            target: None,
            chunks: vec![hash_hex(c)],
            hash: Some(hash_hex(c)),
            sqlite: false,
            xattrs: vec![],
            sparse: false,
        };
        let s1 = Snapshot {
            id: "20260101T000000Z".into(),
            host: "h1".into(),
            entries: vec![e(&keep)],
            ..Default::default()
        };
        let s2 = Snapshot {
            id: "20260102T000000Z".into(),
            host: "h1".into(),
            entries: vec![e(&drop)],
            ..Default::default()
        };
        r.save_snapshot(&s1).unwrap();
        r.save_snapshot(&s2).unwrap();
        assert_eq!(r.list_snapshots("h1").unwrap(), vec![s1.id.clone(), s2.id.clone()]);
        assert_eq!(r.load_snapshot("h1", &s1.id).unwrap().entries, s1.entries);
        r.delete_snapshot("h1", &s2.id).unwrap();
        let (n, _) = r.gc().unwrap();
        assert_eq!(n, 1);
        assert!(r.has_chunk(&hash_hex(&keep)));
        assert!(!r.has_chunk(&hash_hex(&drop)));
        let mut out = vec![];
        restore_file(&r, &s1.entries[0], &mut out).unwrap();
        assert_eq!(out, keep);
        assert!(r.load_snapshot("../x", "y").is_err());
    }
}
