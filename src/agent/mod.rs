//! rbackup agent: runs as root on each backed-up host, dials out to the server and
//! executes the closed set of commands in `proto::Command`.

pub mod db;
mod fsx;
mod upload;

use crate::proto::{Command, DbInfo, Enroll, EnrollReply, Finish, Health, Progress, ProgressReply};
use crate::repo::{Entry, Snapshot, hash_hex};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use upload::Uploader;

pub const CONFIG: &str = "/etc/rbackup/agent.json";
/// Agent state (update probation, later caches). Excluded from backups.
pub const STATE_DIR: &str = "/var/lib/rbackup";

#[derive(Serialize, Deserialize)]
pub struct Config {
    pub server: String,
    pub key: String,
    /// Server public key (hex) for agent binary signatures, pinned at enrollment or first update.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sign_key: String,
}

fn load_config() -> Result<Config> {
    Ok(serde_json::from_slice(
        &fs::read(CONFIG).context("agent not enrolled (run `rbackup enroll`)")?,
    )?)
}

/// Write the config through a temp file and rename: a crash never leaves a half-written key.
fn save_config(cfg: &Config) -> Result<()> {
    fs::create_dir_all("/etc/rbackup")?;
    let tmp = format!("{CONFIG}.tmp");
    {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&serde_json::to_vec_pretty(cfg)?)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, CONFIG)?;
    Ok(())
}

/// Cheap to clone (upload workers get their own copy); clones share the key.
#[derive(Clone)]
pub struct Client {
    base: String,
    key: std::sync::Arc<std::sync::Mutex<String>>,
    http: ureq::Agent,
}

impl Client {
    pub fn new(base: &str, key: &str) -> Client {
        let http = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(600)))
            .build()
            .new_agent();
        Client {
            base: base.trim_end_matches('/').to_string(),
            key: std::sync::Arc::new(std::sync::Mutex::new(key.to_string())),
            http,
        }
    }

    fn auth(&self) -> String {
        format!("Bearer {}", self.key.lock().unwrap_or_else(|p| p.into_inner()))
    }

    fn set_key(&self, key: &str) {
        *self.key.lock().unwrap_or_else(|p| p.into_inner()) = key.to_string();
    }

    fn read(mut r: ureq::http::Response<ureq::Body>) -> Result<Vec<u8>> {
        let mut v = vec![];
        r.body_mut().as_reader().read_to_end(&mut v)?;
        Ok(v)
    }

    /// Retry transient failures (server restart, network blip, 5xx such as the 503 during
    /// maintenance) for about five minutes; client errors (4xx) fail at once.
    fn retry<T>(&self, what: &str, mut f: impl FnMut() -> std::result::Result<T, ureq::Error>) -> Result<T> {
        let mut delay = Duration::from_secs(2);
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            match f() {
                Ok(v) => return Ok(v),
                Err(ureq::Error::StatusCode(code)) if code < 500 => bail!("{what}: HTTP {code}"),
                Err(e) if Instant::now() < deadline => {
                    eprintln!("{what}: {e}, retrying in {}s", delay.as_secs());
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(Duration::from_secs(30));
                }
                Err(e) => bail!("{what}: {e}"),
            }
        }
    }

    pub fn get(&self, path: &str) -> Result<Vec<u8>> {
        let url = format!("{}{}", self.base, path);
        self.retry(&format!("GET {path}"), || {
            let mut r = self.http.get(&url).header("Authorization", self.auth()).call()?;
            let mut v = vec![];
            r.body_mut().as_reader().read_to_end(&mut v)?;
            Ok(v)
        })
    }

    /// GET returning the status too (204 has a meaning for some endpoints).
    pub fn get_status(&self, path: &str) -> Result<(u16, Vec<u8>)> {
        let url = format!("{}{}", self.base, path);
        self.retry(&format!("GET {path}"), || {
            let mut r = self.http.get(&url).header("Authorization", self.auth()).call()?;
            let status = r.status().as_u16();
            let mut v = vec![];
            r.body_mut().as_reader().read_to_end(&mut v)?;
            Ok((status, v))
        })
    }

    pub fn post_json<T: Serialize, R: DeserializeOwned>(&self, path: &str, body: &T) -> Result<R> {
        let url = format!("{}{}", self.base, path);
        let payload = serde_json::to_vec(body)?;
        let v = self.retry(&format!("POST {path}"), || {
            let mut r = self
                .http
                .post(&url)
                .header("Authorization", self.auth())
                .header("Content-Type", "application/json")
                .send(&payload[..])?;
            let mut v = vec![];
            r.body_mut().as_reader().read_to_end(&mut v)?;
            Ok(v)
        })?;
        Ok(serde_json::from_slice(if v.is_empty() { b"null" } else { &v })?)
    }

    pub fn send_bytes(&self, method: &str, path: &str, body: &[u8]) -> Result<()> {
        let url = format!("{}{}", self.base, path);
        self.retry(&format!("{method} {path}"), || {
            let req = if method == "PUT" {
                self.http.put(&url)
            } else {
                self.http.post(&url)
            };
            req.header("Authorization", self.auth()).send(body)?;
            Ok(())
        })
    }

    fn poll(&self, start: bool, probation: bool) -> Result<Option<Command>> {
        let r = self
            .http
            .get(format!("{}/api/agent/poll", self.base))
            .query("version", env!("CARGO_PKG_VERSION"))
            .query("health", serde_json::to_string(&health())?)
            .query("start", start.to_string())
            .query("probation", probation.to_string())
            .header("Authorization", self.auth())
            .call()?;
        if r.status() == 204 {
            return Ok(None);
        }
        Ok(Some(serde_json::from_slice(&Self::read(r)?)?))
    }
}

pub fn enroll(server: &str, token: &str) -> Result<()> {
    let hostname = fs::read_to_string("/etc/hostname").unwrap_or_default().trim().to_string();
    let c = Client::new(server, "");
    let r: EnrollReply = c.post_json(
        "/api/agent/enroll",
        &Enroll {
            token: token.into(),
            hostname,
        },
    )?;
    save_config(&Config {
        server: server.into(),
        key: r.key,
        sign_key: r.sign_key,
    })?;
    println!("enrolled as {}", r.host);
    Ok(())
}

/// Facts about this host for the UI (all cheap: /proc and one statvfs).
fn health() -> Health {
    let read = |p: &str| fs::read_to_string(p).unwrap_or_default();
    let (disk_free, disk_total) = crate::server::disk_space(Path::new("/"));
    let mut h = Health {
        t: crate::clock::now(),
        disk_free,
        disk_total,
        kernel: read("/proc/sys/kernel/osrelease").trim().to_string(),
        arch: std::env::consts::ARCH.to_string(),
        ..Default::default()
    };
    for (i, v) in read("/proc/loadavg").split_whitespace().take(3).enumerate() {
        h.load[i] = v.parse().unwrap_or(0.0);
    }
    h.uptime = read("/proc/uptime")
        .split('.')
        .next()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0);
    for l in read("/proc/meminfo").lines() {
        let kib = || l.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) * 1024;
        if l.starts_with("MemTotal:") {
            h.mem_total = kib();
        } else if l.starts_with("MemAvailable:") {
            h.mem_avail = kib();
        }
    }
    h.os = read("/etc/os-release")
        .lines()
        .find_map(|l| l.strip_prefix("PRETTY_NAME="))
        .map(|v| v.trim_matches('"').to_string())
        .unwrap_or_default();
    h
}

/// Backups should not slow down the services on the host: lowest CPU and idle I/O priority,
/// inherited by every thread and child process (systemd sets the same; OpenRC does not).
fn lower_priority() {
    // SAFETY: plain syscalls on the calling process; failures only leave the default priority.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS as _, 0, 10);
        // ioprio_set(IOPRIO_WHO_PROCESS, self, IOPRIO_CLASS_BE << 13 | 7): lowest best-effort.
        // Not "idle": on a busy disk that could starve the walk while services are stopped.
        libc::syscall(libc::SYS_ioprio_set, 1, 0, (2 << 13) | 7);
    }
}

/// `rbackup check`: what a new binary must manage before it replaces the running agent:
/// read the config and authenticate one poll.
pub fn check() -> Result<()> {
    let cfg = load_config()?;
    Client::new(&cfg.server, &cfg.key).poll(false, true)?;
    println!("ok");
    Ok(())
}

pub fn run_agent() -> Result<()> {
    let exe = std::env::current_exe()?;
    update_probation(&exe);
    lower_priority();
    let cfg = load_config()?;
    let c = Client::new(&cfg.server, &cfg.key);
    eprintln!("rbackup agent {} -> {}", env!("CARGO_PKG_VERSION"), cfg.server);
    let mut start = true;
    loop {
        let polled = c.poll(start, false);
        if polled.is_ok() {
            if start {
                confirm_update(&exe);
            }
            start = false;
        }
        match polled {
            Ok(Some(cmd)) => {
                let job = cmd.job();
                eprintln!("job {job}: {}", describe(&cmd));
                let mut rep = Reporter::new(&c, job);
                let res = execute(&c, &cmd, &mut rep);
                let fin = match res {
                    Ok(result) => Finish {
                        ok: true,
                        error: String::new(),
                        result,
                    },
                    Err(e) => {
                        eprintln!("job {job} failed: {e:#}");
                        Finish {
                            ok: false,
                            error: format!("{e:#}"),
                            result: serde_json::Value::Null,
                        }
                    }
                };
                rep.flush();
                if let Err(e) = c.post_json::<_, serde_json::Value>(&format!("/api/agent/job/{job}/finish"), &fin) {
                    eprintln!("report finish: {e:#}");
                }
                if matches!(cmd, Command::Update { .. }) && fin.ok {
                    eprintln!("updated, exiting for restart");
                    std::process::exit(0);
                }
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("poll: {e:#}");
                std::thread::sleep(Duration::from_secs(15));
            }
        }
    }
}

/// Command for the log, without secrets (the rotated key).
fn describe(cmd: &Command) -> String {
    match cmd {
        Command::RotateKey { job, .. } => format!("RotateKey {{ job: {job}, key: <redacted> }}"),
        other => format!("{other:?}"),
    }
}

fn execute(c: &Client, cmd: &Command, rep: &mut Reporter) -> Result<serde_json::Value> {
    match cmd {
        Command::Backup {
            job,
            snapshot_id,
            full,
            includes,
            excludes,
            stop_services,
            bwlimit_kbit,
            one_fs,
            fs_snapshot,
            per_db_dumps,
        } => backup(
            c,
            *job,
            snapshot_id,
            *full,
            includes,
            excludes,
            stop_services,
            *bwlimit_kbit,
            *one_fs,
            *fs_snapshot,
            *per_db_dumps,
            rep,
        ),
        Command::Restore {
            job,
            target,
            overwrite,
            bwlimit_kbit,
            dry_run,
            no_meta,
            strip_acls,
        } => restore(
            c,
            *job,
            &RestoreOpts {
                target,
                overwrite,
                bwlimit_kbit: *bwlimit_kbit,
                dry_run: *dry_run,
                no_meta: *no_meta,
                strip_acls: *strip_acls,
            },
            rep,
        ),
        Command::DbRestore {
            job,
            engine,
            container,
            database,
            table,
        } => db_restore(c, *job, engine, container, database, table, rep),
        Command::Detect { .. } => {
            let ctrs = db::containers();
            Ok(serde_json::json!({
                "dbs": db::detect(&ctrs),
                "containers": ctrs.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
                "version": env!("CARGO_PKG_VERSION"),
            }))
        }
        Command::Update { .. } => self_update(c, rep),
        Command::RotateKey { key, .. } => {
            if key.len() < 32 {
                bail!("rotated key too short");
            }
            let mut cfg = load_config()?;
            cfg.key = key.clone();
            save_config(&cfg)?;
            // The finish report already uses the new key; the server then retires the old one.
            c.set_key(key);
            rep.log("agent key rotated");
            Ok(serde_json::json!({"rotated": true}))
        }
    }
}

const UPDATE_STATE: &str = "/var/lib/rbackup/update.json";

/// Download, verify and install the server's agent build. The running agent then exits and
/// the service manager starts the new binary.
fn self_update(c: &Client, rep: &mut Reporter) -> Result<serde_json::Value> {
    let arch = std::env::consts::ARCH;
    let bin = c.get(&format!("/agent/binary?arch={arch}"))?;
    if bin.len() < 1_000_000 {
        bail!("downloaded binary looks wrong ({} bytes)", bin.len());
    }
    // Signature against the pinned server key (pinned now on first use for older enrollments).
    let mut cfg = load_config()?;
    if cfg.sign_key.is_empty() {
        cfg.sign_key = String::from_utf8(c.get("/api/agent/sign-key")?)?.trim().to_string();
        save_config(&cfg)?;
        rep.log("pinned the server signing key (first use)");
    }
    let sig = String::from_utf8(c.get(&format!("/agent/binary.sig?arch={arch}"))?)?;
    verify_binary(&cfg.sign_key, &bin, sig.trim())?;
    rep.log(format!("downloaded {} bytes, signature ok", bin.len()));

    let exe = std::env::current_exe()?;
    let tmp = exe.with_extension("new");
    let res = (|| -> Result<String> {
        fs::write(&tmp, &bin)?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
        let out = run_bounded(&tmp, "version", Duration::from_secs(30))?;
        if !out.status.success() {
            bail!("new binary does not run");
        }
        // An old signed binary replayed by someone in the network path must not downgrade us
        // (deliberate downgrades: scripts/deploy-agent.sh).
        let new_v = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if crate::proto::version(&new_v) < crate::proto::version(env!("CARGO_PKG_VERSION")) {
            bail!("refusing to downgrade from {} to {new_v}", env!("CARGO_PKG_VERSION"));
        }
        // The new binary must read the config and authenticate before it may replace us.
        let chk = run_bounded(&tmp, "check", Duration::from_secs(60)).map_err(|e| anyhow!("new binary failed its start check: {e:#}"))?;
        if !chk.status.success() {
            bail!("new binary failed its start check: {}", String::from_utf8_lossy(&chk.stderr).trim());
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    })();
    let version = match res {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    };
    // Keep the old binary until the new one has polled once after its restart.
    fs::copy(&exe, exe.with_extension("old"))?;
    fs::create_dir_all(STATE_DIR)?;
    fs::write(UPDATE_STATE, "0")?;
    fs::rename(&tmp, &exe)?;
    Ok(serde_json::json!({"version": version}))
}

/// Run `bin arg` with a deadline (a hanging candidate must not block the agent forever).
fn run_bounded(bin: &Path, arg: &str, limit: Duration) -> Result<std::process::Output> {
    let mut child = std::process::Command::new(bin)
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + limit;
    loop {
        if child.try_wait()?.is_some() {
            return Ok(child.wait_with_output()?);
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("`{arg}` did not finish within {} s", limit.as_secs());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn verify_binary(pub_hex: &str, bin: &[u8], sig_hex: &str) -> Result<()> {
    let pk: [u8; 32] = hex::decode(pub_hex)?
        .try_into()
        .map_err(|_| anyhow!("signing key must be 32 bytes"))?;
    let sig: [u8; 64] = hex::decode(sig_hex)?
        .try_into()
        .map_err(|_| anyhow!("signature must be 64 bytes"))?;
    ed25519_dalek::VerifyingKey::from_bytes(&pk)?
        .verify_strict(bin, &ed25519_dalek::Signature::from_bytes(&sig))
        .map_err(|_| anyhow!("agent binary signature does not match the pinned server key"))
}

/// Starts of a freshly updated binary that never reached a successful poll. After three, the
/// previous binary is put back and the service manager restarts it.
/// Starts of a freshly updated binary that never reached a successful poll, counted only when
/// they come in a quick restart loop (a crash), not hours apart (reboots, server offline).
/// After three, the previous binary is put back and the service manager restarts it.
fn update_probation(exe: &Path) {
    let Ok(s) = fs::read_to_string(UPDATE_STATE) else { return };
    let mut it = s.split_whitespace();
    let (n, last) = (
        it.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0),
        it.next().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0),
    );
    let now = crate::clock::now();
    let attempts = if now - last < 120 { n + 1 } else { 1 };
    let old = exe.with_extension("old");
    if attempts > 3 && old.exists() {
        eprintln!("updated agent failed to start {} times, rolling back", attempts - 1);
        // The marker goes only once the old binary is back, so a failed rename is retried.
        if fs::rename(&old, exe).is_ok() {
            let _ = fs::remove_file(UPDATE_STATE);
            std::process::exit(1);
        }
        let _ = fs::write(UPDATE_STATE, format!("{attempts} {now}"));
        return;
    }
    let _ = fs::write(UPDATE_STATE, format!("{attempts} {now}"));
}

fn confirm_update(exe: &Path) {
    if fs::remove_file(UPDATE_STATE).is_ok() {
        let _ = fs::remove_file(exe.with_extension("old"));
        eprintln!("update to {} confirmed", env!("CARGO_PKG_VERSION"));
    }
}

/// Log lines and status waiting for the reporter thread.
#[derive(Default)]
struct Pending {
    log: Vec<String>,
    status: String,
}

/// Sends log lines and progress every 5 s from its own thread, so a job that spends minutes in
/// one huge file still reports progress and notices a cancel (via `live.cancel`).
pub struct Reporter {
    job: i64,
    pub live: Arc<upload::Live>,
    pending: Arc<std::sync::Mutex<Pending>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    c: Client,
    last: Instant,
}

fn send_progress(c: &Client, job: i64, live: &upload::Live, pending: &std::sync::Mutex<Pending>) {
    use std::sync::atomic::Ordering;
    let body = {
        let mut p = pending.lock().unwrap_or_else(|e| e.into_inner());
        Progress {
            log: std::mem::take(&mut p.log),
            status: p.status.clone(),
            bytes_new: live.new.load(Ordering::Relaxed),
            bytes_read: live.read.load(Ordering::Relaxed),
        }
    };
    match c.post_json::<_, ProgressReply>(&format!("/api/agent/job/{job}/progress"), &body) {
        Ok(r) if r.cancel => live.cancel.store(true, Ordering::Relaxed),
        Ok(_) => {}
        Err(e) => eprintln!("progress: {e:#}"),
    }
}

impl Reporter {
    fn new(c: &Client, job: i64) -> Self {
        let live: Arc<upload::Live> = Arc::default();
        let pending: Arc<std::sync::Mutex<Pending>> = Arc::default();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (c2, l2, p2, s2) = (c.clone(), live.clone(), pending.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            use std::sync::atomic::Ordering;
            loop {
                for _ in 0..20 {
                    if s2.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                }
                send_progress(&c2, job, &l2, &p2);
            }
        });
        Reporter {
            job,
            live,
            pending,
            stop,
            thread: Some(thread),
            c: c.clone(),
            last: Instant::now(),
        }
    }
    fn log(&mut self, s: impl Into<String>) {
        let s = s.into();
        eprintln!("job {}: {s}", self.job);
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).log.push(s);
    }
    /// Time to refresh the status text (formatting it for every file would be wasted work).
    fn due(&self) -> bool {
        self.last.elapsed() >= Duration::from_secs(2)
    }
    /// Final byte counts for the last report (sent when the job finishes).
    fn totals(&mut self, bytes_new: u64, bytes_read: u64) {
        use std::sync::atomic::Ordering;
        // fetch_max: upload workers add to these concurrently; an older value must not win
        self.live.new.fetch_max(bytes_new, Ordering::Relaxed);
        self.live.read.fetch_max(bytes_read, Ordering::Relaxed);
    }
    /// Update status and counters; Err when the job was cancelled.
    fn tick(&mut self, status: String, bytes_new: u64, bytes_read: u64) -> Result<()> {
        self.last = Instant::now();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).status = status;
        self.totals(bytes_new, bytes_read);
        self.live.cancelled()
    }
    /// Stop the thread and send what is left; true when the job was cancelled.
    fn flush(&mut self) -> bool {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        send_progress(&self.c, self.job, &self.live, &self.pending);
        self.live.cancel.load(std::sync::atomic::Ordering::Relaxed)
    }
}

impl Drop for Reporter {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Mount points whose filesystem is not real local storage (proc, tmpfs, overlay, network, ...).
fn pseudo_mounts() -> Vec<String> {
    let mut v: Vec<String> = fsx::mounts()
        .into_iter()
        .filter(|m| !fsx::REAL_FS.contains(&m.fstype.as_str()) && m.point != "/")
        .map(|m| m.point)
        .collect();
    for line in fs::read_to_string("/proc/swaps").unwrap_or_default().lines().skip(1) {
        if let Some(p) = line.split_whitespace().next()
            && p.starts_with('/')
            && !p.starts_with("/dev/")
        {
            v.push(p.to_string());
        }
    }
    v
}

pub struct Excludes(Vec<String>);

impl Excludes {
    pub fn new(list: impl IntoIterator<Item = String>) -> Self {
        Excludes(
            list.into_iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(|s| if s.len() > 1 { s.trim_end_matches('/').to_string() } else { s })
                .collect(),
        )
    }
    /// Prefix match on whole path components; "*suffix" matches file name endings.
    pub fn matches(&self, p: &str) -> bool {
        self.0.iter().any(|ex| match ex.strip_prefix('*') {
            Some(suf) => p.ends_with(suf),
            None => p == ex || (p.starts_with(ex.as_str()) && p.as_bytes().get(ex.len()) == Some(&b'/')),
        })
    }
    /// Excludes that still apply below `include`: an explicit include wins over an exclude
    /// covering it (e.g. include /mnt/usb1 despite the default /mnt exclude).
    pub fn for_include(&self, include: &str) -> Excludes {
        let inc = include.trim_end_matches('/');
        let covers = |ex: &str| !ex.starts_with('*') && (inc == ex || (inc.starts_with(ex) && inc.as_bytes().get(ex.len()) == Some(&b'/')));
        Excludes(self.0.iter().filter(|ex| !covers(ex)).cloned().collect())
    }
}

fn nanos(secs: i64, ns: i64) -> i64 {
    secs.saturating_mul(1_000_000_000).saturating_add(ns)
}

fn meta_entry(path: &str, m: &fs::Metadata, kind: char) -> Entry {
    Entry {
        path: path.to_string(),
        kind,
        mode: m.mode() & 0o7777,
        uid: m.uid(),
        gid: m.gid(),
        mtime: nanos(m.mtime(), m.mtime_nsec()),
        ctime: nanos(m.ctime(), m.ctime_nsec()),
        ino: m.ino(),
        size: if kind == 'f' { m.len() } else { 0 },
        target: None,
        chunks: vec![],
        hash: None,
        sqlite: false,
        xattrs: vec![],
        sparse: kind == 'f' && m.blocks().saturating_mul(512) < m.len(),
        wal: None,
    }
}

fn is_sqlite(f: &fs::File, len: u64) -> bool {
    let mut magic = [0u8; 16];
    len >= 512 && f.read_exact_at(&mut magic, 0).is_ok() && &magic == b"SQLite format 3\0"
}

/// Consistent copy of a live SQLite database through the online backup API.
fn sqlite_copy(src: &Path, tmpdir: &Path) -> Result<PathBuf> {
    use rusqlite::{Connection, OpenFlags};
    let dst = tmpdir.join(format!("sqlite-{}.db", rand::random::<u64>()));
    let s = Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    s.busy_timeout(Duration::from_secs(30))?;
    let mut d = Connection::open(&dst)?;
    {
        let b = rusqlite::backup::Backup::new(&s, &mut d)?;
        b.run_to_completion(i32::MAX, Duration::from_millis(50), None)?;
    }
    drop(d);
    Ok(dst)
}

/// Services stopped for the backup; restarted on every exit path (also on panic via Drop).
struct Stopped(Vec<(bool, String)>);

impl Stopped {
    fn restart(&mut self) -> Vec<String> {
        let mut log = vec![];
        for (docker, name) in self.0.drain(..).rev() {
            let r = if docker {
                db::run(&["docker", "start", &name])
            } else {
                db::run(&["systemctl", "start", &name])
            };
            log.push(match r {
                Ok(_) => format!("restarted {name}"),
                Err(e) => format!("ERROR restarting {name}: {e:#}"),
            });
        }
        log
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        for l in self.restart() {
            eprintln!("{l}");
        }
    }
}

const SQLITE_MAX: u64 = 4 << 30;
const PARENT_CACHE: &str = "/var/lib/rbackup/parent.json.zst";
const CHECKPOINT: &str = "/var/lib/rbackup/checkpoint.json.zst";

/// Agent state holds file lists of the host: root-only directory and files.
fn write_state(path: &str, data: &[u8]) -> Result<()> {
    fs::create_dir_all(STATE_DIR)?;
    fs::set_permissions(STATE_DIR, fs::Permissions::from_mode(0o700))?;
    let tmp = format!("{path}.tmp");
    {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(data)?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Parent snapshot (the newest restore point). The agent keeps the last one it committed;
/// the server only sends the manifest when that is no longer the newest one.
fn fetch_parent(c: &Client) -> Result<Option<Snapshot>> {
    let cached: Option<Snapshot> = fs::read(PARENT_CACHE)
        .ok()
        .and_then(|z| zstd::decode_all(&z[..]).ok())
        .and_then(|j| serde_json::from_slice(&j).ok());
    let have = cached.as_ref().map(|s| s.id.as_str()).unwrap_or("");
    let (status, z) = c.get_status(&format!("/api/agent/parent?have={have}"))?;
    if status == 204 && cached.is_some() {
        return Ok(cached);
    }
    if z.is_empty() {
        return Ok(None);
    }
    Ok(serde_json::from_slice(&zstd::decode_all(&z[..])?)?)
}

/// Entries of an interrupted backup whose chunks the server still has: files with unchanged
/// metadata are not read again when the backup is retried.
#[derive(Serialize, Deserialize, Default)]
struct CheckpointFile {
    /// written by a full backup (whose entries were all read, not reused)
    full: bool,
    entries: Vec<Entry>,
}

fn load_checkpoint(c: &Client, full: bool) -> HashMap<String, Entry> {
    let fresh = fs::metadata(CHECKPOINT)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t.elapsed().unwrap_or_default() < Duration::from_secs(48 * 3600));
    if !fresh {
        let _ = fs::remove_file(CHECKPOINT);
        return HashMap::new();
    }
    let cp: CheckpointFile = fs::read(CHECKPOINT)
        .ok()
        .and_then(|z| zstd::decode_all(&z[..]).ok())
        .and_then(|j| serde_json::from_slice(&j).ok())
        .unwrap_or_default();
    // A full backup reads every file: only resume one from an interrupted full backup.
    if full && !cp.full {
        return HashMap::new();
    }
    let entries = cp.entries;
    // Chunks of an unfinished run are unreferenced, so maintenance may have removed them.
    let uniq: Vec<String> = entries
        .iter()
        .flat_map(|e| e.chunks.iter().cloned())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut missing: HashSet<String> = HashSet::new();
    for part in uniq.chunks(2000) {
        match c.post_json::<_, Vec<String>>("/api/agent/missing", &part) {
            Ok(m) => missing.extend(m),
            Err(_) => return HashMap::new(),
        }
    }
    entries
        .into_iter()
        .filter(|e| e.kind == 'f' && !e.chunks.iter().any(|h| missing.contains(h)))
        .map(|e| (e.path.clone(), e))
        .collect()
}

/// Saves the entries walked so far every few minutes (after their chunks are uploaded).
struct Checkpoint {
    every: Duration,
    last: Instant,
    full: bool,
    /// a local write failed: no more checkpoints this run (the backup itself goes on)
    off: bool,
}

impl Checkpoint {
    fn new(full: bool) -> Checkpoint {
        let secs = std::env::var("RBACKUP_CHECKPOINT_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(300);
        Checkpoint {
            every: Duration::from_secs(secs),
            last: Instant::now(),
            full,
            off: false,
        }
    }
    fn due(&self) -> bool {
        !self.off && self.last.elapsed() >= self.every
    }
    /// Upload failures are fatal; a failing local write only disables checkpoints.
    fn save(&mut self, up: &mut Uploader, entries: &[Entry], rep: &mut Reporter) -> Result<()> {
        up.flush()?;
        let cp = CheckpointFile {
            full: self.full,
            entries: entries
                .iter()
                .filter(|e| e.kind == 'f' && !e.path.starts_with("/_db/"))
                .cloned()
                .collect(),
        };
        let written = serde_json::to_vec(&cp)
            .map_err(anyhow::Error::from)
            .and_then(|j| Ok(zstd::encode_all(&j[..], 3)?))
            .and_then(|z| write_state(CHECKPOINT, &z));
        if let Err(e) = written {
            rep.log(format!("checkpoint not written ({e:#}); this run cannot be resumed"));
            self.off = true;
        }
        self.last = Instant::now();
        Ok(())
    }
}

/// Per-run file counts for the session details.
#[derive(Default, Serialize)]
struct Stats {
    files: u64,
    unchanged: u64,
    resumed: u64,
    new_files: u64,
    changed: u64,
    deleted: u64,
}

struct Opts<'a> {
    full: bool,
    per_db_dumps: bool,
    one_fs: bool,
    fs_snapshot: bool,
    tag: String,
    prev: &'a HashMap<&'a str, &'a Entry>,
    resume: &'a HashMap<String, Entry>,
}

#[allow(clippy::too_many_arguments)]
fn backup(
    c: &Client,
    job: i64,
    snapshot_id: &str,
    full: bool,
    includes: &[String],
    excludes: &[String],
    stop: &[String],
    bwlimit_kbit: u64,
    one_fs: bool,
    fs_snapshot: bool,
    per_db_dumps: bool,
    rep: &mut Reporter,
) -> Result<serde_json::Value> {
    let started = crate::clock::now();
    let hostname = fs::read_to_string("/etc/hostname").unwrap_or_default().trim().to_string();
    let parent = fetch_parent(c)?;
    // Borrowed, not copied: on small hosts a second copy of a large manifest means swapping.
    let prev: HashMap<&str, &Entry> = parent
        .as_ref()
        .map(|p| p.entries.iter().map(|e| (e.path.as_str(), e)).collect())
        .unwrap_or_default();
    let resume = load_checkpoint(c, full);
    let mut up = Uploader::new(c, upload::Limiter::new(bwlimit_kbit), rep.live.clone());
    // Chunks of the parent snapshot exist on the server (the server verified them at commit
    // and drops entries with chunks it lost from the parent it sends).
    for e in prev.values().copied().chain(resume.values()) {
        up.known.extend(e.chunks.iter().cloned());
    }
    rep.log(format!(
        "{} backup of {hostname}, parent {}{}",
        if full { "full" } else { "incremental" },
        parent.as_ref().map(|p| p.id.as_str()).unwrap_or("none"),
        if bwlimit_kbit > 0 {
            format!(", upload limit {bwlimit_kbit} kbit/s")
        } else {
            String::new()
        }
    ));
    if !resume.is_empty() {
        rep.log(format!(
            "resuming: {} files of an interrupted run are already uploaded",
            resume.len()
        ));
    }

    let tmpdir = PathBuf::from(format!("/var/tmp/rbackup-{job}"));
    fs::create_dir_all(&tmpdir)?;
    let o = Opts {
        full,
        per_db_dumps,
        one_fs,
        fs_snapshot,
        tag: job.to_string(),
        prev: &prev,
        resume: &resume,
    };
    let res = backup_inner(&mut up, &o, includes, excludes, stop, &tmpdir, rep);
    let parent_id = parent.as_ref().map(|p| p.id.clone());
    drop(o);
    drop(prev);
    drop(parent); // free the old manifest before the new one is serialised
    let _ = fs::remove_dir_all(&tmpdir);
    let (entries, warnings, dbs, containers, stats) = res?;

    let snap = Snapshot {
        id: snapshot_id.to_string(),
        host: String::new(), // filled in by the server from the agent identity
        kind: if full { "full" } else { "incremental" }.into(),
        started,
        finished: crate::clock::now(),
        parent: parent_id,
        entries,
        warnings: warnings.clone(),
        containers,
        xattrs: true,
    };
    let json = serde_json::to_vec(&snap)?;
    let z = zstd::encode_all(&json[..], 3)?;
    c.send_bytes("POST", &format!("/api/agent/job/{job}/snapshot"), &z)?;
    // Committed: this is the next run's parent, the checkpoint is obsolete.
    if let Err(e) = write_state(PARENT_CACHE, &z) {
        rep.log(format!("could not cache the manifest locally: {e:#}"));
    }
    let _ = fs::remove_file(CHECKPOINT);
    let files = snap.entries.iter().filter(|e| e.kind == 'f').count();
    let size: u64 = snap.entries.iter().map(|e| e.size).sum();
    rep.totals(up.bytes_new(), up.bytes_read);
    rep.log(format!(
        "done: {files} files, {size} bytes, {} bytes read, {} new bytes uploaded, {} warnings",
        up.bytes_read,
        up.bytes_new(),
        warnings.len()
    ));
    Ok(
        serde_json::json!({"files": files, "size": size, "bytes_new": up.bytes_new(), "bytes_read": up.bytes_read,
        "warnings": warnings, "dbs": dbs, "stats": stats}),
    )
}

type Inner = (Vec<Entry>, Vec<String>, Vec<DbInfo>, Vec<crate::repo::Container>, Stats);

fn backup_inner(
    up: &mut Uploader,
    o: &Opts,
    includes: &[String],
    excludes: &[String],
    stop: &[String],
    tmpdir: &Path,
    rep: &mut Reporter,
) -> Result<Inner> {
    let mut warnings: Vec<String> = vec![];
    let mut entries: Vec<Entry> = vec![];
    let now = crate::clock::now_nanos();

    // 1. Databases: logical dumps streamed straight into the snapshot.
    let ctrs = db::containers();
    let containers = ctrs
        .iter()
        .map(|c| crate::repo::Container {
            name: c.name.clone(),
            image: c.image.clone(),
            mounts: c.mounts.clone(),
        })
        .collect();
    let dbs = db::detect(&ctrs);
    let mut db_excludes = vec![];
    for d in &dbs {
        let label = if d.container.is_empty() {
            format!("native {}", d.engine)
        } else {
            format!("{} ({})", d.container, d.engine)
        };
        if d.method == "bgsave" {
            match db::redis_bgsave(d, &ctrs) {
                Ok(()) => rep.log(format!("redis BGSAVE ok: {label}")),
                Err(e) => warnings.push(format!("redis BGSAVE {label}: {e:#}")),
            }
            continue;
        }
        let mut last_err = None;
        for tcp in [false, true] {
            if tcp && d.engine != "postgres" {
                break;
            }
            match dump_one(up, d, &ctrs, tcp, tmpdir, now) {
                Ok(e) => {
                    rep.log(format!("dumped {label}: {} bytes", e.size));
                    entries.push(e);
                    if d.engine == "postgres" && o.per_db_dumps {
                        dump_each_db(up, d, &ctrs, tcp, tmpdir, now, rep, &mut entries, &mut warnings);
                    }
                    if !d.data_dir.is_empty() {
                        db_excludes.push(d.data_dir.clone());
                    }
                    last_err = None;
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        if let Some(e) = last_err {
            warnings.push(format!("DB DUMP FAILED {label}: {e:#} (raw files kept instead)"));
            rep.log(format!("DB dump failed {label}: {e:#}"));
        }
        rep.tick(format!("dumping databases ({} done)", entries.len()), up.bytes_new(), up.bytes_read)?;
    }

    // 2. Stop-fallback services (restarted by the guard no matter how we leave).
    let mut stopped = Stopped(vec![]);
    for s in stop {
        let is_docker = ctrs.iter().any(|c| &c.name == s);
        let r = if is_docker {
            db::run(&["docker", "stop", "-t", "60", s])
        } else {
            db::run(&["systemctl", "stop", s])
        };
        match r {
            Ok(_) => {
                rep.log(format!("stopped {s}"));
                stopped.0.push((is_docker, s.clone()));
            }
            Err(e) => warnings.push(format!("could not stop {s}: {e:#}")),
        }
    }
    let stop_started = Instant::now();

    // 3. File walk.
    let mut ex: Vec<String> = excludes.to_vec();
    ex.extend(pseudo_mounts());
    ex.extend(db_excludes);
    ex.push(tmpdir.to_string_lossy().into_owned());
    ex.push("/etc/rbackup".into());
    ex.push(STATE_DIR.into());
    let ex = Excludes::new(ex);
    let mut stats = Stats::default();
    // status for the time until the first file is done (one huge file can take minutes)
    rep.tick("reading files".into(), up.bytes_new(), up.bytes_read)?;
    let walk_res = walk(up, o, includes, &ex, tmpdir, rep, &mut entries, &mut warnings, &mut stats);

    let downtime = stop_started.elapsed().as_secs();
    let had_stops = !stopped.0.is_empty();
    for l in stopped.restart() {
        if l.starts_with("ERROR") {
            warnings.push(l.clone());
        }
        rep.log(l);
    }
    if had_stops {
        rep.log(format!("services were stopped for {downtime}s"));
    }
    walk_res?;
    up.flush()?;
    Ok((entries, warnings, dbs, containers, stats))
}

fn dump_one(up: &mut Uploader, d: &DbInfo, ctrs: &[db::Ctr], tcp: bool, tmpdir: &Path, now: i64) -> Result<Entry> {
    let args = db::dump_cmd(d, ctrs, tcp)?;
    let errf = tmpdir.join(format!("dump-err-{}", rand::random::<u32>()));
    let mut child = std::process::Command::new(&args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(fs::File::create(&errf)?)
        .spawn()?;
    let out = child.stdout.take().context("no stdout")?;
    let streamed = up.stream(out);
    let status = child.wait()?;
    let err = fs::read_to_string(&errf).unwrap_or_default();
    let _ = fs::remove_file(&errf);
    let (chunks, hash, size) = streamed?;
    // A dump that fails half way must not be stored as if it were complete.
    if !status.success() {
        bail!("exit {status}: {}", err.lines().rev().take(3).collect::<Vec<_>>().join(" | "));
    }
    if size == 0 {
        bail!("empty dump");
    }
    let who = if d.container.is_empty() {
        "host".to_string()
    } else {
        d.container.clone()
    };
    let ext = if d.engine == "mongo" { "archive" } else { "sql" };
    Ok(Entry {
        path: format!("/_db/{who}/{}.{ext}", d.engine),
        kind: 'f',
        mode: 0o600,
        uid: 0,
        gid: 0,
        mtime: now,
        ctime: now,
        ino: 0,
        size,
        target: None,
        chunks,
        hash: Some(hash),
        sqlite: false,
        xattrs: vec![],
        sparse: false,
        wal: None,
    })
}

/// Every database of a Postgres server on its own (pg_dump -Fc), next to the full
/// pg_dumpall: lets one database or one table be restored. Failures are warnings only.
#[allow(clippy::too_many_arguments)]
fn dump_each_db(
    up: &mut Uploader,
    d: &DbInfo,
    ctrs: &[db::Ctr],
    tcp: bool,
    tmpdir: &Path,
    now: i64,
    rep: &mut Reporter,
    entries: &mut Vec<Entry>,
    warnings: &mut Vec<String>,
) {
    let names = match db::pg_list_cmd(d, ctrs, tcp).and_then(|a| {
        let args: Vec<&str> = a.iter().map(String::as_str).collect();
        db::run(&args)
    }) {
        Ok(out) => out,
        Err(e) => {
            warnings.push(format!("listing databases of {}: {e:#}", d.container));
            return;
        }
    };
    let who = if d.container.is_empty() { "host" } else { d.container.as_str() };
    for name in names.lines().map(str::trim).filter(|n| !n.is_empty()) {
        if !db::valid_db_name(name) {
            rep.log(format!("database {name:?} has an unusual name: only in the full dump"));
            continue;
        }
        let r = db::pg_dump_db_cmd(d, ctrs, tcp, name).and_then(|args| stream_cmd(up, &args, tmpdir));
        match r {
            Ok((chunks, hash, size)) => {
                entries.push(Entry {
                    path: format!("/_db/{who}/postgres/{name}.dump"),
                    kind: 'f',
                    mode: 0o600,
                    uid: 0,
                    gid: 0,
                    mtime: now,
                    ctime: now,
                    ino: 0,
                    size,
                    target: None,
                    chunks,
                    hash: Some(hash),
                    sqlite: false,
                    xattrs: vec![],
                    sparse: false,
                    wal: None,
                });
            }
            Err(e) => warnings.push(format!("pg_dump {name} in {who}: {e:#} (still in the full dump)")),
        }
    }
}

/// Run a command and chunk its stdout; fails on a non-zero exit (a partial dump is useless).
fn stream_cmd(up: &mut Uploader, args: &[String], tmpdir: &Path) -> Result<(Vec<String>, String, u64)> {
    let errf = tmpdir.join(format!("cmd-err-{}", rand::random::<u32>()));
    let mut child = std::process::Command::new(&args[0])
        .args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(fs::File::create(&errf)?)
        .spawn()?;
    let out = child.stdout.take().context("no stdout")?;
    let streamed = up.stream(out);
    let status = child.wait()?;
    let err = fs::read_to_string(&errf).unwrap_or_default();
    let _ = fs::remove_file(&errf);
    let r = streamed?;
    if !status.success() {
        bail!("exit {status}: {}", err.lines().rev().take(3).collect::<Vec<_>>().join(" | "));
    }
    Ok(r)
}

/// Fingerprint of a SQLite database on disk: size and mtime of the file and of its -wal
/// ("-" when there is none), and whether either changed in the last 2 s.
fn sqlite_source(db: &Path) -> Option<(String, bool)> {
    let m = fs::metadata(db).ok()?;
    let now = crate::clock::now_nanos();
    let fresh = |t: i64| now - t < 2_000_000_000;
    let t = nanos(m.mtime(), m.mtime_nsec());
    let (wal, wal_fresh) = match fs::metadata(format!("{}-wal", db.display())) {
        Ok(w) => {
            let wt = nanos(w.mtime(), w.mtime_nsec());
            (format!("{}:{wt}", w.len()), fresh(wt))
        }
        Err(_) => ("-".into(), false),
    };
    Some((format!("{}:{t}|{wal}", m.len()), fresh(t) || wal_fresh))
}

/// Fingerprint for the entry: only when it was the same before the copy and after its upload
/// (a transaction committed meanwhile would not be in the copy) and nothing changed in the
/// last 2 s (a write in the same timestamp tick could go unseen).
fn sqlite_signature(before: Option<(String, bool)>, after: Option<(String, bool)>) -> Option<String> {
    match (before, after) {
        (Some((a, false)), Some((b, false))) if a == b => Some(a),
        _ => None,
    }
}

/// A SQLite database whose file and -wal are unchanged since its online copy was taken.
/// (The entry's size is the copy's; the fingerprint carries the source file's size.)
fn reusable_sqlite(p: &Entry, en: &Entry, path: &Path) -> bool {
    p.sqlite
        && p.wal.is_some()
        && p.mtime == en.mtime
        && p.ctime == en.ctime
        && p.ino == en.ino
        && !p.chunks.is_empty()
        && sqlite_source(path).map(|s| s.0) == p.wal
}

/// Unchanged since `p` was captured (same size, times and inode): its chunks can be reused.
fn reusable(p: &Entry, en: &Entry) -> bool {
    p.kind == 'f'
        && p.size == en.size
        && p.mtime == en.mtime
        && p.ctime == en.ctime
        && p.ino == en.ino
        && !p.sqlite
        && (p.size == 0 || !p.chunks.is_empty())
}

/// Where to read each include from: (walk root, path it has on the live system, stay on one
/// filesystem). With filesystem snapshots, each filesystem below the include is read from
/// its own snapshot where the filesystem supports it.
fn walk_roots(
    o: &Opts,
    inc: &str,
    ex: &Excludes,
    tmpdir: &Path,
    snaps: &mut Vec<fsx::FsSnapshot>,
    rep: &mut Reporter,
    warnings: &mut Vec<String>,
) -> Vec<(PathBuf, String, bool)> {
    if !o.fs_snapshot {
        return vec![(PathBuf::from(inc), inc.to_string(), o.one_fs)];
    }
    let ms = fsx::mounts();
    if snaps.is_empty() {
        // Snapshots left behind by an agent that was killed mid-backup.
        for l in fsx::cleanup_stale(&ms) {
            rep.log(l);
        }
    }
    let inc_t = if inc.len() > 1 { inc.trim_end_matches('/') } else { inc };
    let segs = if o.one_fs {
        vec![inc_t.to_string()]
    } else {
        fsx::segments(&ms, inc_t, |p| ex.matches(p))
    };
    let mut roots = vec![];
    for seg in segs {
        let Some(m) = fsx::mount_of(&ms, &seg) else {
            roots.push((PathBuf::from(&seg), seg, true));
            continue;
        };
        if !snaps.iter().any(|s| s.mount_point == m.point) {
            match fsx::snapshot(m, &format!("{}-{}", o.tag, snaps.len()), tmpdir) {
                Ok(Some(s)) => {
                    rep.log(format!("{} snapshot of {} for this backup", s.kind, m.point));
                    snaps.push(s);
                }
                Ok(None) => rep.log(format!("no snapshot support for {} ({}), reading it live", m.point, m.fstype)),
                Err(e) => warnings.push(format!("snapshot of {} failed, read live instead: {e:#}", m.point)),
            }
        }
        let root = match snaps.iter().find(|s| s.mount_point == m.point) {
            Some(s) => s.root.join(Path::new(&seg).strip_prefix(&m.point).unwrap_or(Path::new(""))),
            None => PathBuf::from(&seg),
        };
        roots.push((root, seg, true));
    }
    roots
}

#[allow(clippy::too_many_arguments)]
fn walk(
    up: &mut Uploader,
    o: &Opts,
    includes: &[String],
    ex: &Excludes,
    tmpdir: &Path,
    rep: &mut Reporter,
    entries: &mut Vec<Entry>,
    warnings: &mut Vec<String>,
    stats: &mut Stats,
) -> Result<()> {
    let mut sqlite_dbs: HashSet<String> = HashSet::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut ck = Checkpoint::new(o.full);
    // Snapshots are removed (dropped) when the walk ends, however it ends.
    let mut snaps: Vec<fsx::FsSnapshot> = vec![];
    for inc in includes {
        let ex = &ex.for_include(inc);
        let roots = walk_roots(o, inc, ex, tmpdir, &mut snaps, rep, warnings);
        // Mount points walked as their own root: a snapshot of the parent filesystem would show
        // what is hidden under them on the parent volume.
        let mount_roots: Vec<String> = roots.iter().map(|r| r.1.clone()).collect();
        for (root, logical_root, same_fs) in roots {
            let it = walkdir::WalkDir::new(&root)
                .follow_links(false)
                .same_file_system(same_fs)
                .into_iter()
                .filter_entry(|e| {
                    let lp = fsx::logical(&root, &logical_root, e.path());
                    !ex.matches(&lp) && (lp == logical_root || !mount_roots.contains(&lp))
                });
            for e in it {
                let e = match e {
                    Ok(e) => e,
                    Err(err) => {
                        // Files deleted while we walk are normal churn, not a problem.
                        let vanished = err.io_error().is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                        if !vanished && warnings.len() < 1000 {
                            warnings.push(format!("walk: {err}"));
                        }
                        continue;
                    }
                };
                let path = fsx::logical(&root, &logical_root, e.path());
                if !seen.insert(path.clone()) {
                    continue;
                }
                let m = match e.metadata() {
                    Ok(m) => m,
                    Err(err) => {
                        if err.io_error().is_none_or(|e| e.kind() != std::io::ErrorKind::NotFound) {
                            warnings.push(format!("{path}: {err}"));
                        }
                        continue;
                    }
                };
                let ft = m.file_type();
                let kind = if ft.is_dir() {
                    'd'
                } else if ft.is_symlink() {
                    'l'
                } else if ft.is_file() {
                    'f'
                } else {
                    continue; // devices, sockets, FIFOs
                };
                let mut en = meta_entry(&path, &m, kind);
                // Read for unchanged files too, or incrementals would drop them until the next full.
                en.xattrs = fsx::read_xattrs(e.path());
                if kind == 'l' {
                    en.target = fs::read_link(e.path()).ok().map(|t| t.to_string_lossy().into_owned());
                }
                if kind != 'f' {
                    entries.push(en);
                    continue;
                }
                stats.files += 1;
                let from_parent = if o.full {
                    None
                } else {
                    o.prev
                        .get(path.as_str())
                        .copied()
                        .filter(|p| reusable(p, &en) || reusable_sqlite(p, &en, e.path()))
                };
                let from_resume = || o.resume.get(&path).filter(|p| reusable(p, &en));
                if let Some(p) = from_parent.or_else(from_resume) {
                    if from_parent.is_some() {
                        stats.unchanged += 1;
                    } else {
                        stats.resumed += 1;
                    }
                    en.chunks = p.chunks.clone();
                    en.hash = p.hash.clone();
                    if p.sqlite {
                        // unchanged database: the earlier online copy is still current
                        en.sqlite = true;
                        en.wal = p.wal.clone();
                        sqlite_dbs.insert(path.clone());
                    }
                    entries.push(en);
                } else {
                    match file_content(up, e.path(), &m, tmpdir) {
                        Ok((chunks, hash, size, sqlite, copied, warn, sig)) => {
                            // A database is never reused by incrementals (WAL writes keep the
                            // mtime); its -wal/-shm are only dropped when the online copy worked.
                            en.sqlite = sqlite;
                            if copied {
                                sqlite_dbs.insert(path.clone());
                                en.wal = sig;
                            }
                            if let Some(w) = warn {
                                warnings.push(w);
                            }
                            if o.prev.get(path.as_str()).is_some_and(|p| p.kind == 'f') {
                                stats.changed += 1;
                            } else {
                                stats.new_files += 1;
                            }
                            en.chunks = chunks;
                            en.hash = Some(hash);
                            en.size = size;
                            entries.push(en);
                        }
                        Err(err) => {
                            let vanished = err
                                .downcast_ref::<std::io::Error>()
                                .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound);
                            if !vanished {
                                warnings.push(format!("{path}: {err:#}"));
                            }
                        }
                    }
                }
                // Time-based: few large files must report progress as well as many small ones.
                if rep.due() {
                    if ck.due() {
                        ck.save(up, entries, rep)?;
                    }
                    rep.tick(
                        format!(
                            "{} files ({} unchanged), {} MiB read",
                            stats.files,
                            stats.unchanged + stats.resumed,
                            up.bytes_read >> 20
                        ),
                        up.bytes_new(),
                        up.bytes_read,
                    )?;
                }
            }
        }
    }
    drop(snaps);
    stats.deleted = o
        .prev
        .values()
        .filter(|p| p.kind == 'f' && !p.path.starts_with("/_db/") && !seen.contains(&p.path))
        .count() as u64;
    // A copy made with the backup API is self-contained: restoring an old WAL/journal next
    // to it would corrupt it, so leave those out.
    if !sqlite_dbs.is_empty() {
        entries.retain(|e| {
            let base = e
                .path
                .strip_suffix("-wal")
                .or_else(|| e.path.strip_suffix("-shm"))
                .or_else(|| e.path.strip_suffix("-journal"));
            !base.is_some_and(|b| sqlite_dbs.contains(b))
        });
        rep.log(format!(
            "{} SQLite databases copied with the online backup API (or unchanged since)",
            sqlite_dbs.len()
        ));
    }
    rep.log(format!(
        "{} files walked: {} unchanged, {} resumed, {} new, {} changed, {} deleted since parent",
        stats.files, stats.unchanged, stats.resumed, stats.new_files, stats.changed, stats.deleted
    ));
    Ok(())
}

/// (chunks, hash, size, is a SQLite database, captured with the online backup API, warning,
/// source fingerprint for reusing the copy)
type Content = (Vec<String>, String, u64, bool, bool, Option<String>, Option<String>);

fn file_content(up: &mut Uploader, p: &Path, m: &fs::Metadata, tmpdir: &Path) -> Result<Content> {
    let f = fs::File::open(p)?;
    let mut sqlite_warn = None;
    let sqlite = m.len() <= SQLITE_MAX && is_sqlite(&f, m.len());
    if sqlite {
        let before = sqlite_source(p);
        match sqlite_copy(p, tmpdir) {
            Ok(copy) => {
                let r = up.file(&copy);
                let _ = fs::remove_file(&copy);
                let (c, h, s) = r?;
                let sig = sqlite_signature(before, sqlite_source(p));
                return Ok((c, h, s, true, true, None, sig));
            }
            Err(e) => {
                sqlite_warn = Some(format!(
                    "SQLITE COPY FAILED {}: {e:#} (raw copy kept, may be inconsistent)",
                    p.display()
                ))
            }
        }
    }
    drop(f);
    let (c, h, s) = up.file(p)?;
    Ok((c, h, s, sqlite, false, sqlite_warn, None))
}

fn fetch_entries(c: &Client, job: i64) -> Result<Vec<Entry>> {
    let z = c.get(&format!("/api/agent/job/{job}/entries"))?;
    Ok(serde_json::from_slice(&zstd::decode_all(&z[..])?)?)
}

/// Download a file's chunks into `out`; `done` counts restored bytes for the progress.
fn fetch_file(
    c: &Client,
    e: &Entry,
    out: &mut dyn Write,
    limit: Option<&upload::Limiter>,
    done: &mut u64,
    live: Option<&upload::Live>,
) -> Result<()> {
    let mut hasher = blake3::Hasher::new();
    for h in &e.chunks {
        let z = c.get(&format!("/api/agent/chunk/{h}"))?;
        if let Some(l) = limit {
            l.take(z.len());
        }
        let data = zstd::decode_all(&z[..])?;
        if hash_hex(&data) != *h {
            bail!("chunk {h} corrupt in transit");
        }
        hasher.update(&data);
        out.write_all(&data)?;
        *done += data.len() as u64;
        if let Some(l) = live {
            l.read.store(*done, std::sync::atomic::Ordering::Relaxed);
            l.cancelled()?;
        }
    }
    if let Some(h) = &e.hash
        && hasher.finalize().to_hex().as_str() != h
    {
        bail!("{}: content hash mismatch", e.path);
    }
    Ok(())
}

/// Join a snapshot path below a restore target without letting it escape.
pub fn target_path(target: &str, p: &str) -> Result<PathBuf> {
    if p.split('/').any(|c| c == "..") {
        bail!("refusing path with ..: {p}");
    }
    Ok(if target.is_empty() {
        PathBuf::from(p)
    } else {
        Path::new(target).join(p.trim_start_matches('/'))
    })
}

/// A symlink between the restore target and `dst` (inclusive) would redirect the write outside
/// the target, e.g. a link restored earlier from the same snapshot, or one already on disk.
pub fn through_symlink(target: &str, dst: &Path) -> bool {
    let t = Path::new(target);
    !target.is_empty()
        && dst
            .ancestors()
            .take_while(|a| *a != t && a.starts_with(t))
            .any(|a| a.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()))
}

/// Owner, mode, extended attributes and mtime (in that order: chown clears capabilities).
/// Returns the number of extended attributes that could not be set.
fn set_meta(path: &Path, e: &Entry, symlink: bool, keep_owner: bool, strip_acls: bool) -> usize {
    let mut failed = 0;
    if keep_owner {
        let _ = std::os::unix::fs::lchown(path, Some(e.uid), Some(e.gid));
        if !symlink {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(e.mode));
            // A default ACL of the target directory is inherited by new files; the backup
            // recorded the real ACLs, so drop any the original did not have.
            if strip_acls {
                for acl in ["system.posix_acl_access", "system.posix_acl_default"] {
                    if !e.xattrs.iter().any(|(n, _)| n == acl) {
                        fsx::remove_xattr(path, acl);
                    }
                }
            }
        }
        failed = fsx::write_xattrs(path, &e.xattrs);
    }
    if symlink {
        return failed;
    }
    let t = std::time::UNIX_EPOCH + Duration::from_nanos(e.mtime.max(0) as u64);
    if let Ok(f) = fs::File::open(path) {
        let _ = f.set_modified(t);
    }
    failed
}

fn pct(done: u64, total: u64) -> String {
    if total == 0 {
        "100%".into()
    } else {
        format!("{:.1}%", done as f64 * 100.0 / total as f64)
    }
}

/// Time left at the average rate so far, e.g. "ETA 3m 20s".
fn eta(done: u64, total: u64, started: Instant) -> String {
    let secs = started.elapsed().as_secs_f64();
    if done == 0 || secs < 1.0 || done >= total {
        return String::new();
    }
    let left = ((total - done) as f64 / (done as f64 / secs)) as u64;
    format!(", ETA {}m {}s", left / 60, left % 60)
}

pub struct RestoreOpts<'a> {
    pub target: &'a str,
    pub overwrite: &'a str,
    pub bwlimit_kbit: u64,
    pub dry_run: bool,
    pub no_meta: bool,
    pub strip_acls: bool,
}

fn restore(c: &Client, job: i64, o: &RestoreOpts, rep: &mut Reporter) -> Result<serde_json::Value> {
    let entries = fetch_entries(c, job)?;
    let total: u64 = entries.iter().filter(|e| e.kind == 'f').map(|e| e.size).sum();
    let where_to = if o.target.is_empty() { "original location" } else { o.target };
    rep.log(format!(
        "{} {} entries ({} bytes) to {where_to}{}",
        if o.dry_run { "dry run: would restore" } else { "restoring" },
        entries.len(),
        total,
        if o.no_meta { ", without owner/permissions" } else { "" }
    ));
    if o.dry_run {
        return restore_plan(&entries, o, rep);
    }
    let limit = upload::Limiter::new(o.bwlimit_kbit);
    let live = rep.live.clone();
    let started = Instant::now();
    let (mut files, mut skipped, mut errors, mut done, mut xattr_failed) = (0u64, 0u64, 0u64, 0u64, 0usize);
    let mut dirs = vec![];
    for e in &entries {
        let mut dst = target_path(o.target, &e.path)?;
        let before = done;
        let res: Result<bool> = (|| match e.kind {
            // a file or link at dst itself is replaced by the rename below, never followed
            _ if through_symlink(o.target, if e.kind == 'd' { &dst } else { dst.parent().unwrap_or(&dst) }) => {
                bail!("refusing to restore through a symlink below the target: {}", dst.display())
            }
            'd' => {
                fs::create_dir_all(&dst)?;
                dirs.push((dst.clone(), e));
                Ok(true)
            }
            'l' | 'f' => {
                if let Some(parent) = dst.parent() {
                    fs::create_dir_all(parent)?;
                }
                if dst.symlink_metadata().is_ok() {
                    match o.overwrite {
                        "overwrite" => {}
                        "rename" => dst = PathBuf::from(format!("{}.rbackup-restored", dst.display())),
                        _ => return Ok(false),
                    }
                }
                let tmp = dst.with_file_name(format!(".rbackup-tmp-{}", rand::random::<u64>()));
                if e.kind == 'l' {
                    std::os::unix::fs::symlink(e.target.as_deref().unwrap_or(""), &tmp)?;
                } else {
                    let f = fs::File::create(&tmp)?;
                    let written = if e.sparse {
                        let mut w = fsx::SparseWriter::new(f);
                        fetch_file(c, e, &mut w, limit.as_deref(), &mut done, Some(&*live)).and_then(|_| Ok(w.finish()?))
                    } else {
                        let mut f = f;
                        fetch_file(c, e, &mut f, limit.as_deref(), &mut done, Some(&*live)).map(|_| f)
                    };
                    match written {
                        Ok(f) => f.sync_all()?,
                        Err(err) => {
                            let _ = fs::remove_file(&tmp);
                            return Err(err);
                        }
                    }
                }
                xattr_failed += set_meta(&tmp, e, e.kind == 'l', !o.no_meta, o.strip_acls);
                fs::rename(&tmp, &dst)?;
                Ok(true)
            }
            _ => Ok(false),
        })();
        match res {
            Ok(true) if e.kind == 'f' => files += 1,
            Ok(true) => {}
            Ok(false) => {
                skipped += 1;
                done += e.size;
            }
            Err(err) => {
                errors += 1;
                done = before + e.size;
                rep.log(format!("ERROR {}: {err:#}", e.path));
            }
        }
        rep.tick(
            format!(
                "{} of {} MiB ({}){}: {files} files restored, {skipped} skipped, {errors} errors",
                done >> 20,
                total >> 20,
                pct(done, total),
                eta(done, total, started)
            ),
            0,
            done,
        )?;
    }
    // Directory metadata last, deepest first, so file writes do not bump mtimes again.
    for (d, e) in dirs.iter().rev() {
        // checked again: a directory may have been swapped for a symlink while files were written
        if through_symlink(o.target, d) {
            rep.log(format!(
                "ERROR {}: became a symlink during the restore, metadata not set",
                d.display()
            ));
            continue;
        }
        xattr_failed += set_meta(d, e, false, !o.no_meta, o.strip_acls);
    }
    if xattr_failed > 0 {
        rep.log(format!(
            "{xattr_failed} extended attributes could not be set (e.g. SELinux labels on a host without SELinux)"
        ));
    }
    rep.totals(0, done);
    rep.log(format!(
        "restore finished: {files} files ({done} bytes), {skipped} skipped, {errors} errors"
    ));
    if errors > 0 {
        bail!("{errors} entries failed to restore");
    }
    Ok(serde_json::json!({"files": files, "skipped": skipped, "bytes": done}))
}

/// Dry run: what a restore with these options would do, without writing anything.
fn restore_plan(entries: &[Entry], o: &RestoreOpts, rep: &mut Reporter) -> Result<serde_json::Value> {
    let (mut new, mut replace, mut skip, mut rename, mut bytes) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut shown = 0;
    for e in entries.iter().filter(|e| e.kind != 'd') {
        let dst = target_path(o.target, &e.path)?;
        let action = if through_symlink(o.target, dst.parent().unwrap_or(&dst)) {
            skip += 1;
            "refuse (passes through a symlink below the target)"
        } else if dst.symlink_metadata().is_err() {
            new += 1;
            "new"
        } else {
            match o.overwrite {
                "overwrite" => {
                    replace += 1;
                    "overwrite"
                }
                "rename" => {
                    rename += 1;
                    "write *.rbackup-restored next to it"
                }
                _ => {
                    skip += 1;
                    "skip (exists)"
                }
            }
        };
        if !action.starts_with("skip") && !action.starts_with("refuse") {
            bytes += e.size;
        }
        if shown < 200 {
            rep.log(format!("{action}: {}", dst.display()));
            shown += 1;
        }
    }
    rep.log(format!(
        "dry run: {new} new, {replace} overwritten, {rename} renamed copies, {skip} skipped, {bytes} bytes to write"
    ));
    Ok(serde_json::json!({"dry_run": true, "new": new, "overwrite": replace, "rename": rename, "skip": skip, "bytes": bytes}))
}

fn db_restore(
    c: &Client,
    job: i64,
    engine: &str,
    container: &str,
    database: &str,
    table: &str,
    rep: &mut Reporter,
) -> Result<serde_json::Value> {
    let entries = fetch_entries(c, job)?;
    let [e] = entries.as_slice() else {
        bail!("expected exactly one dump file")
    };
    // A full PostgreSQL dump drops the databases first: never start a load that cannot finish.
    let uniq: Vec<&String> = e.chunks.iter().collect::<HashSet<_>>().into_iter().collect();
    for part in uniq.chunks(2000) {
        let missing: Vec<String> = c.post_json("/api/agent/missing", &part)?;
        if !missing.is_empty() {
            bail!(
                "{} chunks of {} are missing on the server; nothing was loaded",
                missing.len(),
                e.path
            );
        }
    }
    let ctrs = db::containers();
    let args = db::load_cmd(engine, container, &ctrs, database, table)?;
    rep.log(format!(
        "loading {} ({} bytes) into {} {engine}{}{}",
        e.path,
        e.size,
        if container.is_empty() { "native" } else { container },
        if database.is_empty() {
            String::new()
        } else {
            format!(", database {database}")
        },
        if table.is_empty() {
            String::new()
        } else {
            format!(", table {table} only")
        }
    ));
    let mut child = std::process::Command::new(&args[0])
        .args(&args[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let fed = fetch_file(c, e, &mut stdin, None, &mut 0, Some(rep.live.as_ref()));
    drop(stdin);
    let out = child.wait_with_output()?;
    fed?;
    let err = String::from_utf8_lossy(&out.stderr);
    for l in err.lines().take(50) {
        rep.log(l.to_string());
    }
    if !out.status.success() {
        bail!("load exited with {}", out.status);
    }
    Ok(serde_json::json!({"loaded": e.path}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes() {
        let ex = Excludes::new(["/proc".to_string(), "/var/lib/docker/overlay2/".into(), "*.tmp".into()]);
        assert!(ex.matches("/proc"));
        assert!(ex.matches("/proc/1/maps"));
        assert!(!ex.matches("/processes"));
        assert!(ex.matches("/var/lib/docker/overlay2/abc"));
        assert!(!ex.matches("/var/lib/docker/volumes"));
        assert!(ex.matches("/home/x/a.tmp"));
        let ex = Excludes::new(["/mnt".to_string(), "/mnt/usb1/cache".into(), "/proc".into()]);
        let sub = ex.for_include("/mnt/usb1");
        assert!(!sub.matches("/mnt/usb1"));
        assert!(!sub.matches("/mnt/usb1/other"));
        assert!(sub.matches("/mnt/usb1/cache/x"));
        assert!(ex.for_include("/").matches("/mnt/usb1"));
    }

    #[test]
    fn binary_signatures() {
        use ed25519_dalek::Signer;
        let k = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        let pk = hex::encode(k.verifying_key().as_bytes());
        let bin = b"agent binary".repeat(1000);
        let sig = hex::encode(k.sign(&bin).to_bytes());
        verify_binary(&pk, &bin, &sig).unwrap();
        let mut bad = bin.clone();
        bad[5] ^= 1;
        assert!(verify_binary(&pk, &bad, &sig).is_err());
        let other = hex::encode(ed25519_dalek::SigningKey::from_bytes(&[1u8; 32]).verifying_key().as_bytes());
        assert!(verify_binary(&other, &bin, &sig).is_err());
        assert!(verify_binary(&pk, &bin, "zz").is_err());
    }

    #[test]
    fn unchanged_sqlite_is_reused_until_its_wal_changes() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("app.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES (1);")
            .unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(60);
        for p in [db.clone(), d.path().join("app.db-wal")] {
            fs::File::options().write(true).open(&p).unwrap().set_modified(old).unwrap();
        }
        let m = fs::metadata(&db).unwrap();
        let mut prev = meta_entry("/app.db", &m, 'f');
        prev.sqlite = true;
        prev.chunks = vec!["x".repeat(64)];
        prev.size = 1; // the copy's size differs from the live file's: must not matter
        prev.wal = sqlite_signature(sqlite_source(&db), sqlite_source(&db));
        assert!(prev.wal.is_some());
        let now = meta_entry("/app.db", &fs::metadata(&db).unwrap(), 'f');
        assert!(reusable_sqlite(&prev, &now, &db));
        // a write that only reaches the WAL changes the WAL signature, not the database file
        conn.execute("INSERT INTO t VALUES (2)", []).unwrap();
        let now = meta_entry("/app.db", &fs::metadata(&db).unwrap(), 'f');
        assert!(!reusable_sqlite(&prev, &now, &db));
        // changed within the last 2 s, or between copy and upload: no signature
        let fresh = sqlite_source(&db);
        assert!(fresh.as_ref().unwrap().1);
        assert!(sqlite_signature(fresh.clone(), fresh).is_none());
        assert!(sqlite_signature(Some(("a".into(), false)), Some(("b".into(), false))).is_none());
    }

    #[test]
    fn symlinks_below_the_target_are_not_followed() {
        let d = tempfile::tempdir().unwrap();
        let t = d.path().join("restore");
        fs::create_dir_all(t.join("etc")).unwrap();
        std::os::unix::fs::symlink("/etc", t.join("link")).unwrap();
        let ts = t.to_str().unwrap();
        assert!(!through_symlink(ts, &t.join("etc")));
        assert!(through_symlink(ts, &t.join("link")));
        assert!(through_symlink(ts, &t.join("link/cron.d")));
        // original-location restores (no target) are not checked
        assert!(!through_symlink("", &t.join("link/cron.d")));
    }

    #[test]
    fn target_paths() {
        assert_eq!(target_path("", "/etc/x").unwrap(), PathBuf::from("/etc/x"));
        assert_eq!(target_path("/restore", "/etc/x").unwrap(), PathBuf::from("/restore/etc/x"));
        assert!(target_path("/restore", "/etc/../../root").is_err());
    }

    #[test]
    fn sqlite_online_copy() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("app.db");
        let conn = rusqlite::Connection::open(&p).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES (42);")
            .unwrap();
        // Data is still in the WAL (connection open): the copy must contain it anyway.
        let f = fs::File::open(&p).unwrap();
        assert!(is_sqlite(&f, f.metadata().unwrap().len()));
        let copy = sqlite_copy(&p, d.path()).unwrap();
        let c2 = rusqlite::Connection::open(&copy).unwrap();
        let v: i64 = c2.query_row("SELECT x FROM t", [], |r| r.get(0)).unwrap();
        assert_eq!(v, 42);
    }
}
