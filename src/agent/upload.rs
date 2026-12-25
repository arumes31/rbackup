//! Chunk upload: content-defined chunking in the walking thread, existence checks,
//! compression and uploads in a few worker threads (high-latency links stay busy).

use super::Client;
use crate::repo::{ChunkIds, hash_hex};
use anyhow::{Result, anyhow};
use std::collections::HashSet;
use std::fs;
use std::io::{Read, Seek};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const MIN_CHUNK: u32 = 256 * 1024;
pub const AVG_CHUNK: u32 = 1024 * 1024;
pub const MAX_CHUNK: u32 = 4 * 1024 * 1024;
const IN_MEMORY: u64 = 16 * 1024 * 1024;
const BATCH_CHUNKS: usize = 512;

/// Byte counters and the cancel flag of a running job, shared by the walk, the upload workers
/// and the reporter thread (which reports progress even while one huge file is being read).
#[derive(Default)]
pub struct Live {
    pub read: AtomicU64,
    pub new: AtomicU64,
    pub cancel: AtomicBool,
    /// the job's bandwidth limiter; the reporter applies limit changes from the server to it
    pub limiter: std::sync::OnceLock<Arc<Limiter>>,
}

impl Live {
    pub fn cancelled(&self) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            anyhow::bail!("cancelled by user");
        }
        Ok(())
    }
}

/// MemAvailable in bytes (0 when unknown).
fn mem_available() -> u64 {
    fs::read_to_string("/proc/meminfo")
        .unwrap_or_default()
        .lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))
        .and_then(|v| v.split_whitespace().next()?.parse::<u64>().ok())
        .map(|kib| kib * 1024)
        .unwrap_or(0)
}

/// (workers, batch bytes) for the memory this host has free: memory in flight stays below
/// about (workers + 2) batches. Small VPSes (under 1 GiB) otherwise swap during backups.
pub fn sizing(avail: u64) -> (usize, usize) {
    let batch = ((avail / 40) as usize).clamp(2 << 20, 16 << 20);
    let workers = if avail != 0 && avail < 768 << 20 { 1 } else { 3 };
    (workers, batch)
}

type Batch = Vec<(String, Vec<u8>)>;

/// Bandwidth limit shared by all transfers of a job. The rate can change during the run
/// (bandwidth windows); 0 = unlimited.
pub struct Limiter {
    bytes_per_sec: AtomicU64,
    next: Mutex<Instant>,
}

impl Limiter {
    pub fn new(kbit: u64) -> Arc<Limiter> {
        Arc::new(Limiter {
            bytes_per_sec: AtomicU64::new(kbit.saturating_mul(125)),
            next: Mutex::new(Instant::now()),
        })
    }

    pub fn kbit(&self) -> u64 {
        self.bytes_per_sec.load(Ordering::Relaxed) / 125
    }

    pub fn set_kbit(&self, kbit: u64) {
        self.bytes_per_sec.store(kbit.saturating_mul(125), Ordering::Relaxed);
    }

    /// Seconds `bytes` take at the current rate (0 when unlimited).
    fn cost(&self, bytes: usize) -> Duration {
        match self.bytes_per_sec.load(Ordering::Relaxed) {
            0 => Duration::ZERO,
            r => Duration::from_secs_f64(bytes as f64 / r as f64),
        }
    }

    /// Like `take`, but returns early (Err) when the job is cancelled.
    pub fn take_or_cancel(&self, bytes: usize, live: &Live) -> Result<()> {
        let until = self.reserve(bytes);
        while Instant::now() < until {
            live.cancelled()?;
            std::thread::sleep((until - Instant::now()).min(Duration::from_millis(250)));
        }
        Ok(())
    }

    fn reserve(&self, bytes: usize) -> Instant {
        let mut next = self.next.lock().unwrap_or_else(|p| p.into_inner());
        let start = (*next).max(Instant::now());
        *next = start + self.cost(bytes);
        *next
    }

    /// Reserve `bytes` of the budget and sleep until the reservation has been "paid", so even a
    /// single transfer cannot exceed the limit on average.
    pub fn take(&self, bytes: usize) {
        let wait = {
            let mut next = self.next.lock().unwrap_or_else(|p| p.into_inner());
            let now = Instant::now();
            let start = (*next).max(now);
            *next = start + self.cost(bytes);
            next.saturating_duration_since(now)
        };
        if !wait.is_zero() {
            std::thread::sleep(wait);
        }
    }
}

/// zstd with a cheap sample first: data that does not shrink (media, archives, encrypted
/// files) is stored with the fastest level instead of spending CPU on it.
pub fn compress(data: &[u8]) -> Result<Vec<u8>> {
    let level = if data.len() >= 64 * 1024 {
        let sample = &data[..32 * 1024];
        let z = zstd::bulk::compress(sample, 1)?;
        if z.len() * 100 >= sample.len() * 97 { -5 } else { 3 }
    } else {
        3
    };
    Ok(zstd::bulk::compress(data, level)?)
}

pub struct Uploader {
    pub known: HashSet<String>,
    pending: Batch,
    pending_bytes: usize,
    pub bytes_read: u64,
    live: Arc<Live>,
    batch_bytes: usize,
    tx: Option<SyncSender<Batch>>,
    done: Receiver<Result<()>>,
    sent: usize,
    finished: usize,
    workers: Vec<std::thread::JoinHandle<()>>,
    /// first worker error: every later add/flush fails too, so the snapshot is never sent
    failed: Option<String>,
    /// how chunk ids are computed (keyed from repository format 2 on)
    pub ids: ChunkIds,
}

impl Uploader {
    pub fn new(c: &Client, limit: Option<Arc<Limiter>>, live: Arc<Live>) -> Uploader {
        Self::with_sizing(c, limit, live, sizing(mem_available()))
    }

    pub fn with_sizing(c: &Client, limit: Option<Arc<Limiter>>, live: Arc<Live>, (nworkers, batch_bytes): (usize, usize)) -> Uploader {
        let (tx, rx) = sync_channel::<Batch>(1);
        let rx = Arc::new(Mutex::new(rx));
        let (dtx, done) = channel();
        let workers = (0..nworkers)
            .map(|_| {
                let (c, rx, dtx, lv, lim) = (c.clone(), rx.clone(), dtx.clone(), live.clone(), limit.clone());
                std::thread::spawn(move || {
                    loop {
                        let next = rx.lock().unwrap_or_else(|p| p.into_inner()).recv();
                        let Ok(batch) = next else { break };
                        if dtx.send(upload_batch(&c, batch, &lv, lim.as_deref())).is_err() {
                            break;
                        }
                    }
                })
            })
            .collect();
        Uploader {
            known: HashSet::new(),
            pending: vec![],
            pending_bytes: 0,
            bytes_read: 0,
            live,
            batch_bytes,
            tx: Some(tx),
            done,
            sent: 0,
            finished: 0,
            workers,
            failed: None,
            ids: ChunkIds::Plain,
        }
    }

    pub fn bytes_new(&self) -> u64 {
        self.live.new.load(Ordering::Relaxed)
    }

    pub fn add(&mut self, h: &str, data: Vec<u8>) -> Result<()> {
        if let Some(e) = &self.failed {
            return Err(anyhow!("upload failed earlier: {e}"));
        }
        self.live.cancelled()?;
        self.bytes_read += data.len() as u64;
        self.live.read.store(self.bytes_read, Ordering::Relaxed);
        if !self.known.insert(h.to_string()) {
            return Ok(());
        }
        self.pending_bytes += data.len();
        self.pending.push((h.to_string(), data));
        if self.pending_bytes >= self.batch_bytes || self.pending.len() >= BATCH_CHUNKS {
            self.send_batch()?;
        }
        Ok(())
    }

    /// Collect finished batches without blocking; the first worker error fails the backup.
    fn reap(&mut self, block: bool) -> Result<()> {
        loop {
            let r = if block {
                self.done.recv().map_err(|_| anyhow!("upload workers stopped"))?
            } else {
                match self.done.try_recv() {
                    Ok(r) => r,
                    Err(_) => return Ok(()),
                }
            };
            self.finished += 1;
            if let Err(e) = r {
                self.failed.get_or_insert_with(|| format!("{e:#}"));
                return Err(e);
            }
            if block {
                return Ok(());
            }
        }
    }

    fn send_batch(&mut self) -> Result<()> {
        self.reap(false)?;
        if self.pending.is_empty() {
            return Ok(());
        }
        let batch = std::mem::take(&mut self.pending);
        self.pending_bytes = 0;
        let tx = self.tx.clone().ok_or_else(|| anyhow!("uploader closed"))?;
        // A full queue (slow link, bandwidth limit) must not hide a cancel.
        let mut batch = batch;
        loop {
            match tx.try_send(batch) {
                Ok(()) => break,
                Err(std::sync::mpsc::TrySendError::Full(b)) => {
                    self.live.cancelled()?;
                    self.reap(false)?;
                    batch = b;
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => return Err(anyhow!("upload workers stopped")),
            }
        }
        self.sent += 1;
        Ok(())
    }

    /// Upload everything queued and wait until the server has it.
    pub fn flush(&mut self) -> Result<()> {
        self.send_batch()?;
        while self.finished < self.sent {
            self.reap(true)?;
        }
        match &self.failed {
            Some(e) => Err(anyhow!("upload failed: {e}")),
            None => Ok(()),
        }
    }

    /// Chunk a stream; returns (chunk hashes, whole-content hash, size).
    pub fn stream(&mut self, r: impl Read) -> Result<(Vec<String>, String, u64)> {
        let mut chunks = vec![];
        let mut hasher = blake3::Hasher::new();
        let mut size = 0u64;
        for ch in fastcdc::v2020::StreamCDC::new(r, MIN_CHUNK as usize, AVG_CHUNK as usize, MAX_CHUNK as usize) {
            let ch = ch.map_err(|e| anyhow!("read: {e:?}"))?;
            hasher.update(&ch.data);
            size += ch.data.len() as u64;
            let h = self.ids.of(&ch.data);
            self.add(&h, ch.data)?;
            chunks.push(h);
        }
        Ok((chunks, hasher.finalize().to_hex().to_string(), size))
    }

    /// Chunk an in-memory buffer. StreamCDC allocates a zeroed max-chunk buffer per stream,
    /// which dominates the cost of many small files, so files up to IN_MEMORY are read whole.
    pub fn bytes(&mut self, data: &[u8]) -> Result<(Vec<String>, String, u64)> {
        let mut chunks = vec![];
        for c in fastcdc::v2020::FastCDC::new(data, MIN_CHUNK as usize, AVG_CHUNK as usize, MAX_CHUNK as usize) {
            let part = &data[c.offset..c.offset + c.length];
            let h = self.ids.of(part);
            self.add(&h, part.to_vec())?;
            chunks.push(h);
        }
        Ok((chunks, hash_hex(data), data.len() as u64))
    }

    /// Chunk a whole open file, in memory when it is small.
    pub fn file(&mut self, mut f: fs::File) -> Result<(Vec<String>, String, u64)> {
        f.rewind()?; // on Windows reading at an offset moves the position
        if f.metadata()?.len() <= IN_MEMORY {
            let mut data = vec![];
            (&f).take(IN_MEMORY + 1).read_to_end(&mut data)?;
            if data.len() as u64 <= IN_MEMORY {
                return self.bytes(&data);
            }
            f.rewind()?;
        }
        self.stream(f)
    }
}

impl Drop for Uploader {
    fn drop(&mut self) {
        self.tx = None; // workers finish their current batch and exit
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

/// One batch: ask which chunks the server lacks, upload those in one request
/// ([64 hex hash][u32 BE length][zstd bytes]...).
fn upload_batch(c: &Client, batch: Batch, live: &Live, limit: Option<&Limiter>) -> Result<()> {
    live.cancelled()?; // queued batches of a cancelled job are dropped
    let hashes: Vec<&String> = batch.iter().map(|(h, _)| h).collect();
    let missing: HashSet<String> = c.post_json("/api/agent/missing", &hashes)?;
    let mut body = vec![];
    for (h, data) in &batch {
        if missing.contains(h) {
            let z = compress(data)?;
            body.extend_from_slice(h.as_bytes());
            body.extend_from_slice(&(z.len() as u32).to_be_bytes());
            body.extend_from_slice(&z);
        }
    }
    if !body.is_empty() {
        if let Some(l) = limit {
            l.take_or_cancel(body.len(), live)?;
        }
        c.send_bytes("POST", "/api/agent/chunks", &body)?;
        live.new.fetch_add(body.len() as u64, Ordering::Relaxed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(n: usize) -> Vec<u8> {
        let mut x: u32 = 1;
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
    fn in_memory_and_streamed_chunking_agree() {
        let c = Client::new("http://127.0.0.1:9", "");
        // fixed sizing: on a host with little free memory a smaller batch would try to upload
        let mut up = Uploader::with_sizing(&c, None, Arc::default(), (1, 64 << 20));
        let data = noise(12 << 20);
        let a = up.bytes(&data).unwrap();
        let b = up.stream(&data[..]).unwrap();
        assert_eq!(a, b);
        assert!(a.0.len() > 3, "expected several chunks");
    }

    #[test]
    fn memory_sizing() {
        assert_eq!(sizing(120 << 20), (1, 3 << 20)); // 838 MB VPS with little free memory
        assert_eq!(sizing(8 << 30), (3, 16 << 20));
        assert_eq!(sizing(0), (3, 2 << 20)); // unknown: small batches, normal workers
    }

    #[test]
    fn cancel_stops_the_walk() {
        let c = Client::new("http://127.0.0.1:9", "");
        let live: Arc<Live> = Arc::default();
        let mut up = Uploader::with_sizing(&c, None, live.clone(), (1, 64 << 20));
        up.add(&hash_hex(b"a"), b"a".to_vec()).unwrap();
        live.cancel.store(true, Ordering::Relaxed);
        assert!(up.add(&hash_hex(b"b"), b"b".to_vec()).is_err());
    }

    #[test]
    fn compression_round_trips_and_skips_noise() {
        let text = b"the same line again and again\n".repeat(10_000);
        let z = compress(&text).unwrap();
        assert!(z.len() < text.len() / 10);
        assert_eq!(zstd::decode_all(&z[..]).unwrap(), text);
        let n = noise(1 << 20);
        let z = compress(&n).unwrap();
        assert_eq!(zstd::decode_all(&z[..]).unwrap(), n);
        assert!(z.len() <= n.len() + 1024);
    }

    #[test]
    fn limiter_paces() {
        let l = Limiter::new(800); // 100 kB/s
        let t = Instant::now();
        for _ in 0..3 {
            l.take(10_000); // 0.1 s each, also the first
        }
        let e = t.elapsed();
        assert!(e >= Duration::from_millis(280) && e < Duration::from_secs(2), "{e:?}");
        // unlimited, and a rate change applies to the next transfer
        let t = Instant::now();
        l.set_kbit(0);
        l.take(100_000_000);
        assert!(t.elapsed() < Duration::from_millis(300), "{:?}", t.elapsed());
        assert_eq!(Limiter::new(0).kbit(), 0);
        // a cancel ends a long wait early
        let slow = Limiter::new(8); // 1 kB/s
        let live = Live::default();
        live.cancel.store(true, Ordering::Relaxed);
        let t = Instant::now();
        assert!(slow.take_or_cancel(1_000_000, &live).is_err());
        assert!(t.elapsed() < Duration::from_secs(1));
    }
}
