//! On-disk repository: encrypted content-addressed chunks plus encrypted snapshot manifests.
//!
//! Layout (everything needed for disaster recovery lives here, SQLite is only a cache):
//!   chunks/<2 hex>/<64 hex>        = MAGIC | nonce(24) | XChaCha20-Poly1305(zstd(chunk)), AAD = hash
//!   packs/<8 digits>.pack          = records of small chunks: PACK_MAGIC | 64 hex hash | u32 BE len | sealed chunk
//!   snapshots/<host>/<id>.snap     = MAGIC | nonce(24) | XChaCha20-Poly1305(zstd(json Snapshot)), AAD = "snap:<host>/<id>"
//! Packs keep the file count down (each small file is its own chunk). They are self-describing:
//! the index is rebuilt by reading the record headers when the repo is opened. Versions before
//! 0.5.0 cannot read packed chunks.
//!   format                         = "1" plain BLAKE3 chunk ids, "2" keyed BLAKE3, "1to2" migrating
//! The key (32 bytes, hex) is kept outside the repo directory.
//! Chunk ids are keyed BLAKE3 hashes (key derived from the repo key) since format 2, so the
//! file names do not reveal whether a known file is stored. Format 1 repositories used plain
//! BLAKE3 and are migrated in place by the server.

use anyhow::{Context, Result, anyhow, bail};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

const MAGIC: &[u8; 4] = b"RBK1";
const PACK_MAGIC: &[u8; 4] = b"RBP1";
const PACK_HEADER: u64 = 4 + 64 + 4;
/// Sealed chunks below this size go into packs.
pub const PACK_BELOW: usize = 64 * 1024;
/// A pack is closed and a new one started at this size.
const PACK_MAX: u64 = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Loc {
    pack: u32,
    /// offset of the sealed bytes (after the record header)
    off: u64,
    len: u32,
}

#[derive(Default)]
struct Packs {
    index: HashMap<[u8; 32], Loc>,
    /// pack currently appended to
    writer: Option<(u32, fs::File, u64)>,
    next: u32,
}

pub fn key_of(h: &str) -> Option<[u8; 32]> {
    hex::decode(h).ok()?.try_into().ok()
}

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
    /// SQLite only: size and mtime of the -wal file next to it at capture time. While the
    /// database and its WAL are unchanged, the copy is reused instead of copied again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wal: Option<String>,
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
    /// Extended attributes were captured (0.5.0+): an entry without ACLs really had none.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub xattrs: bool,
    /// Chunk ids are keyed (repository format 2); false for manifests of format 1.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keyed: bool,
}

/// Where a manifest lives; the name is also bound into its encryption (no swapping).
#[derive(Clone, Copy)]
enum Area {
    Snapshots,
    Logs,
}

impl Area {
    fn dir(self) -> &'static str {
        match self {
            Area::Snapshots => "snapshots",
            Area::Logs => "pitr",
        }
    }
    fn aad(self) -> &'static str {
        match self {
            Area::Snapshots => "snap",
            Area::Logs => "pitr",
        }
    }
}

pub fn hash_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// How chunk ids are derived from chunk contents.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ChunkIds {
    /// plain BLAKE3 (repository format 1)
    Plain,
    /// BLAKE3 keyed with a key derived from the repository key (format 2)
    Keyed([u8; 32]),
}

impl ChunkIds {
    pub fn of(&self, data: &[u8]) -> String {
        match self {
            ChunkIds::Plain => hash_hex(data),
            ChunkIds::Keyed(k) => blake3::keyed_hash(k, data).to_hex().to_string(),
        }
    }

    /// As sent to agents: "" for plain ids, else the hex key.
    pub fn to_wire(self) -> String {
        match self {
            ChunkIds::Plain => String::new(),
            ChunkIds::Keyed(k) => hex::encode(k),
        }
    }

    pub fn from_wire(s: &str) -> Result<ChunkIds> {
        if s.is_empty() {
            return Ok(ChunkIds::Plain);
        }
        Ok(ChunkIds::Keyed(key_of(s).ok_or_else(|| anyhow!("invalid chunk id key"))?))
    }

    pub fn keyed(&self) -> bool {
        matches!(self, ChunkIds::Keyed(_))
    }
}

/// Repository format (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    Plain = 1,
    Keyed = 2,
    /// format 1 being migrated to 2: both kinds of ids are valid until it finishes
    Migrating = 3,
}

impl Format {
    fn from_u8(v: u8) -> Format {
        match v {
            2 => Format::Keyed,
            3 => Format::Migrating,
            _ => Format::Plain,
        }
    }

    fn file_text(self) -> &'static str {
        match self {
            Format::Plain => "1",
            Format::Keyed => "2",
            Format::Migrating => "1to2",
        }
    }
}

pub fn valid_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// A manifest path that cannot climb out of a restore target: no `..` component.
pub fn safe_path(p: &str) -> bool {
    !p.contains('\0') && !p.split('/').any(|c| c == "..")
}

/// Like [`safe_path`], also splitting on `\\` (Windows separators, and archive readers that
/// treat them as such).
pub fn safe_path_any_sep(p: &str) -> bool {
    !p.contains('\0') && !p.split(['/', '\\']).any(|c| c == "..")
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
    packs: Mutex<Packs>,
    /// key of the keyed chunk ids (derived from the repo key)
    id_key: [u8; 32],
    format: AtomicU8,
    /// held while packs are rewritten: two rewrites share the open pack and would delete it
    rewriting: Mutex<()>,
}

/// A folder's entries; None only when it does not exist. Any other error is an error: read as
/// "empty", an unreadable folder would make GC delete every chunk only its manifests use.
fn read_dir_or_none(p: &Path) -> Result<Option<fs::ReadDir>> {
    match fs::read_dir(p) {
        Ok(rd) => Ok(Some(rd)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::from(e).context(format!("listing {}", p.display()))),
    }
}

/// Largest chunk the agent cuts (fastcdc maximum).
pub const MAX_CHUNK_BYTES: usize = 4 << 20;

/// Decompress at most `max` bytes: an upload that expands further (a decompression bomb from a
/// compromised agent) is refused before it can exhaust the server's memory.
pub fn decode_limited(z: &[u8], max: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut out = vec![];
    zstd::stream::read::Decoder::new(z)?.take(max as u64 + 1).read_to_end(&mut out)?;
    if out.len() > max {
        bail!("decompresses to more than {max} bytes");
    }
    Ok(out)
}

pub fn load_or_create_key(path: &Path) -> Result<[u8; 32]> {
    if !path.exists() {
        let mut k = [0u8; 32];
        rand::fill(&mut k);
        if let Some(p) = path.parent() {
            fs::create_dir_all(p)?;
        }
        // created owner-only, never readable by others even for a moment
        write_file(path, hex::encode(k).as_bytes(), true, 0o600)?;
    }
    parse_key(&fs::read_to_string(path).with_context(|| format!("read key {}", path.display()))?)
}

pub fn parse_key(s: &str) -> Result<[u8; 32]> {
    let v = hex::decode(s.trim()).context("key is not hex")?;
    v.try_into().map_err(|_| anyhow!("key must be 32 bytes"))
}

fn write_atomic(path: &Path, data: &[u8]) -> Result<()> {
    write_file(path, data, true, 0o666)
}

/// Write via temp file + rename. Without `durable` the fsyncs are skipped: chunks are made
/// durable in bulk by `Repo::sync` before a snapshot referencing them is committed.
/// `mode` is the creation mode (before the umask).
fn write_file(path: &Path, data: &[u8], durable: bool, mode: u32) -> Result<()> {
    let dir = path.parent().ok_or_else(|| anyhow!("no parent"))?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".tmp-{}", rand::random::<u64>()));
    {
        let mut f = crate::plat::create_mode(fs::OpenOptions::new().write(true).create_new(true), mode).open(&tmp)?;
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
        Self::open_impl(root, key, true)
    }

    /// Open an existing recovery copy without creating directories or repairing pack files.
    pub fn open_read_only(root: &Path, key: [u8; 32]) -> Result<Repo> {
        Self::open_impl(root, key, false)
    }

    fn open_impl(root: &Path, key: [u8; 32], writable: bool) -> Result<Repo> {
        let fresh = if writable {
            fs::create_dir_all(root.join("chunks"))?;
            fs::create_dir_all(root.join("snapshots"))?;
            fs::create_dir_all(root.join("packs"))?;
            !root.join("format").exists()
                && fs::read_dir(root.join("snapshots"))?.next().is_none()
                && fs::read_dir(root.join("chunks"))?.next().is_none()
                && fs::read_dir(root.join("packs"))?.next().is_none()
        } else {
            if !fs::metadata(root.join("snapshots"))?.is_dir() {
                bail!("not an rbackup repository");
            }
            false
        };
        let r = Repo {
            root: root.to_path_buf(),
            cipher: XChaCha20Poly1305::new(&key.into()),
            packs: Mutex::new(Packs::default()),
            id_key: blake3::derive_key("rbackup 2026-12 chunk id", &key),
            format: AtomicU8::new(Format::Plain as u8),
            rewriting: Mutex::new(()),
        };
        let format = match fs::read_to_string(root.join("format")) {
            Ok(t) => match t.trim() {
                "1" => Format::Plain,
                "2" => Format::Keyed,
                "1to2" => Format::Migrating,
                other => bail!("unknown repository format {other:?} (written by a newer version?)"),
            },
            Err(e) if !writable && e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            Err(_) if fresh => Format::Keyed,
            Err(_) => Format::Plain,
        };
        if fresh {
            r.set_format(format)?;
        } else {
            r.format.store(format as u8, Ordering::SeqCst);
        }
        if writable || root.join("packs").try_exists()? {
            r.load_packs(writable)?;
        }
        Ok(r)
    }

    pub fn format(&self) -> Format {
        Format::from_u8(self.format.load(Ordering::SeqCst))
    }

    /// Record the format durably (the file is the source of truth after a restart).
    pub fn set_format(&self, f: Format) -> Result<()> {
        let p = self.root.join("format");
        if fs::read_to_string(&p).ok().as_deref().map(str::trim) != Some(f.file_text()) {
            write_atomic(&p, format!("{}\n", f.file_text()).as_bytes())?;
        }
        self.format.store(f as u8, Ordering::SeqCst);
        Ok(())
    }

    /// The ids new chunks get (keyed from the start of a migration on).
    pub fn chunk_ids(&self) -> ChunkIds {
        match self.format() {
            Format::Plain => ChunkIds::Plain,
            Format::Keyed | Format::Migrating => ChunkIds::Keyed(self.id_key),
        }
    }

    /// Whether `h` is a valid id of `plain` in the current format.
    fn id_matches(&self, h: &str, plain: &[u8]) -> bool {
        match self.format() {
            Format::Plain => hash_hex(plain) == h,
            Format::Keyed => ChunkIds::Keyed(self.id_key).of(plain) == h,
            Format::Migrating => hash_hex(plain) == h || ChunkIds::Keyed(self.id_key).of(plain) == h,
        }
    }

    fn packs(&self) -> std::sync::MutexGuard<'_, Packs> {
        self.packs.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn pack_path(&self, id: u32) -> PathBuf {
        self.root.join("packs").join(format!("{id:08}.pack"))
    }

    fn pack_ids(&self) -> Result<Vec<u32>> {
        let mut v = vec![];
        for e in fs::read_dir(self.root.join("packs"))? {
            let n = e?.file_name().to_string_lossy().into_owned();
            if let Some(id) = n.strip_suffix(".pack").and_then(|s| s.parse().ok()) {
                v.push(id);
            }
        }
        v.sort();
        Ok(v)
    }

    /// Records of one pack: (hash, location), up to the first damaged or incomplete record.
    /// With `cut`, that tail (a crash while appending, before the chunk was ever committed) is
    /// removed from the file; only safe while no upload can append (when the repo is opened).
    fn scan_pack(&self, id: u32, cut: bool) -> Result<Vec<(String, Loc)>> {
        let p = self.pack_path(id);
        // Read-only, so disaster recovery also works from a read-only copy of the repo.
        let mut f = fs::File::open(&p)?;
        let size = f.metadata()?.len();
        let mut out = vec![];
        let mut off = 0u64;
        let mut head = [0u8; PACK_HEADER as usize];
        while off + PACK_HEADER <= size {
            f.seek(SeekFrom::Start(off))?;
            f.read_exact(&mut head)?;
            let h = String::from_utf8_lossy(&head[4..68]).into_owned();
            let len = u32::from_be_bytes(head[68..72].try_into()?);
            if &head[..4] != PACK_MAGIC || !valid_hash(&h) || off + PACK_HEADER + len as u64 > size {
                break;
            }
            out.push((
                h,
                Loc {
                    pack: id,
                    off: off + PACK_HEADER,
                    len,
                },
            ));
            off += PACK_HEADER + len as u64;
        }
        if cut && off < size {
            eprintln!("pack {}: cutting {} damaged trailing bytes", p.display(), size - off);
            if let Err(e) = fs::OpenOptions::new().write(true).open(&p).and_then(|w| w.set_len(off)) {
                eprintln!("pack {}: cannot cut ({e}), ignoring the tail", p.display());
            }
        }
        Ok(out)
    }

    fn load_packs(&self, repair: bool) -> Result<()> {
        let mut index = HashMap::new();
        let ids = self.pack_ids()?;
        for id in &ids {
            for (h, loc) in self.scan_pack(*id, repair)? {
                if let Some(k) = key_of(&h) {
                    index.insert(k, loc);
                }
            }
        }
        let mut p = self.packs();
        p.index = index;
        p.next = ids.last().map(|i| i + 1).unwrap_or(0);
        p.writer = None; // never append to a pack written by an earlier process
        Ok(())
    }

    /// Append sealed bytes for `h` to the open pack (caller holds the lock).
    fn pack_append(&self, p: &mut Packs, h: &str, sealed: &[u8]) -> Result<()> {
        if p.writer.as_ref().is_none_or(|(_, _, len)| *len >= PACK_MAX) {
            let id = p.next;
            p.next += 1;
            let f = fs::OpenOptions::new().create_new(true).append(true).open(self.pack_path(id))?;
            p.writer = Some((id, f, 0));
        }
        let Some((id, f, len)) = p.writer.as_mut() else {
            bail!("no pack writer")
        };
        let mut rec = Vec::with_capacity(PACK_HEADER as usize + sealed.len());
        rec.extend_from_slice(PACK_MAGIC);
        rec.extend_from_slice(h.as_bytes());
        rec.extend_from_slice(&(sealed.len() as u32).to_be_bytes());
        rec.extend_from_slice(sealed);
        if let Err(e) = f.write_all(&rec) {
            // A partial record (disk full) would misplace every later one: cut it off and
            // start a new pack for the next chunk.
            let _ = f.set_len(*len);
            p.writer = None;
            return Err(e.into());
        }
        let loc = Loc {
            pack: *id,
            off: *len + PACK_HEADER,
            len: sealed.len() as u32,
        };
        *len += rec.len() as u64;
        if let Some(k) = key_of(h) {
            p.index.insert(k, loc);
        }
        Ok(())
    }

    fn read_packed(&self, loc: Loc) -> Result<Vec<u8>> {
        let f = fs::File::open(self.pack_path(loc.pack))?;
        let mut buf = vec![0u8; loc.len as usize];
        crate::plat::read_exact_at(&f, &mut buf, loc.off)?;
        Ok(buf)
    }

    fn packed(&self, h: &str) -> Option<Loc> {
        key_of(h).and_then(|k| self.packs().index.get(&k).copied())
    }

    /// Rewrite every pack that holds a record failing `keep`: the kept records move to a new
    /// pack, the old pack is deleted after a sync. Returns (records dropped, bytes freed).
    /// Caller must hold the repo write lock (no uploads meanwhile).
    fn rewrite_packs(&self, keep: impl Fn(&str, Loc) -> bool) -> Result<(u64, u64)> {
        let _one = self.rewriting.lock().unwrap_or_else(|p| p.into_inner());
        // Close the open pack so every existing pack is immutable while we work.
        self.packs().writer = None;
        let (mut dropped, mut freed) = (0u64, 0u64);
        let mut old = vec![];
        for id in self.pack_ids()? {
            let recs = self.scan_pack(id, false)?;
            if recs.iter().all(|(h, l)| keep(h, *l)) {
                continue;
            }
            for (h, l) in &recs {
                if keep(h, *l) {
                    let sealed = self.read_packed(*l)?;
                    let mut p = self.packs();
                    self.pack_append(&mut p, h, &sealed)?;
                } else {
                    dropped += 1;
                    freed += PACK_HEADER + l.len as u64;
                    if let Some(k) = key_of(h) {
                        let mut p = self.packs();
                        if p.index.get(&k) == Some(l) {
                            p.index.remove(&k);
                        }
                    }
                }
            }
            old.push(id);
        }
        if !old.is_empty() {
            self.packs().writer = None;
            self.sync()?; // the moved records are durable before the originals go
            for id in old {
                fs::remove_file(self.pack_path(id))?;
            }
        }
        Ok((dropped, freed))
    }

    /// Move small loose chunk files into packs (repositories written before 0.5.0).
    /// Caller must hold the repo write lock. Returns the number of chunks moved.
    pub fn repack_loose(&self) -> Result<u64> {
        let _one = self.rewriting.lock().unwrap_or_else(|p| p.into_inner());
        let mut moved = vec![];
        for e in walkdir::WalkDir::new(self.root.join("chunks")).min_depth(2).max_depth(2) {
            let e = e?;
            let name = e.file_name().to_string_lossy().into_owned();
            if !valid_hash(&name) || e.metadata()?.len() as usize >= PACK_BELOW {
                continue;
            }
            let sealed = fs::read(e.path())?;
            let mut p = self.packs();
            if !key_of(&name).is_some_and(|k| p.index.contains_key(&k)) {
                self.pack_append(&mut p, &name, &sealed)?;
            }
            moved.push(e.path().to_path_buf());
        }
        if !moved.is_empty() {
            self.packs().writer = None;
            self.sync()?;
            for p in &moved {
                fs::remove_file(p)?;
            }
        }
        Ok(moved.len() as u64)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn seal(&self, plain: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
        let mut nonce = [0u8; 24];
        rand::fill(&mut nonce);
        let ct = self
            .cipher
            .encrypt(&XNonce::from(nonce), Payload { msg: plain, aad })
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
            .decrypt(
                &XNonce::try_from(&data[4..28]).map_err(|_| anyhow!("bad nonce"))?,
                Payload { msg: &data[28..], aad },
            )
            .map_err(|_| anyhow!("decrypt/authentication failed"))
    }

    /// Flush everything written to the repo filesystem (one syncfs instead of an fsync per chunk).
    pub fn sync(&self) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            let d = fs::File::open(&self.root)?;
            use std::os::fd::AsRawFd;
            // SAFETY: valid open file descriptor.
            if unsafe { libc::syncfs(d.as_raw_fd()) } != 0 {
                bail!("syncfs: {}", std::io::Error::last_os_error());
            }
        }
        #[cfg(all(unix, not(target_os = "linux")))]
        fs::File::open(&self.root)?.sync_all()?;
        // shortcut: no flush on Windows (the server runs on Linux; only tests run it there)
        Ok(())
    }

    /// After an unclean shutdown, chunks written since the last sync may be damaged. Check
    /// every chunk modified within `max_age` and delete broken ones; returns (checked, removed
    /// hashes). Removed chunks must be re-uploaded (the server lets agents re-read those files).
    pub fn check_recent(&self, max_age: std::time::Duration) -> Result<(u64, Vec<String>)> {
        let cutoff = std::time::SystemTime::now() - max_age;
        let (mut checked, mut removed) = (0, vec![]);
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
                removed.push(name);
            }
        }
        // Packs written recently: drop records that fail to decrypt or hash.
        let recent: HashSet<u32> = self
            .pack_ids()?
            .into_iter()
            .filter(|id| {
                fs::metadata(self.pack_path(*id))
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t >= cutoff)
            })
            .collect();
        let mut bad = HashSet::new();
        for id in &recent {
            for (h, l) in self.scan_pack(*id, false)? {
                checked += 1;
                if self.open_chunk(&h, &self.read_packed(l)?).is_err() {
                    bad.insert(h);
                }
            }
        }
        if !bad.is_empty() {
            self.rewrite_packs(|h, l| !(recent.contains(&l.pack) && bad.contains(h)))?;
            removed.extend(bad);
        }
        Ok((checked, removed))
    }

    /// Remove a chunk that failed verification (its data is useless); it can be uploaded again.
    /// Caller must hold the repo write lock.
    pub fn remove_chunk(&self, h: &str) -> Result<()> {
        if !valid_hash(h) {
            bail!("invalid hash");
        }
        let p = self.chunk_path(h);
        if p.exists() {
            fs::remove_file(p)?;
        }
        if let Some(bad) = self.packed(h) {
            self.rewrite_packs(|x, l| !(x == h && l == bad))?;
        }
        Ok(())
    }

    fn open_chunk(&self, h: &str, sealed: &[u8]) -> Result<Vec<u8>> {
        let plain = zstd::decode_all(&self.open_sealed(sealed, h.as_bytes())?[..])?;
        if !self.id_matches(h, &plain) {
            bail!("chunk {h} is corrupt");
        }
        Ok(plain)
    }

    pub fn chunk_path(&self, h: &str) -> PathBuf {
        self.root.join("chunks").join(&h[..2]).join(h)
    }

    pub fn has_chunk(&self, h: &str) -> bool {
        valid_hash(h) && (self.packed(h).is_some() || self.chunk_path(h).exists())
    }

    /// Store a zstd-compressed chunk after checking it really hashes to `h`.
    /// Returns the number of bytes written (0 if it already existed).
    pub fn put_chunk(&self, h: &str, compressed: &[u8]) -> Result<u64> {
        if !valid_hash(h) {
            bail!("invalid hash");
        }
        let plain = decode_limited(compressed, MAX_CHUNK_BYTES).context("chunk is not valid zstd")?;
        if !self.id_matches(h, &plain) {
            bail!("chunk content does not match its hash");
        }
        if self.has_chunk(h) {
            return Ok(0);
        }
        let sealed = self.seal(compressed, h.as_bytes())?;
        if sealed.len() < PACK_BELOW {
            let mut p = self.packs();
            if key_of(h).is_some_and(|k| p.index.contains_key(&k)) {
                return Ok(0); // uploaded concurrently
            }
            self.pack_append(&mut p, h, &sealed)?;
        } else {
            write_file(&self.chunk_path(h), &sealed, false, 0o666)?;
        }
        Ok(sealed.len() as u64)
    }

    pub fn get_chunk_compressed(&self, h: &str) -> Result<Vec<u8>> {
        if !valid_hash(h) {
            bail!("invalid hash");
        }
        let data = match fs::read(self.chunk_path(h)) {
            Ok(d) => d,
            Err(_) => match self.packed(h) {
                Some(l) => self.read_packed(l)?,
                None => bail!("chunk {h} missing"),
            },
        };
        self.open_sealed(&data, h.as_bytes())
    }

    /// Verification of one stored chunk: Ok(None) when intact (or removed since it was listed),
    /// Ok(Some(why)) when its stored bytes are damaged, Err when it could not be read at all:
    /// an I/O error proves nothing about the data, so it is never a reason to delete it.
    pub fn check_chunk(&self, h: &str) -> Result<Option<String>> {
        let data = match fs::read(self.chunk_path(h)) {
            Ok(d) => d,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match self.packed(h) {
                Some(l) => self.read_packed(l)?,
                None => return Ok(None),
            },
            Err(e) => return Err(e.into()),
        };
        Ok(match self.open_chunk(h, &data) {
            Ok(_) => None,
            Err(e) => Some(format!("{e:#}")),
        })
    }

    pub fn get_chunk(&self, h: &str) -> Result<Vec<u8>> {
        let plain = zstd::decode_all(&self.get_chunk_compressed(h)?[..])?;
        if !self.id_matches(h, &plain) {
            bail!("chunk {h} is corrupt");
        }
        Ok(plain)
    }

    /// Number of packs and packed chunks.
    pub fn pack_stats(&self) -> (usize, usize) {
        (self.pack_ids().map(|v| v.len()).unwrap_or(0), self.packs().index.len())
    }

    fn manifest_path(&self, area: Area, host: &str, id: &str) -> Result<PathBuf> {
        if !valid_name(host) || !valid_name(id) {
            bail!("invalid host or snapshot id");
        }
        Ok(self.root.join(area.dir()).join(host).join(format!("{id}.snap")))
    }

    fn save_manifest(&self, area: Area, s: &Snapshot) -> Result<()> {
        let p = self.manifest_path(area, &s.host, &s.id)?;
        let json = serde_json::to_vec(s)?;
        let z = zstd::encode_all(&json[..], 3)?;
        let sealed = self.seal(&z, format!("{}:{}/{}", area.aad(), s.host, s.id).as_bytes())?;
        write_atomic(&p, &sealed)
    }

    /// Decrypted, decompressed manifest JSON.
    fn manifest_json(&self, area: Area, host: &str, id: &str) -> Result<Vec<u8>> {
        let p = self.manifest_path(area, host, id)?;
        let data = fs::read(&p).with_context(|| format!("{} {host}/{id} missing", area.aad()))?;
        let z = self.open_sealed(&data, format!("{}:{host}/{id}", area.aad()).as_bytes())?;
        Ok(zstd::decode_all(&z[..])?)
    }

    fn delete_manifest(&self, area: Area, host: &str, id: &str) -> Result<()> {
        let p = self.manifest_path(area, host, id)?;
        if p.exists() {
            fs::remove_file(p)?;
        }
        Ok(())
    }

    fn area_hosts(&self, area: Area) -> Result<Vec<String>> {
        let mut v = vec![];
        if let Some(rd) = read_dir_or_none(&self.root.join(area.dir()))? {
            for e in rd {
                let e = e?;
                if e.file_type()?.is_dir() {
                    v.push(e.file_name().to_string_lossy().into_owned());
                }
            }
        }
        v.sort();
        Ok(v)
    }

    fn list_manifests(&self, area: Area, host: &str) -> Result<Vec<String>> {
        let dir = self.root.join(area.dir()).join(host);
        let mut v = vec![];
        if let Some(rd) = read_dir_or_none(&dir)? {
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

    pub fn save_snapshot(&self, s: &Snapshot) -> Result<()> {
        self.save_manifest(Area::Snapshots, s)
    }

    pub fn load_snapshot(&self, host: &str, id: &str) -> Result<Snapshot> {
        Ok(serde_json::from_slice(&self.manifest_json(Area::Snapshots, host, id)?)?)
    }

    pub fn delete_snapshot(&self, host: &str, id: &str) -> Result<()> {
        self.delete_manifest(Area::Snapshots, host, id)
    }

    pub fn hosts(&self) -> Result<Vec<String>> {
        self.area_hosts(Area::Snapshots)
    }

    /// Snapshot ids of a host, oldest first (ids are sortable timestamps).
    pub fn list_snapshots(&self, host: &str) -> Result<Vec<String>> {
        self.list_manifests(Area::Snapshots, host)
    }

    /// Database transaction logs (point-in-time recovery) uploaded between backups: manifests
    /// like snapshots, kept apart so they never count as restore points.
    pub fn save_log(&self, s: &Snapshot) -> Result<()> {
        self.save_manifest(Area::Logs, s)
    }

    pub fn load_log(&self, host: &str, id: &str) -> Result<Snapshot> {
        Ok(serde_json::from_slice(&self.manifest_json(Area::Logs, host, id)?)?)
    }

    pub fn delete_log(&self, host: &str, id: &str) -> Result<()> {
        self.delete_manifest(Area::Logs, host, id)
    }

    pub fn log_hosts(&self) -> Result<Vec<String>> {
        self.area_hosts(Area::Logs)
    }

    pub fn list_logs(&self, host: &str) -> Result<Vec<String>> {
        self.list_manifests(Area::Logs, host)
    }

    /// Delete chunks not referenced by any snapshot. Caller must hold the repo write lock
    /// (no backup running), otherwise freshly uploaded chunks could be removed.
    pub fn gc(&self) -> Result<(u64, u64)> {
        let referenced = self.referenced_chunks()?;
        let is_ref = |h: &str| key_of(h).is_some_and(|k| referenced.contains(&k));
        let (mut n, mut bytes) = (0u64, 0u64);
        for e in walkdir::WalkDir::new(self.root.join("chunks")).min_depth(2).max_depth(2) {
            let e = e?;
            let name = e.file_name().to_string_lossy();
            if name.starts_with(".tmp-") || !is_ref(&name) {
                bytes += e.metadata().map(|m| m.len()).unwrap_or(0);
                fs::remove_file(e.path())?;
                n += 1;
            }
        }
        // Packed chunks: also drop duplicates (a record superseded by a later copy).
        let (pn, pb) =
            self.rewrite_packs(|h, l| key_of(h).is_some_and(|k| referenced.contains(&k) && self.packs().index.get(&k) == Some(&l)))?;
        Ok((n + pn, bytes + pb))
    }

    /// Every chunk referenced by any snapshot, as 32-byte ids. Manifests are read one at a time
    /// and only their chunk lists are parsed, so memory stays at ~32 bytes per distinct chunk
    /// (plus one manifest's chunk list) instead of whole manifests and hex strings.
    pub fn referenced_chunks(&self) -> Result<HashSet<[u8; 32]>> {
        #[derive(Deserialize)]
        struct Refs {
            entries: Vec<RefEntry>,
        }
        #[derive(Deserialize)]
        struct RefEntry {
            #[serde(default)]
            chunks: Vec<ChunkRef>,
        }
        struct ChunkRef([u8; 32]);
        impl<'de> Deserialize<'de> for ChunkRef {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
                let s = <std::borrow::Cow<'de, str>>::deserialize(d)?;
                key_of(&s).map(ChunkRef).ok_or_else(|| serde::de::Error::custom("invalid chunk id"))
            }
        }
        let mut referenced = HashSet::new();
        for area in [Area::Snapshots, Area::Logs] {
            for host in self.area_hosts(area)? {
                for id in self.list_manifests(area, &host)? {
                    let r: Refs = serde_json::from_slice(&self.manifest_json(area, &host, &id)?)
                        .with_context(|| format!("{} {host}/{id}", area.aad()))?;
                    referenced.extend(r.entries.into_iter().flat_map(|e| e.chunks).map(|c| c.0));
                }
            }
        }
        Ok(referenced)
    }

    /// All chunk hashes currently stored.
    pub fn all_chunks(&self) -> Result<Vec<String>> {
        let mut v: Vec<String> = self.packs().index.keys().map(hex::encode).collect();
        for e in walkdir::WalkDir::new(self.root.join("chunks")).min_depth(2).max_depth(2) {
            let n = e?.file_name().to_string_lossy().into_owned();
            if valid_hash(&n) {
                v.push(n);
            }
        }
        Ok(v)
    }

    /// Total bytes used by chunks (loose and packed).
    pub fn size(&self) -> u64 {
        walkdir::WalkDir::new(self.root.join("chunks"))
            .into_iter()
            .chain(walkdir::WalkDir::new(self.root.join("packs")))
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

/// Bytes `start..=end` of a file (for HTTP range requests). Each chunk is still verified
/// against its hash; the whole-file hash cannot be checked for a part.
pub fn restore_range(repo: &Repo, e: &Entry, start: u64, end: u64, out: &mut dyn Write) -> Result<()> {
    let mut pos = 0u64;
    for c in &e.chunks {
        if pos > end {
            break;
        }
        let data = repo.get_chunk(c)?;
        let (a, b) = (pos, pos + data.len() as u64); // this chunk covers a..b
        pos = b;
        if b <= start {
            continue;
        }
        let from = start.saturating_sub(a) as usize;
        let to = ((end + 1).min(b) - a) as usize;
        out.write_all(&data[from..to])?;
    }
    Ok(())
}

/// Parse a single "bytes=a-b" / "bytes=a-" / "bytes=-n" range against `size`; None when the
/// header is absent, malformed, unsatisfiable or asks for several ranges (then the whole file is sent).
pub fn parse_range(h: &str, size: u64) -> Option<(u64, u64)> {
    let spec = h.trim().strip_prefix("bytes=")?;
    if spec.contains(',') || size == 0 {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (start, end) = if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        (size.saturating_sub(n), size - 1)
    } else {
        let start: u64 = a.parse().ok()?;
        let end = if b.is_empty() {
            size - 1
        } else {
            b.parse::<u64>().ok()?.min(size - 1)
        };
        (start, end)
    };
    (start <= end && start < size).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_paths() {
        assert!(safe_path("/etc/a..b") && safe_path("/_db/x.sql") && safe_path("/a/..\\b"));
        assert!(!safe_path("/a/../b") && !safe_path("/a/..") && !safe_path("/a\0b"));
        assert!(!safe_path_any_sep("/a/..\\b") && !safe_path_any_sep("C:\\x\\..\\y"));
        assert!(safe_path_any_sep("/C:/Users/x"));
    }

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-99", 1000), Some((0, 99)));
        assert_eq!(parse_range("bytes=900-", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=-100", 1000), Some((900, 999)));
        assert_eq!(parse_range("bytes=990-2000", 1000), Some((990, 999)));
        assert_eq!(parse_range("bytes=1000-", 1000), None);
        assert_eq!(parse_range("bytes=0-1,5-6", 1000), None);
        assert_eq!(parse_range("items=0-1", 1000), None);
    }

    #[test]
    fn partial_reads_across_chunks() {
        let (_d, r) = repo();
        let parts: Vec<Vec<u8>> = (0..3u8).map(|i| vec![b'a' + i; 100_000]).collect();
        let chunks: Vec<String> = parts
            .iter()
            .map(|p| {
                let h = r.chunk_ids().of(p);
                r.put_chunk(&h, &zstd::encode_all(&p[..], 1).unwrap()).unwrap();
                h
            })
            .collect();
        let whole: Vec<u8> = parts.concat();
        let e = Entry {
            path: "/f".into(),
            kind: 'f',
            mode: 0o644,
            uid: 0,
            gid: 0,
            mtime: 0,
            ctime: 0,
            ino: 1,
            size: whole.len() as u64,
            target: None,
            chunks,
            hash: Some(hash_hex(&whole)),
            sqlite: false,
            xattrs: vec![],
            sparse: false,
            wal: None,
        };
        for (a, b) in [(0, 0), (99_990, 100_010), (150_000, 299_999), (0, 299_999), (250_000, 250_001)] {
            let mut out = vec![];
            restore_range(&r, &e, a, b, &mut out).unwrap();
            assert_eq!(out, &whole[a as usize..=b as usize], "{a}-{b}");
        }
    }

    fn repo() -> (tempfile::TempDir, Repo) {
        let d = tempfile::tempdir().unwrap();
        let r = Repo::open(&d.path().join("repo"), [7u8; 32]).unwrap();
        (d, r)
    }

    #[test]
    fn chunk_roundtrip_and_tamper() {
        let (_d, r) = repo();
        let data = noise(200_000, 5); // incompressible: stays a loose chunk file
        let h = r.chunk_ids().of(&data);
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
        // verification calls that damage (a read error would be Err, never a reason to delete)
        assert!(r.check_chunk(&h).unwrap().is_some());
        // the startup check removes it so it gets re-uploaded
        r.sync().unwrap();
        assert_eq!(r.check_recent(std::time::Duration::from_secs(3600)).unwrap(), (1, vec![h.clone()]));
        assert!(!r.has_chunk(&h));
        assert!(r.check_chunk(&put(&r, b"intact")).unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_host_folder_is_an_error_not_empty() {
        use std::os::unix::fs::PermissionsExt;
        let (d, r) = repo();
        let dir = d.path().join("repo/snapshots/web1");
        fs::create_dir_all(&dir).unwrap();
        assert!(r.list_snapshots("never-backed-up").unwrap().is_empty(), "missing: empty");
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o000)).unwrap();
        let unreadable = fs::read_dir(&dir).is_err(); // root reads it anyway
        if unreadable {
            assert!(r.list_snapshots("web1").is_err(), "GC must not take its chunks as unreferenced");
            assert!(r.gc().is_err());
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn uploads_cannot_expand_without_bound() {
        let (_d, r) = repo();
        let big = vec![0u8; MAX_CHUNK_BYTES + 1];
        let z = zstd::encode_all(&big[..], 3).unwrap(); // a few hundred bytes
        assert!(decode_limited(&z, MAX_CHUNK_BYTES).is_err());
        assert!(r.put_chunk(&r.chunk_ids().of(&big), &z).is_err());
        assert_eq!(decode_limited(&z, MAX_CHUNK_BYTES + 1).unwrap().len(), big.len());
    }

    fn put(r: &Repo, data: &[u8]) -> String {
        let h = r.chunk_ids().of(data);
        r.put_chunk(&h, &zstd::encode_all(data, 3).unwrap()).unwrap();
        h
    }

    fn noise(n: usize, seed: u32) -> Vec<u8> {
        let mut x = seed | 1;
        (0..n)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect()
    }

    #[test]
    fn small_chunks_are_packed_and_survive_reopen_and_truncation() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("repo");
        let r = Repo::open(&root, [7u8; 32]).unwrap();
        let small: Vec<String> = (0..20).map(|i| put(&r, format!("small chunk {i}").as_bytes())).collect();
        let big = put(&r, &noise(200_000, 3)); // incompressible, above PACK_BELOW: loose file
        assert!(r.chunk_path(&big).exists());
        assert!(!r.chunk_path(&small[0]).exists());
        assert_eq!(r.pack_stats(), (1, 20));
        assert_eq!(
            r.put_chunk(&small[3], &zstd::encode_all(&b"small chunk 3"[..], 3).unwrap())
                .unwrap(),
            0
        );
        r.sync().unwrap();
        drop(r);
        // a crash mid-append leaves a partial record at the end
        let pack = root.join("packs/00000000.pack");
        let mut f = fs::OpenOptions::new().append(true).open(&pack).unwrap();
        f.write_all(b"RBP1deadbeef").unwrap();
        drop(f);
        let r = Repo::open(&root, [7u8; 32]).unwrap();
        for (i, h) in small.iter().enumerate() {
            assert_eq!(r.get_chunk(h).unwrap(), format!("small chunk {i}").as_bytes());
        }
        assert_eq!(r.all_chunks().unwrap().len(), 21);
        // new chunks go to a new pack, never appended after the cut
        put(&r, b"after reopen");
        assert_eq!(r.pack_stats(), (2, 21));
    }

    #[test]
    fn gc_and_verification_handle_packed_chunks() {
        let (_d, r) = repo();
        let keep = put(&r, b"keep me");
        let drop = put(&r, b"drop me");
        let e = Entry {
            path: "/f".into(),
            kind: 'f',
            mode: 0o644,
            uid: 0,
            gid: 0,
            mtime: 0,
            ctime: 0,
            ino: 1,
            size: 7,
            target: None,
            chunks: vec![keep.clone()],
            hash: None,
            sqlite: false,
            xattrs: vec![],
            sparse: false,
            wal: None,
        };
        r.save_snapshot(&Snapshot {
            id: "20260101T000000Z".into(),
            host: "h".into(),
            entries: vec![e],
            ..Default::default()
        })
        .unwrap();
        let (n, _) = r.gc().unwrap();
        assert_eq!(n, 1);
        assert!(r.has_chunk(&keep) && !r.has_chunk(&drop));
        assert_eq!(r.get_chunk(&keep).unwrap(), b"keep me");
        // a damaged packed record is found by the recent check and removed
        let (id, _) = (r.pack_ids().unwrap().pop().unwrap(), ());
        let p = r.pack_path(id);
        let mut raw = fs::read(&p).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 1;
        fs::write(&p, raw).unwrap();
        assert!(r.get_chunk(&keep).is_err());
        let (_, removed) = r.check_recent(std::time::Duration::from_secs(3600)).unwrap();
        assert_eq!(removed, vec![keep.clone()]);
        assert!(!r.has_chunk(&keep));
        // re-upload heals it
        put(&r, b"keep me");
        assert_eq!(r.get_chunk(&keep).unwrap(), b"keep me");
        r.remove_chunk(&keep).unwrap();
        assert!(!r.has_chunk(&keep));
    }

    #[test]
    fn keyed_chunk_ids_are_pinned() {
        // The format of repository version 2; scripts/test-integration.sh derives the same ids
        // with b3sum --derive-key / --keyed.
        let d = tempfile::tempdir().unwrap();
        let r = Repo::open(d.path(), std::array::from_fn(|i| i as u8)).unwrap();
        assert_eq!(
            r.chunk_ids().to_wire(),
            "673a69c06d46144ef6805a16a4eef01eca915e635d431c2c206e4f0a76b0feaa"
        );
        assert_eq!(
            r.chunk_ids().of(b"hi
"),
            "7bd8011c7cee6c5e7e6a3daa784b6f6f3980b7a7828b349877e37b4c88764c43"
        );
    }

    #[test]
    fn repository_format() {
        let d = tempfile::tempdir().unwrap();
        // new repositories use keyed ids and record it
        let r = Repo::open(&d.path().join("new"), [7u8; 32]).unwrap();
        assert_eq!(r.format(), Format::Keyed);
        assert_eq!(
            fs::read_to_string(d.path().join("new/format")).unwrap(),
            "2
"
        );
        assert_ne!(r.chunk_ids().of(b"x"), hash_hex(b"x"));
        // a repository from before (data, no format file) is plain and opened without writing
        let old = d.path().join("old");
        fs::create_dir_all(old.join("snapshots/h")).unwrap();
        let r = Repo::open(&old, [7u8; 32]).unwrap();
        assert_eq!(r.format(), Format::Plain);
        assert!(!old.join("format").exists());
        assert_eq!(r.chunk_ids(), ChunkIds::Plain);
        // while migrating both kinds of ids are accepted
        r.set_format(Format::Migrating).unwrap();
        let z = zstd::encode_all(&b"x"[..], 1).unwrap();
        r.put_chunk(&hash_hex(b"x"), &z).unwrap();
        r.put_chunk(&r.chunk_ids().of(b"x"), &z).unwrap();
        // ids go to agents as hex keys
        let ids = r.chunk_ids();
        assert_eq!(ChunkIds::from_wire(&ids.to_wire()).unwrap(), ids);
        assert_eq!(ChunkIds::from_wire("").unwrap(), ChunkIds::Plain);
        // unknown formats are refused, not misread
        fs::write(
            old.join("format"),
            "9
",
        )
        .unwrap();
        assert!(Repo::open(&old, [7u8; 32]).is_err());
    }

    #[test]
    #[cfg(unix)]
    fn new_key_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("keys/repo.key");
        let k = load_or_create_key(&p).unwrap();
        assert_eq!(fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(load_or_create_key(&p).unwrap(), k);
    }

    #[test]
    fn loose_small_chunks_are_repacked() {
        let (_d, r) = repo();
        // as written by 0.4.0: a small chunk as its own file
        let data = b"old small chunk".to_vec();
        let h = r.chunk_ids().of(&data);
        let sealed = r.seal(&zstd::encode_all(&data[..], 3).unwrap(), h.as_bytes()).unwrap();
        write_file(&r.chunk_path(&h), &sealed, true, 0o666).unwrap();
        assert_eq!(r.repack_loose().unwrap(), 1);
        assert!(!r.chunk_path(&h).exists());
        assert_eq!(r.get_chunk(&h).unwrap(), data);
    }

    #[test]
    fn snapshots_and_gc() {
        let (_d, r) = repo();
        let keep = b"keep".to_vec();
        let drop = b"drop".to_vec();
        for c in [&keep, &drop] {
            r.put_chunk(&r.chunk_ids().of(c), &zstd::encode_all(&c[..], 1).unwrap()).unwrap();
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
            chunks: vec![r.chunk_ids().of(c)],
            hash: Some(hash_hex(c)),
            sqlite: false,
            xattrs: vec![],
            sparse: false,
            wal: None,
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
        assert!(r.has_chunk(&r.chunk_ids().of(&keep)));
        assert!(!r.has_chunk(&r.chunk_ids().of(&drop)));
        let mut out = vec![];
        restore_file(&r, &s1.entries[0], &mut out).unwrap();
        assert_eq!(out, keep);
        assert!(r.load_snapshot("../x", "y").is_err());
    }
}
