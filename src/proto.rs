//! Messages between server and agent. Commands are a closed set: the agent never runs
//! arbitrary shell strings coming from the server.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    Backup(BackupJob),
    /// Restore entries (fetched from /api/agent/job/<job>/entries) below `target`
    /// ("" = original location). overwrite: skip | overwrite | rename
    Restore {
        job: i64,
        target: String,
        overwrite: String,
        /// download limit in kbit/s, 0 = unlimited
        #[serde(default)]
        bwlimit_kbit: u64,
        /// only report what would be restored (agents before 0.5.0 would restore for real:
        /// the server refuses dry runs for them)
        #[serde(default)]
        dry_run: bool,
        /// do not restore owner, permissions and extended attributes
        #[serde(default)]
        no_meta: bool,
        /// the backup recorded ACLs: remove ACLs a restored file inherits that it did not have
        #[serde(default)]
        strip_acls: bool,
        /// chunk id key (`ChunkIds::to_wire`), "" = plain ids
        #[serde(default)]
        chunk_ids: String,
        /// continue an interrupted restore: files already restored identically are skipped
        #[serde(default)]
        resume: bool,
    },
    /// Load a database dump (entries endpoint returns exactly one file) into a container
    /// ("" = native service on the host).
    DbRestore {
        job: i64,
        engine: String,
        container: String,
        /// pgrestore: target database (must exist) and optionally one table ([schema.]table)
        #[serde(default)]
        database: String,
        #[serde(default)]
        table: String,
        #[serde(default)]
        chunk_ids: String,
    },
    Detect {
        job: i64,
    },
    Update {
        job: i64,
    },
    /// Upload the transaction logs spooled for these database containers as log manifest
    /// `snapshot_id` (point-in-time recovery).
    PitrUpload {
        job: i64,
        snapshot_id: String,
        containers: Vec<String>,
        #[serde(default)]
        chunk_ids: String,
    },
    /// Point-in-time restore: the entries endpoint returns the base (pg_basebackup tar or MySQL
    /// dump) first, then the log files. postgres: a data directory at `target` set up to
    /// recover until `time`; mysql: load into container `target`, replay binlogs until `time`.
    PitrRestore {
        job: i64,
        engine: String,
        target: String,
        /// unix seconds
        time: i64,
        #[serde(default)]
        chunk_ids: String,
    },
    /// Replace the agent key. The server accepts the old key until the agent uses the new one.
    RotateKey {
        job: i64,
        key: String,
    },
}

impl Command {
    pub fn job(&self) -> i64 {
        match self {
            Command::Backup(BackupJob { job, .. })
            | Command::Restore { job, .. }
            | Command::DbRestore { job, .. }
            | Command::PitrUpload { job, .. }
            | Command::PitrRestore { job, .. }
            | Command::Detect { job }
            | Command::Update { job }
            | Command::RotateKey { job, .. } => *job,
        }
    }
}

/// A backup run. Serialized like a struct variant of `Command` (same wire format as before).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct BackupJob {
    pub job: i64,
    pub snapshot_id: String,
    pub full: bool,
    pub includes: Vec<String>,
    pub excludes: Vec<String>,
    pub stop_services: Vec<String>,
    /// upload limit in kbit/s, 0 = unlimited
    #[serde(default)]
    pub bwlimit_kbit: u64,
    /// do not descend into other mounted filesystems below an include
    #[serde(default)]
    pub one_fs: bool,
    /// read from a btrfs/ZFS/LVM snapshot of each filesystem where possible
    #[serde(default)]
    pub fs_snapshot: bool,
    /// also dump each Postgres database on its own (pg_dump -Fc) for selective restores
    #[serde(default)]
    pub per_db_dumps: bool,
    /// chunk id key (`ChunkIds::to_wire`), "" = plain ids (repository format 1)
    #[serde(default)]
    pub chunk_ids: String,
    /// file name patterns (or absolute path patterns) never backed up: `*` and `?` wildcards
    #[serde(default)]
    pub ignore: Vec<String>,
    /// database containers with point-in-time recovery: their log streamers are started (others
    /// removed) and their dumps carry what log replay needs (base backup, binlog position)
    #[serde(default)]
    pub pitr: Vec<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Enroll {
    pub token: String,
    pub hostname: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct EnrollReply {
    pub host: String,
    pub key: String,
    /// Public key (hex) the server signs agent binaries with; pinned by the agent.
    #[serde(default)]
    pub sign_key: String,
}

/// Agent host facts sent with every poll (shown in the UI).
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Health {
    /// agent clock (unix seconds), compared with the server clock
    pub t: i64,
    pub load: [f64; 3],
    pub uptime: u64,
    pub disk_free: u64,
    pub disk_total: u64,
    pub mem_total: u64,
    pub mem_avail: u64,
    pub os: String,
    pub kernel: String,
    pub arch: String,
}

/// Parse "a.b.c" (anything after a "-" or "+" ignored) for version comparisons.
pub fn version(v: &str) -> (u32, u32, u32) {
    let core = v.split(['-', '+']).next().unwrap_or("");
    let mut p = core.split('.').map(|x| x.trim().parse::<u32>().unwrap_or(0));
    (p.next().unwrap_or(0), p.next().unwrap_or(0), p.next().unwrap_or(0))
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Progress {
    #[serde(default)]
    pub log: Vec<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub bytes_new: u64,
    /// bytes read from disk (or dumped) so far
    #[serde(default)]
    pub bytes_read: u64,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct ProgressReply {
    pub cancel: bool,
    /// current bandwidth limit of the job (bandwidth windows change it during a run)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bwlimit_kbit: Option<u64>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Finish {
    pub ok: bool,
    #[serde(default)]
    pub error: String,
    /// Free-form result (detected databases, restore counts, ...).
    #[serde(default)]
    pub result: serde_json::Value,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DbInfo {
    /// postgres | mysql | mongo | redis | sqlite
    pub engine: String,
    /// container name, "" for a native service
    pub container: String,
    /// how it is captured: dump | bgsave | sqlite-backup
    pub method: String,
    /// host path of the raw data directory excluded after a successful dump
    #[serde(default)]
    pub data_dir: String,
}

#[cfg(test)]
mod tests {
    #[test]
    fn versions() {
        use super::version;
        assert_eq!(version("0.5.0"), (0, 5, 0));
        assert!(version("0.4.0") < version("0.5.0"));
        assert!(version("0.10.1") > version("0.9.9"));
        assert_eq!(version(""), (0, 0, 0));
        assert_eq!(version("1.2.3-dev"), (1, 2, 3));
    }
}
