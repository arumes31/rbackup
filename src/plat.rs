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

/// Open the regular file `p` and return what is known about the file that was opened. The name
/// may have been swapped since it was listed: a link is not followed (a user could have root
/// read any file as theirs) and a FIFO is not waited for.
pub fn open_regular(p: &Path) -> io::Result<(File, Metadata)> {
    #[cfg(target_os = "linux")]
    let f = {
        use std::os::fd::{AsRawFd, FromRawFd};
        let c = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(p.as_os_str()))?;
        // O_PATH takes hold of the name without opening a FIFO or device behind it (O_NONBLOCK
        // would do for a FIFO, but fails on files under a lease, e.g. those Samba has open).
        // Not OpenOptions: it drops the flag on musl, where O_ACCMODE includes O_PATH.
        // SAFETY: a valid C string; the descriptor is new and owned by the File alone.
        let at = unsafe {
            match libc::open(c.as_ptr(), libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC) {
                -1 => return Err(io::Error::last_os_error()),
                fd => File::from_raw_fd(fd),
            }
        };
        if !at.metadata()?.is_file() {
            return Err(io::Error::other("no longer a regular file"));
        }
        // callers skip a file that is "not found" as vanished: a missing /proc must not look like that
        File::open(format!("/proc/self/fd/{}", at.as_raw_fd())).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound if !Path::new("/proc/self/fd").exists() => io::Error::other("cannot read files without /proc"),
            _ => e,
        })?
    };
    #[cfg(all(unix, not(target_os = "linux")))]
    let f = {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(p)?
    };
    #[cfg(windows)]
    let f = File::open(p)?;
    let m = f.metadata()?;
    if !m.is_file() {
        return Err(io::Error::other("no longer a regular file"));
    }
    Ok((f, m))
}

/// Where the open file or folder `f` really is, without links (Linux; elsewhere the path `p`
/// it was opened by).
pub fn real_path(f: &File, p: &Path) -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let _ = p;
        fs::read_link(format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(f)))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = f;
        Ok(p.to_path_buf())
    }
}

/// Open the folder `p` itself, not a link's target. Windows: None (a folder's metadata is set by
/// name there).
#[cfg(unix)]
pub fn open_dir(p: &Path) -> io::Result<Option<File>> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(p)
        .map(Some)
}

#[cfg(windows)]
pub fn open_dir(_: &Path) -> io::Result<Option<File>> {
    Ok(None)
}

/// Set the modification time (ns since the epoch); also on read-only files and directories.
pub fn set_mtime(p: &Path, ns: i64) -> io::Result<()> {
    #[cfg(unix)]
    let f = File::open(p)?;
    // FILE_WRITE_ATTRIBUTES is enough to set times and is allowed on read-only files;
    // FILE_FLAG_BACKUP_SEMANTICS opens directories too.
    #[cfg(windows)]
    let f = {
        use std::os::windows::fs::OpenOptionsExt;
        OpenOptions::new().access_mode(0x100).custom_flags(0x0200_0000).open(p)?
    };
    set_file_mtime(&f, ns)
}

pub fn set_file_mtime(f: &File, ns: i64) -> io::Result<()> {
    f.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(ns.max(0) as u64))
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

/// Apply mode bits through an already opened file, not by resolving its name again.
#[cfg(unix)]
pub fn set_file_mode(f: &File, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    f.set_permissions(fs::Permissions::from_mode(mode))
}

#[cfg(windows)]
pub fn set_file_mode(f: &File, mode: u32) -> io::Result<()> {
    let mut perm = f.metadata()?.permissions();
    perm.set_readonly(mode & 0o222 == 0);
    f.set_permissions(perm)
}

/// A new folder only this user can enter; fails when the name is taken. Windows: inherited ACLs.
pub fn create_private_dir(p: &Path) -> io::Result<()> {
    #[cfg_attr(windows, allow(unused_mut))]
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(p)
}

/// The filesystem a file is on (Windows: always 0).
#[cfg(unix)]
pub fn device(m: &Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::dev(m)
}

#[cfg(windows)]
pub fn device(_: &Metadata) -> u64 {
    0
}

/// Uid this process works as (Windows: 0, like the owner in `unix_meta`).
#[cfg(unix)]
pub fn euid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

#[cfg(windows)]
pub fn euid() -> u32 {
    0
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

#[cfg(unix)]
pub fn set_file_owner(f: &File, uid: u32, gid: u32) -> io::Result<()> {
    std::os::unix::fs::fchown(f, Some(uid), Some(gid))
}

#[cfg(windows)]
pub fn set_file_owner(_: &File, _: u32, _: u32) -> io::Result<()> {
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
