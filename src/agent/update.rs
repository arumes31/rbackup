use super::*;

#[cfg(unix)]
pub(super) const UPDATE_STATE: &str = "/var/lib/rbackup/update.json";
#[cfg(windows)]
pub(super) const UPDATE_STATE: &str = "C:/ProgramData/rbackup/state/update.json";

/// Download, verify and install the server's agent build. The running agent then exits and
/// the service manager starts the new binary.
pub(super) fn self_update(c: &Client, rep: &mut Reporter) -> Result<serde_json::Value> {
    let (arch, os) = (std::env::consts::ARCH, std::env::consts::OS);
    let bin = c.get(&format!("/agent/binary?arch={arch}&os={os}"))?;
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
    let sig = String::from_utf8(c.get(&format!("/agent/binary.sig?arch={arch}&os={os}"))?)?;
    verify_binary(&cfg.sign_key, &bin, sig.trim())?;
    rep.log(format!("downloaded {} bytes, signature ok", bin.len()));

    let exe = std::env::current_exe()?;
    let tmp = exe.with_extension("new");
    let res = (|| -> Result<String> {
        fs::write(&tmp, &bin)?;
        plat::set_mode(&tmp, 0o755)?;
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
    fs::create_dir_all(STATE_DIR)?;
    fs::write(UPDATE_STATE, "0")?;
    plat::replace_exe(&tmp, &exe, &exe.with_extension("old"))?;
    Ok(serde_json::json!({"version": version}))
}

/// Run `bin arg` with a deadline (a hanging candidate must not block the agent forever).
pub(super) fn run_bounded(bin: &Path, arg: &str, limit: Duration) -> Result<std::process::Output> {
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
pub(super) fn update_probation(exe: &Path) {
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

pub(super) fn confirm_update(exe: &Path) {
    if fs::remove_file(UPDATE_STATE).is_ok() {
        let _ = fs::remove_file(exe.with_extension("old"));
        eprintln!("update to {} confirmed", env!("CARGO_PKG_VERSION"));
    }
}
