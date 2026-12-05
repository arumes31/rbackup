use super::*;

#[derive(Serialize, Deserialize)]
pub struct Config {
    pub server: String,
    pub key: String,
    /// Server public key (hex) for agent binary signatures, pinned at enrollment or first update.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sign_key: String,
}

pub(super) fn load_config() -> Result<Config> {
    Ok(serde_json::from_slice(
        &fs::read(CONFIG).context("agent not enrolled (run `rbackup enroll`)")?,
    )?)
}

/// Write the config through a temp file and rename: a crash never leaves a half-written key.
pub(super) fn save_config(cfg: &Config) -> Result<()> {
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

    pub(super) fn auth(&self) -> String {
        format!("Bearer {}", self.key.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub(super) fn set_key(&self, key: &str) {
        *self.key.lock().unwrap_or_else(|p| p.into_inner()) = key.to_string();
    }

    pub(super) fn read(mut r: ureq::http::Response<ureq::Body>) -> Result<Vec<u8>> {
        let mut v = vec![];
        r.body_mut().as_reader().read_to_end(&mut v)?;
        Ok(v)
    }

    /// Retry transient failures (server restart, network blip, 5xx such as the 503 during
    /// maintenance) for about five minutes; client errors (4xx) fail at once.
    pub(super) fn retry<T>(&self, what: &str, mut f: impl FnMut() -> std::result::Result<T, ureq::Error>) -> Result<T> {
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

    pub(super) fn poll(&self, start: bool, probation: bool) -> Result<Option<Command>> {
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
pub(super) fn health() -> Health {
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
