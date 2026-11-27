//! Chunk upload: content-defined chunking in the walking thread, existence checks,
//! compression and uploads in a few worker threads (high-latency links stay busy).

use super::Client;
use crate::repo::hash_hex;
use anyhow::{Result, anyhow};
use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, channel, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const MIN_CHUNK: u32 = 256 * 1024;
pub const AVG_CHUNK: u32 = 1024 * 1024;
pub const MAX_CHUNK: u32 = 4 * 1024 * 1024;
const IN_MEMORY: u64 = 16 * 1024 * 1024;
const WORKERS: usize = 3;
/// A batch is one existence check plus one upload request. Memory in flight stays below
/// about (WORKERS + 2) batches.
const BATCH_BYTES: usize = 16 << 20;
const BATCH_CHUNKS: usize = 512;

type Batch = Vec<(String, Vec<u8>)>;

/// Bandwidth limit shared by all transfers of a job.
pub struct Limiter {
    bytes_per_sec: f64,
    next: Mutex<Instant>,
}

impl Limiter {
    pub fn new(kbit: u64) -> Option<Arc<Limiter>> {
        (kbit > 0).then(|| {
            Arc::new(Limiter {
                bytes_per_sec: kbit as f64 * 125.0,
                next: Mutex::new(Instant::now()),
            })
        })
    }

    /// Reserve `bytes` of the budget and sleep until the reservation has been "paid", so even a
    /// single transfer cannot exceed the limit on average.
    pub fn take(&self, bytes: usize) {
        let wait = {
            let mut next = self.next.lock().unwrap_or_else(|p| p.into_inner());
            let now = Instant::now();
            let start = (*next).max(now);
            *next = start + Duration::from_secs_f64(bytes as f64 / self.bytes_per_sec);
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
    bytes_new: Arc<AtomicU64>,
    tx: Option<SyncSender<Batch>>,
    done: Receiver<Result<()>>,
    sent: usize,
    finished: usize,
    workers: Vec<std::thread::JoinHandle<()>>,
    /// first worker error: every later add/flush fails too, so the snapshot is never sent
    failed: Option<String>,
}

impl Uploader {
    pub fn new(c: &Client, limit: Option<Arc<Limiter>>) -> Uploader {
        let (tx, rx) = sync_channel::<Batch>(1);
        let rx = Arc::new(Mutex::new(rx));
        let (dtx, done) = channel();
        let bytes_new = Arc::new(AtomicU64::new(0));
        let workers = (0..WORKERS)
            .map(|_| {
                let (c, rx, dtx, bn, lim) = (c.clone(), rx.clone(), dtx.clone(), bytes_new.clone(), limit.clone());
                std::thread::spawn(move || {
                    loop {
                        let next = rx.lock().unwrap_or_else(|p| p.into_inner()).recv();
                        let Ok(batch) = next else { break };
                        if dtx.send(upload_batch(&c, batch, &bn, lim.as_deref())).is_err() {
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
            bytes_new,
            tx: Some(tx),
            done,
            sent: 0,
            finished: 0,
            workers,
            failed: None,
        }
    }

    pub fn bytes_new(&self) -> u64 {
        self.bytes_new.load(Ordering::Relaxed)
    }

    pub fn add(&mut self, h: &str, data: Vec<u8>) -> Result<()> {
        if let Some(e) = &self.failed {
            return Err(anyhow!("upload failed earlier: {e}"));
        }
        self.bytes_read += data.len() as u64;
        if !self.known.insert(h.to_string()) {
            return Ok(());
        }
        self.pending_bytes += data.len();
        self.pending.push((h.to_string(), data));
        if self.pending_bytes >= BATCH_BYTES || self.pending.len() >= BATCH_CHUNKS {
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
        let tx = self.tx.as_ref().ok_or_else(|| anyhow!("uploader closed"))?;
        tx.send(batch).map_err(|_| anyhow!("upload workers stopped"))?;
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
        for ch in fastcdc::v2020::StreamCDC::new(r, MIN_CHUNK, AVG_CHUNK, MAX_CHUNK) {
            let ch = ch.map_err(|e| anyhow!("read: {e:?}"))?;
            hasher.update(&ch.data);
            size += ch.data.len() as u64;
            let h = hash_hex(&ch.data);
            self.add(&h, ch.data)?;
            chunks.push(h);
        }
        Ok((chunks, hasher.finalize().to_hex().to_string(), size))
    }

    /// Chunk an in-memory buffer. StreamCDC allocates a zeroed max-chunk buffer per stream,
    /// which dominates the cost of many small files, so files up to IN_MEMORY are read whole.
    pub fn bytes(&mut self, data: &[u8]) -> Result<(Vec<String>, String, u64)> {
        let mut chunks = vec![];
        for c in fastcdc::v2020::FastCDC::new(data, MIN_CHUNK, AVG_CHUNK, MAX_CHUNK) {
            let part = &data[c.offset..c.offset + c.length];
            let h = hash_hex(part);
            self.add(&h, part.to_vec())?;
            chunks.push(h);
        }
        Ok((chunks, hash_hex(data), data.len() as u64))
    }

    /// Chunk a file, in memory when it is small.
    pub fn file(&mut self, p: &Path) -> Result<(Vec<String>, String, u64)> {
        let f = fs::File::open(p)?;
        if f.metadata()?.len() <= IN_MEMORY {
            let mut data = vec![];
            (&f).take(IN_MEMORY + 1).read_to_end(&mut data)?;
            if data.len() as u64 <= IN_MEMORY {
                return self.bytes(&data);
            }
        }
        self.stream(fs::File::open(p)?)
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
fn upload_batch(c: &Client, batch: Batch, bytes_new: &AtomicU64, limit: Option<&Limiter>) -> Result<()> {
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
            l.take(body.len());
        }
        c.send_bytes("POST", "/api/agent/chunks", &body)?;
        bytes_new.fetch_add(body.len() as u64, Ordering::Relaxed);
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
        let mut up = Uploader::new(&c, None);
        let data = noise(12 << 20);
        let a = up.bytes(&data).unwrap();
        let b = up.stream(&data[..]).unwrap();
        assert_eq!(a, b);
        assert!(a.0.len() > 3, "expected several chunks");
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
        let l = Limiter::new(800).unwrap(); // 100 kB/s
        let t = Instant::now();
        for _ in 0..3 {
            l.take(10_000); // 0.1 s each, also the first
        }
        let e = t.elapsed();
        assert!(e >= Duration::from_millis(280) && e < Duration::from_secs(2), "{e:?}");
        assert!(Limiter::new(0).is_none());
    }
}
