//! Filesystem helpers for the agent: extended attributes, sparse restores, mount points and
//! filesystem snapshots (btrfs, ZFS, LVM) for crash-consistent reads.

use anyhow::{Context, Result, bail};
use std::ffi::CString;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

fn cpath(p: &Path) -> Result<CString> {
    Ok(CString::new(p.as_os_str().as_bytes())?)
}

/// Extended attributes of a path (not following symlinks) as (name, hex value), sorted.
/// Covers POSIX ACLs (system.posix_acl_*), file capabilities and SELinux labels.
pub fn read_xattrs(p: &Path) -> Vec<(String, String)> {
    let Ok(c) = cpath(p) else { return vec![] };
    // SAFETY: valid C string; a NULL buffer asks for the needed size.
    let n = unsafe { libc::llistxattr(c.as_ptr(), std::ptr::null_mut(), 0) };
    if n <= 0 {
        return vec![];
    }
    let mut names = vec![0u8; n as usize];
    // SAFETY: buffer of the size reported above.
    let n = unsafe { libc::llistxattr(c.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    if n <= 0 {
        return vec![];
    }
    names.truncate(n as usize);
    let mut out = vec![];
    for name in names.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let Ok(cn) = CString::new(name) else { continue };
        // SAFETY: valid C strings; size query first, then a buffer of that size.
        let len = unsafe { libc::lgetxattr(c.as_ptr(), cn.as_ptr(), std::ptr::null_mut(), 0) };
        if len < 0 {
            continue;
        }
        let mut val = vec![0u8; len as usize];
        let len = unsafe { libc::lgetxattr(c.as_ptr(), cn.as_ptr(), val.as_mut_ptr().cast(), val.len()) };
        if len < 0 {
            continue;
        }
        val.truncate(len as usize);
        out.push((String::from_utf8_lossy(name).into_owned(), hex::encode(val)));
    }
    out.sort();
    out
}

/// Set extended attributes (after chown, which clears file capabilities). Returns how many
/// failed (e.g. SELinux labels on a host without SELinux).
pub fn write_xattrs(p: &Path, attrs: &[(String, String)]) -> usize {
    let Ok(c) = cpath(p) else { return attrs.len() };
    let mut failed = 0;
    for (name, val) in attrs {
        let (Ok(cn), Ok(v)) = (CString::new(name.as_bytes()), hex::decode(val)) else {
            failed += 1;
            continue;
        };
        // SAFETY: valid C strings and a value buffer of the given length.
        if unsafe { libc::lsetxattr(c.as_ptr(), cn.as_ptr(), v.as_ptr().cast(), v.len(), 0) } != 0 {
            failed += 1;
        }
    }
    failed
}

/// Remove one extended attribute (ignored when it is not set).
pub fn remove_xattr(p: &Path, name: &str) {
    if let (Ok(c), Ok(n)) = (cpath(p), CString::new(name)) {
        // SAFETY: valid C strings.
        unsafe { libc::lremovexattr(c.as_ptr(), n.as_ptr()) };
    }
}

/// Writes a file, leaving holes for runs of zero blocks (files that were sparse when backed up).
pub struct SparseWriter {
    f: fs::File,
    len: u64,
}

const BLOCK: usize = 4096;

impl SparseWriter {
    pub fn new(f: fs::File) -> SparseWriter {
        SparseWriter { f, len: 0 }
    }
    /// Set the final size (a trailing hole is not written) and return the file.
    pub fn finish(self) -> std::io::Result<fs::File> {
        self.f.set_len(self.len)?;
        Ok(self.f)
    }
}

impl Write for SparseWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        for part in buf.chunks(BLOCK) {
            if part.iter().all(|b| *b == 0) {
                self.f.seek(SeekFrom::Current(part.len() as i64))?;
            } else {
                self.f.write_all(part)?;
            }
            self.len += part.len() as u64;
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.f.flush()
    }
}

/// A mounted filesystem from /proc/self/mounts.
#[derive(Clone, Debug, PartialEq)]
pub struct Mount {
    pub device: String,
    pub point: String,
    pub fstype: String,
}

pub const REAL_FS: &[&str] = &["ext2", "ext3", "ext4", "xfs", "btrfs", "vfat", "zfs", "f2fs", "jfs", "reiserfs"];

pub fn mounts() -> Vec<Mount> {
    parse_mounts(&fs::read_to_string("/proc/self/mounts").unwrap_or_default())
}

pub fn parse_mounts(s: &str) -> Vec<Mount> {
    s.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() >= 3).then(|| Mount {
                device: f[0].replace("\\040", " "),
                point: f[1].replace("\\040", " "),
                fstype: f[2].to_string(),
            })
        })
        .collect()
}

fn under(p: &str, dir: &str) -> bool {
    dir == "/" || p == dir || (p.starts_with(dir) && p.as_bytes().get(dir.len()) == Some(&b'/'))
}

/// The (last mounted) filesystem that contains `p`.
pub fn mount_of<'a>(ms: &'a [Mount], p: &str) -> Option<&'a Mount> {
    ms.iter().filter(|m| under(p, &m.point)).max_by_key(|m| m.point.len())
}

/// Roots to walk for one include when each filesystem is walked on its own: the include,
/// plus real filesystems mounted below it (unless excluded), deepest first so a mount
/// point gets the metadata of the mounted filesystem.
pub fn segments(ms: &[Mount], include: &str, excluded: impl Fn(&str) -> bool) -> Vec<String> {
    let inc = if include.len() > 1 {
        include.trim_end_matches('/')
    } else {
        include
    };
    let mut v: Vec<String> = ms
        .iter()
        .filter(|m| REAL_FS.contains(&m.fstype.as_str()) && m.point != inc && under(&m.point, inc) && !excluded(&m.point))
        .map(|m| m.point.clone())
        .collect();
    v.sort();
    v.dedup();
    v.sort_by_key(|p| std::cmp::Reverse(p.len()));
    v.push(inc.to_string());
    v
}

/// Map a path read below `walk_root` back to the path it has on the live system.
pub fn logical(walk_root: &Path, logical_root: &str, p: &Path) -> String {
    match p.strip_prefix(walk_root) {
        Ok(rel) if rel.as_os_str().is_empty() => logical_root.to_string(),
        Ok(rel) => format!("{}/{}", logical_root.trim_end_matches('/'), rel.to_string_lossy()),
        Err(_) => p.to_string_lossy().into_owned(),
    }
}

/// A read-only snapshot of one filesystem; removed on drop.
pub struct FsSnapshot {
    /// where the mount point's content appears
    pub root: PathBuf,
    pub mount_point: String,
    pub kind: &'static str,
    cleanup: Vec<Vec<String>>,
}

impl Drop for FsSnapshot {
    fn drop(&mut self) {
        for cmd in &self.cleanup {
            let args: Vec<&str> = cmd.iter().map(String::as_str).collect();
            if let Err(e) = super::db::run(&args) {
                eprintln!("snapshot cleanup ({}): {e:#}", args.join(" "));
            }
        }
    }
}

fn run(args: &[&str]) -> Result<String> {
    super::db::run(args)
}

/// Snapshot the filesystem mounted at `m`, if its type supports it here. Ok(None) means
/// no snapshot is possible (read live instead).
pub fn snapshot(m: &Mount, tag: &str, tmpdir: &Path) -> Result<Option<FsSnapshot>> {
    match m.fstype.as_str() {
        "btrfs" if super::db::have("btrfs") => {
            let snap = format!("{}/.rbackup-snap-{tag}", m.point.trim_end_matches('/'));
            run(&["btrfs", "subvolume", "snapshot", "-r", &m.point, &snap])?;
            Ok(Some(FsSnapshot {
                root: PathBuf::from(&snap),
                mount_point: m.point.clone(),
                kind: "btrfs",
                cleanup: vec![vec!["btrfs".into(), "subvolume".into(), "delete".into(), snap]],
            }))
        }
        "zfs" if super::db::have("zfs") => {
            let name = format!("{}@rbackup-{tag}", m.device);
            run(&["zfs", "snapshot", &name])?;
            Ok(Some(FsSnapshot {
                root: PathBuf::from(format!("{}/.zfs/snapshot/rbackup-{tag}", m.point.trim_end_matches('/'))),
                mount_point: m.point.clone(),
                kind: "zfs",
                cleanup: vec![vec!["zfs".into(), "destroy".into(), name]],
            }))
        }
        "ext4" | "ext3" | "ext2" | "xfs" if m.device.starts_with("/dev/") && super::db::have("lvcreate") => lvm_snapshot(m, tag, tmpdir),
        _ => Ok(None),
    }
}

/// Root of the filesystem that is mounted at `point` ("/" unless it is a bind mount of a
/// subdirectory), from /proc/self/mountinfo.
fn mount_root(point: &str) -> Option<String> {
    fs::read_to_string("/proc/self/mountinfo").ok()?.lines().rev().find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        (f.len() > 4 && f[4].replace("\\040", " ") == point).then(|| f[3].replace("\\040", " "))
    })
}

/// Remove snapshots an agent killed mid-backup left behind (they pin old data blocks).
pub fn cleanup_stale(ms: &[Mount]) -> Vec<String> {
    let mut log = vec![];
    for m in ms.iter().filter(|m| m.fstype == "btrfs") {
        let Ok(rd) = fs::read_dir(&m.point) else { continue };
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with(".rbackup-snap-") {
                let p = e.path().to_string_lossy().into_owned();
                if run(&["btrfs", "subvolume", "delete", &p]).is_ok() {
                    log.push(format!("removed leftover snapshot {p}"));
                }
            }
        }
    }
    if super::db::have("zfs")
        && let Ok(out) = run(&["zfs", "list", "-H", "-t", "snapshot", "-o", "name"])
    {
        for name in out.lines().filter(|n| n.contains("@rbackup-")) {
            if run(&["zfs", "destroy", name]).is_ok() {
                log.push(format!("removed leftover snapshot {name}"));
            }
        }
    }
    if super::db::have("lvs")
        && let Ok(out) = run(&["lvs", "--noheadings", "-o", "vg_name,lv_name"])
    {
        for l in out.lines() {
            if let [vg, lv] = l.split_whitespace().collect::<Vec<_>>()[..]
                && lv.starts_with("rbackup-")
            {
                let dev = format!("/dev/{vg}/{lv}");
                if let Some(mp) = ms.iter().find(|m| m.device == dev || m.device.ends_with(&format!("{vg}-{lv}"))) {
                    let _ = run(&["umount", &mp.point]);
                }
                if run(&["lvremove", "-f", &format!("{vg}/{lv}")]).is_ok() {
                    log.push(format!("removed leftover snapshot {vg}/{lv}"));
                }
            }
        }
    }
    log
}

fn lvm_snapshot(m: &Mount, tag: &str, tmpdir: &Path) -> Result<Option<FsSnapshot>> {
    // A bind mount of a subdirectory: a volume snapshot would expose the whole volume.
    if mount_root(&m.point).is_some_and(|r| r != "/") {
        return Ok(None);
    }
    // Not a logical volume (plain partition): no snapshot.
    let Ok(info) = run(&[
        "lvs",
        "--noheadings",
        "--nosuffix",
        "--units",
        "b",
        "-o",
        "vg_name,lv_name,lv_size",
        &m.device,
    ]) else {
        return Ok(None);
    };
    let f: Vec<&str> = info.split_whitespace().collect();
    let [vg, lv, size] = f[..] else { return Ok(None) };
    let free: u64 = run(&["vgs", "--noheadings", "--nosuffix", "--units", "b", "-o", "vg_free", vg])?
        .trim()
        .parse()
        .context("vg_free")?;
    // Copy-on-write space for changes during the backup: 10% of the volume, at least 1 GiB.
    let want = (size.parse::<u64>().unwrap_or(0) / 10).max(1 << 30);
    if free < want {
        bail!(
            "volume group {vg} has {} MiB free, the snapshot needs {} MiB",
            free >> 20,
            want >> 20
        );
    }
    let name = format!("rbackup-{tag}");
    run(&[
        "lvcreate",
        "-q",
        "-s",
        "-n",
        &name,
        "-L",
        &format!("{want}b"),
        &format!("{vg}/{lv}"),
    ])?;
    let mut s = FsSnapshot {
        root: tmpdir.join(format!("lvm-{tag}")),
        mount_point: m.point.clone(),
        kind: "lvm",
        cleanup: vec![vec!["lvremove".into(), "-f".into(), format!("{vg}/{name}")]],
    };
    fs::create_dir_all(&s.root)?;
    let opts = if m.fstype == "xfs" { "ro,nouuid" } else { "ro" };
    run(&["mount", "-o", opts, &format!("/dev/{vg}/{name}"), &s.root.to_string_lossy()])?;
    s.cleanup.insert(0, vec!["umount".into(), s.root.to_string_lossy().into_owned()]);
    Ok(Some(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTS: &str = "/dev/sda1 / ext4 rw 0 0
proc /proc proc rw 0 0
/dev/sdb1 /srv xfs rw 0 0
/dev/sdc1 /srv/data btrfs rw 0 0
tank/home /home zfs rw 0 0
tmpfs /srv/tmp tmpfs rw 0 0
/dev/sdd1 /mnt/usb\\040disk ext4 rw 0 0";

    #[test]
    fn mount_points() {
        let ms = parse_mounts(MOUNTS);
        assert_eq!(mount_of(&ms, "/srv/data/x").unwrap().point, "/srv/data");
        assert_eq!(mount_of(&ms, "/srv/database").unwrap().point, "/srv");
        assert_eq!(mount_of(&ms, "/etc").unwrap().point, "/");
        assert_eq!(ms.last().unwrap().point, "/mnt/usb disk");
        let segs = segments(&ms, "/", |p| p.starts_with("/mnt"));
        assert_eq!(segs, ["/srv/data", "/home", "/srv", "/"]);
        assert_eq!(segments(&ms, "/srv/", |_| false), ["/srv/data", "/srv"]);
        assert_eq!(segments(&ms, "/etc", |_| false), ["/etc"]);
    }

    #[test]
    fn logical_paths() {
        let root = Path::new("/srv/data/.rbackup-snap-7");
        assert_eq!(logical(root, "/srv/data", root), "/srv/data");
        assert_eq!(logical(root, "/srv/data", &root.join("a/b")), "/srv/data/a/b");
        assert_eq!(logical(Path::new("/x/s"), "/", Path::new("/x/s/etc")), "/etc");
    }

    #[test]
    fn sparse_writer_keeps_content() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s");
        let mut data = vec![0u8; 3 * BLOCK];
        data.extend_from_slice(b"middle");
        data.extend(vec![0u8; 5 * BLOCK + 17]);
        let mut w = SparseWriter::new(fs::File::create(&p).unwrap());
        for part in data.chunks(1000) {
            w.write_all(part).unwrap();
        }
        w.finish().unwrap();
        assert_eq!(fs::read(&p).unwrap(), data);
    }

    #[test]
    fn xattrs_round_trip() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("f");
        fs::write(&p, b"x").unwrap();
        let attrs = vec![("user.rbackup".to_string(), hex::encode(b"v1\0bin"))];
        if write_xattrs(&p, &attrs) > 0 {
            return; // filesystem without user xattrs (e.g. some overlay setups)
        }
        assert_eq!(read_xattrs(&p), attrs);
    }
}
