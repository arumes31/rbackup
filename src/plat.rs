//! The few file system calls that differ between Unix and Windows, and how Windows paths map
//! to the `/`-rooted paths restore points use: `C:\Users\x` is `/C:/Users/x`.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

#[cfg(unix)]
pub use std::os::unix::fs::symlink;
#[cfg(windows)]
pub use std::os::windows::fs::symlink_file as symlink;

#[cfg(unix)]
fn nanos(secs: i64, ns: i64) -> i64 {
    secs.saturating_mul(1_000_000_000).saturating_add(ns)
}

/// Modification time in ns since the epoch.
#[cfg(unix)]
pub fn mtime(m: &Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    nanos(m.mtime(), m.mtime_nsec())
}

#[cfg(windows)]
pub fn mtime(m: &Metadata) -> i64 {
    match m.modified().map(|t| t.duration_since(std::time::UNIX_EPOCH)) {
        Ok(Ok(d)) => d.as_nanos().min(i64::MAX as u128) as i64,
        Ok(Err(e)) => -(e.duration().as_nanos().min(i64::MAX as u128) as i64),
        Err(_) => 0,
    }
}

/// Inode change time; Windows has none in std, so a change there means a new mtime.
#[cfg(unix)]
pub fn ctime(m: &Metadata) -> i64 {
    use std::os::unix::fs::MetadataExt;
    nanos(m.ctime(), m.ctime_nsec())
}

#[cfg(windows)]
pub fn ctime(m: &Metadata) -> i64 {
    mtime(m)
}

/// (mode, uid, gid, inode). Windows: a mode from the read-only flag, no owner, no inode.
#[cfg(unix)]
pub fn unix_meta(m: &Metadata) -> (u32, u32, u32, u64) {
    use std::os::unix::fs::MetadataExt;
    (m.mode() & 0o7777, m.uid(), m.gid(), m.ino())
}

#[cfg(windows)]
pub fn unix_meta(m: &Metadata) -> (u32, u32, u32, u64) {
    let mode = if m.is_dir() {
        0o755
    } else if m.permissions().readonly() {
        0o444
    } else {
        0o644
    };
    (mode, 0, 0, 0)
}

/// Fewer blocks allocated than the length: holes worth keeping on restore.
#[cfg(unix)]
pub fn sparse(m: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    m.blocks().saturating_mul(512) < m.len()
}

#[cfg(windows)]
pub fn sparse(_: &Metadata) -> bool {
    false
}

#[cfg(unix)]
pub fn read_exact_at(f: &File, buf: &mut [u8], off: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(f, buf, off)
}

#[cfg(windows)]
pub fn read_exact_at(f: &File, mut buf: &mut [u8], mut off: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match f.seek_read(buf, off)? {
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            n => {
                buf = &mut buf[n..];
                off += n as u64;
            }
        }
    }
    Ok(())
}

/// Set the modification time (ns since the epoch); also on read-only files and directories.
pub fn set_mtime(p: &Path, ns: i64) -> io::Result<()> {
    let t = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(ns.max(0) as u64);
    #[cfg(unix)]
    let f = File::open(p)?;
    // FILE_WRITE_ATTRIBUTES is enough to set times and is allowed on read-only files;
    // FILE_FLAG_BACKUP_SEMANTICS opens directories too.
    #[cfg(windows)]
    let f = {
        use std::os::windows::fs::OpenOptionsExt;
        OpenOptions::new().access_mode(0x100).custom_flags(0x0200_0000).open(p)?
    };
    f.set_modified(t)
}

/// A recorded mtime as this platform's filesystems keep it (Windows: 100 ns steps).
pub fn kept_mtime(ns: i64) -> i64 {
    if cfg!(windows) { ns - ns.rem_euclid(100) } else { ns }
}

/// This machine's name (/etc/hostname, else the hostname command: Windows, macOS, FreeBSD).
pub fn hostname() -> String {
    let n = fs::read_to_string("/etc/hostname").unwrap_or_default().trim().to_string();
    if !n.is_empty() {
        return n;
    }
    std::process::Command::new("hostname")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Permission bits; Windows only knows read-only.
#[cfg(unix)]
pub fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(p, fs::Permissions::from_mode(mode))
}

#[cfg(windows)]
pub fn set_mode(p: &Path, mode: u32) -> io::Result<()> {
    let mut perm = fs::metadata(p)?.permissions();
    perm.set_readonly(mode & 0o222 == 0);
    fs::set_permissions(p, perm)
}

/// Mode a new file gets by default (0666 less the process umask, read from /proc on Linux;
/// 0644 where it cannot be read).
#[cfg(unix)]
pub fn default_file_mode() -> u32 {
    let umask = fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find_map(|l| l.strip_prefix("Umask:").map(|v| v.trim().to_string())))
        .and_then(|v| u32::from_str_radix(&v, 8).ok())
        .unwrap_or(0o022);
    0o666 & !umask
}

#[cfg(windows)]
pub fn default_file_mode() -> u32 {
    0o644
}

/// Creation mode of a new file (before the umask); Windows: inherited ACLs instead.
#[cfg(unix)]
pub fn create_mode(o: &mut OpenOptions, mode: u32) -> &mut OpenOptions {
    std::os::unix::fs::OpenOptionsExt::mode(o, mode)
}

#[cfg(windows)]
pub fn create_mode(o: &mut OpenOptions, _: u32) -> &mut OpenOptions {
    o
}

#[cfg(unix)]
pub fn lchown(p: &Path, uid: u32, gid: u32) -> io::Result<()> {
    std::os::unix::fs::lchown(p, Some(uid), Some(gid))
}

#[cfg(windows)]
pub fn lchown(_: &Path, _: u32, _: u32) -> io::Result<()> {
    Ok(())
}

/// (free, total) bytes of the filesystem holding `p`.
#[cfg(unix)]
pub fn disk_space(p: &Path) -> (u64, u64) {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else {
        return (0, 0);
    };
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: valid NUL-terminated path and a zeroed out-struct.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return (0, 0);
    }
    (s.f_bavail as u64 * s.f_frsize as u64, s.f_blocks as u64 * s.f_frsize as u64)
}

// shortcut: the agent reports no disk space on Windows; GetDiskFreeSpaceExW if the UI needs it.
#[cfg(windows)]
pub fn disk_space(_: &Path) -> (u64, u64) {
    (0, 0)
}

/// Replace the running binary with `new`, keeping the old one as `old`.
pub fn replace_exe(new: &Path, exe: &Path, old: &Path) -> io::Result<()> {
    // Windows cannot overwrite a running executable but can rename it.
    #[cfg(windows)]
    {
        let _ = fs::remove_file(old);
        fs::rename(exe, old)?;
    }
    #[cfg(unix)]
    fs::copy(exe, old)?;
    fs::rename(new, exe)
}

/// `C:\Users\x` or `C:/Users/x` as a restore point path (`/C:/Users/x`); others unchanged.
pub fn to_logical(p: &str) -> String {
    match p.as_bytes() {
        [d, b':', rest @ ..] if d.is_ascii_alphabetic() && matches!(rest.first(), None | Some(b'\\' | b'/')) => {
            format!("/{}", p.replace('\\', "/"))
        }
        _ => p.to_string(),
    }
}

/// The path a restore point path has on this machine.
pub fn native(logical: &str) -> PathBuf {
    #[cfg(windows)]
    if let [b'/', d, b':', ..] = logical.as_bytes()
        && d.is_ascii_alphabetic()
    {
        return PathBuf::from(logical[1..].replace('/', "\\"));
    }
    PathBuf::from(logical)
}

/// A relative path of this machine with `/` separators.
pub fn slashes(rel: &Path) -> String {
    let s = rel.to_string_lossy();
    if cfg!(windows) { s.replace('\\', "/") } else { s.into_owned() }
}

/// `root` joined with a `/`-separated relative path one component at a time (Windows does not
/// normalize `/` below a verbatim root such as a shadow copy's device path).
pub fn join(root: &Path, rel: &str) -> PathBuf {
    rel.split('/').filter(|c| !c.is_empty()).fold(root.to_path_buf(), |p, c| p.join(c))
}

/// A restore point path on a Windows drive (`/C:` or below).
pub fn drive(logical: &str) -> bool {
    matches!(logical.as_bytes(), [b'/', d, b':', rest @ ..] if d.is_ascii_alphabetic() && matches!(rest.first(), None | Some(b'/')))
}

/// A restore point path below a restore target: without the leading `/` and the drive's colon
/// (`/C:/Users/x` → `C/Users/x`), so Windows restore points also restore into a directory.
pub fn relative(p: &str) -> String {
    let rel = p.trim_start_matches('/');
    match rel.as_bytes() {
        [d, b':', rest @ ..] if d.is_ascii_alphabetic() && matches!(rest.first(), None | Some(b'/')) => {
            format!("{}{}", &rel[..1], &rel[2..])
        }
        _ => rel.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths_map_to_restore_point_paths() {
        assert_eq!(to_logical(r"C:\Users\x"), "/C:/Users/x");
        assert_eq!(to_logical("d:/data"), "/d:/data");
        assert_eq!(to_logical("C:"), "/C:");
        assert_eq!(to_logical("/etc"), "/etc");
        assert_eq!(to_logical("Cx:/y"), "Cx:/y");
        assert_eq!(relative("/C:/Users/x"), "C/Users/x");
        assert_eq!(relative("/C:"), "C");
        assert_eq!(relative("/etc/a:b"), "etc/a:b");
        assert_eq!(relative("/a:b/c"), "a:b/c");
        assert!(drive("/C:") && drive("/c:/x") && !drive("/etc") && !drive("/C:x"));
    }
}
