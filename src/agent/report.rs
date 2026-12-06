use super::*;

/// Log lines and status waiting for the reporter thread.
#[derive(Default)]
pub(super) struct Pending {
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

pub(super) fn send_progress(c: &Client, job: i64, live: &upload::Live, pending: &std::sync::Mutex<Pending>) {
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
        Ok(r) => {
            if r.cancel {
                live.cancel.store(true, Ordering::Relaxed);
            }
            if let (Some(k), Some(l)) = (r.bwlimit_kbit, live.limiter.get())
                && l.kbit() != k
            {
                l.set_kbit(k);
                p_log(
                    pending,
                    if k == 0 {
                        "bandwidth limit lifted".into()
                    } else {
                        format!("bandwidth limit now {k} kbit/s")
                    },
                );
            }
        }
        Err(e) => eprintln!("progress: {e:#}"),
    }
}

fn p_log(pending: &std::sync::Mutex<Pending>, s: String) {
    pending.lock().unwrap_or_else(|e| e.into_inner()).log.push(s);
}

impl Reporter {
    pub(super) fn new(c: &Client, job: i64) -> Self {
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
    pub(super) fn log(&mut self, s: impl Into<String>) {
        let s = s.into();
        eprintln!("job {}: {s}", self.job);
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).log.push(s);
    }
    /// Status setter usable while the job thread is busy elsewhere (e.g. inside a writer).
    pub(super) fn status_setter(&self) -> impl Fn(String) + use<> {
        let p = self.pending.clone();
        move |s| p.lock().unwrap_or_else(|e| e.into_inner()).status = s
    }
    /// Time to refresh the status text (formatting it for every file would be wasted work).
    pub(super) fn due(&self) -> bool {
        self.last.elapsed() >= Duration::from_secs(2)
    }
    /// Final byte counts for the last report (sent when the job finishes).
    pub(super) fn totals(&mut self, bytes_new: u64, bytes_read: u64) {
        use std::sync::atomic::Ordering;
        // fetch_max: upload workers add to these concurrently; an older value must not win
        self.live.new.fetch_max(bytes_new, Ordering::Relaxed);
        self.live.read.fetch_max(bytes_read, Ordering::Relaxed);
    }
    /// Update status and counters; Err when the job was cancelled.
    pub(super) fn tick(&mut self, status: String, bytes_new: u64, bytes_read: u64) -> Result<()> {
        self.last = Instant::now();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).status = status;
        self.totals(bytes_new, bytes_read);
        self.live.cancelled()
    }
    /// Stop the thread and send what is left; true when the job was cancelled.
    pub(super) fn flush(&mut self) -> bool {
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
