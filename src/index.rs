//! Directory index: remote walk, parsing, and the MariaDB store.

use mysql::prelude::Queryable;
use mysql::{Conn, Opts, TxOpts};

use crate::browse::{self, SKIPPED_PATHS};
use crate::config::Server;
use crate::ssh;

/// One directory found by a walk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirRow {
    pub path: String,
    pub parent: String,
    /// Levels below the mount point; a direct child of the mount is 1.
    pub depth: u32,
}

/// Connection to the index database.
pub struct Store {
    conn: Conn,
}

const SCHEMA: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS dirs (
        server_id VARCHAR(64) NOT NULL,
        path_hash BINARY(32) NOT NULL,
        path MEDIUMTEXT NOT NULL,
        parent_hash BINARY(32) NOT NULL,
        mount MEDIUMTEXT NOT NULL,
        depth INT NOT NULL,
        first_seen BIGINT NOT NULL,
        last_seen BIGINT NOT NULL,
        gone_at BIGINT NULL,
        PRIMARY KEY (server_id, path_hash),
        KEY by_parent (server_id, parent_hash, gone_at)
    )",
    "CREATE TABLE IF NOT EXISTS mounts (
        server_id VARCHAR(64) NOT NULL,
        mount_hash BINARY(32) NOT NULL,
        mount MEDIUMTEXT NOT NULL,
        last_seen BIGINT NOT NULL,
        PRIMARY KEY (server_id, mount_hash)
    )",
    "CREATE TABLE IF NOT EXISTS scans (
        id BIGINT AUTO_INCREMENT PRIMARY KEY,
        server_id VARCHAR(64) NOT NULL,
        started_at BIGINT NOT NULL,
        finished_at BIGINT NOT NULL,
        status VARCHAR(16) NOT NULL,
        error TEXT NULL,
        dirs_seen BIGINT NOT NULL,
        KEY by_server (server_id, status, finished_at)
    )",
];

impl Store {
    /// Open one connection and create the tables if needed. A single connection
    /// per store keeps many concurrent listings within the server's limit.
    pub fn connect(url: &str) -> Result<Store, String> {
        let opts = Opts::from_url(url).map_err(|e| format!("database url: {e}"))?;
        let conn = Conn::new(opts).map_err(|e| format!("connecting to database: {e}"))?;
        let mut store = Store { conn };
        store.migrate()?;
        Ok(store)
    }

    pub fn migrate(&mut self) -> Result<(), String> {
        for stmt in SCHEMA {
            self.conn.query_drop(*stmt).map_err(|e| format!("creating table: {e}"))?;
        }
        Ok(())
    }

    /// Insert or refresh every row of one walk, all in one transaction. Rows
    /// that reappear get `gone_at` cleared.
    pub fn upsert_walk(
        &mut self,
        server_id: &str,
        mount: &str,
        dirs: &[DirRow],
        now: i64,
    ) -> Result<(), String> {
        let mut tx = self
            .conn
            .start_transaction(TxOpts::default())
            .map_err(|e| e.to_string())?;
        for d in dirs {
            tx.exec_drop(
                "INSERT INTO dirs
                   (server_id, path_hash, path, parent_hash, mount, depth, first_seen, last_seen, gone_at)
                 VALUES (?, UNHEX(SHA2(?, 256)), ?, UNHEX(SHA2(?, 256)), ?, ?, ?, ?, NULL)
                 ON DUPLICATE KEY UPDATE
                   last_seen = VALUES(last_seen), gone_at = NULL, mount = VALUES(mount)",
                (
                    server_id,
                    &d.path,
                    &d.path,
                    &d.parent,
                    mount,
                    d.depth,
                    now,
                    now,
                ),
            )
            .map_err(|e| format!("writing {}: {e}", d.path))?;
        }
        tx.commit().map_err(|e| e.to_string())
    }

    /// Mark rows under `mount` that were not refreshed by the current walk.
    pub fn mark_gone_under(&mut self, server_id: &str, mount: &str, now: i64) -> Result<(), String> {
        self.conn
            .exec_drop(
                "UPDATE dirs SET gone_at = ?
                 WHERE server_id = ? AND mount = ? AND gone_at IS NULL AND last_seen < ?",
                (now, server_id, mount, now),
            )
            .map_err(|e| e.to_string())
    }

    /// Present child directories of `parent`, sorted by path.
    pub fn children(&mut self, server_id: &str, parent: &str) -> Result<Vec<String>, String> {
        self.conn
            .exec(
                "SELECT path FROM dirs
                 WHERE server_id = ? AND parent_hash = UNHEX(SHA2(?, 256)) AND gone_at IS NULL
                 ORDER BY path",
                (server_id, parent),
            )
            .map_err(|e| e.to_string())
    }

    /// Note that `mount` was walked successfully, so the index covers it.
    pub fn record_mount(&mut self, server_id: &str, mount: &str, now: i64) -> Result<(), String> {
        self.conn
            .exec_drop(
                "INSERT INTO mounts (server_id, mount_hash, mount, last_seen)
                 VALUES (?, UNHEX(SHA2(?, 256)), ?, ?)
                 ON DUPLICATE KEY UPDATE last_seen = VALUES(last_seen)",
                (server_id, mount, mount, now),
            )
            .map_err(|e| e.to_string())
    }

    /// True once `record_mount` has been called for `mount` on this host.
    pub fn mount_indexed(&mut self, server_id: &str, mount: &str) -> Result<bool, String> {
        let found: Option<i64> = self
            .conn
            .exec_first(
                "SELECT 1 FROM mounts WHERE server_id = ? AND mount_hash = UNHEX(SHA2(?, 256))",
                (server_id, mount),
            )
            .map_err(|e| e.to_string())?;
        Ok(found.is_some())
    }

    /// Finish time of the most recent successful scan of this host.
    pub fn last_scan_ok(&mut self, server_id: &str) -> Result<Option<i64>, String> {
        let row: Option<Option<i64>> = self
            .conn
            .exec_first(
                "SELECT MAX(finished_at) FROM scans WHERE server_id = ? AND status = 'ok'",
                (server_id,),
            )
            .map_err(|e| e.to_string())?;
        Ok(row.flatten())
    }

    pub fn record_scan(
        &mut self,
        server_id: &str,
        started: i64,
        finished: i64,
        status: &str,
        error: Option<&str>,
        dirs_seen: u64,
    ) -> Result<(), String> {
        self.conn
            .exec_drop(
                "INSERT INTO scans (server_id, started_at, finished_at, status, error, dirs_seen)
                 VALUES (?, ?, ?, ?, ?, ?)",
                (server_id, started, finished, status, error, dirs_seen),
            )
            .map_err(|e| e.to_string())
    }
}

/// Take an exclusive lock on `path`. The lock is held for as long as the
/// returned file is open. Fails if another process holds it.
pub fn acquire_lock(path: &std::path::Path) -> Result<std::fs::File, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    }
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .map_err(|e| format!("opening {}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err("another laits-backupd is running".into()),
        Err(std::fs::TryLockError::Error(e)) => Err(format!("locking {}: {e}", path.display())),
    }
}

/// Remote command listing directories up to 4 levels below `mount`, staying on
/// that filesystem. Output is NUL-separated.
pub fn walk_command(mount: &str) -> String {
    format!(
        "find {} -xdev -mindepth 1 -maxdepth 4 -type d -print0",
        ssh::shell_quote(mount)
    )
}

/// Parse `find -print0` output for `mount` into rows, sorted by path.
pub fn parse_walk_output(mount: &str, out: &str) -> Vec<DirRow> {
    let mut rows: Vec<DirRow> = out
        .split('\0')
        .filter(|s| !s.is_empty())
        .filter(|p| is_under(mount, p) && !is_skipped(p))
        .map(|p| DirRow {
            path: p.to_string(),
            parent: parent_of(p),
            depth: depth_below(mount, p),
        })
        .collect();
    rows.sort_by(|a, b| a.path.cmp(&b.path));
    rows
}

/// True when `path` is `root` or lies beneath it, on a component boundary.
fn is_under(root: &str, path: &str) -> bool {
    if root == "/" {
        return path.starts_with('/');
    }
    path == root || (path.starts_with(root) && path.as_bytes().get(root.len()) == Some(&b'/'))
}

fn is_skipped(path: &str) -> bool {
    SKIPPED_PATHS
        .iter()
        .any(|s| path == *s || (path.starts_with(s) && path.as_bytes().get(s.len()) == Some(&b'/')))
}

fn parent_of(path: &str) -> String {
    match path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(i) => path[..i].to_string(),
    }
}

fn depth_below(mount: &str, path: &str) -> u32 {
    let rest = if mount == "/" { &path[1..] } else { &path[mount.len()..] };
    rest.split('/').filter(|c| !c.is_empty()).count() as u32
}

/// Outcome of one scan of a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScanStatus {
    Ok,
    Partial,
    Failed,
}

impl ScanStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ScanStatus::Ok => "ok",
            ScanStatus::Partial => "partial",
            ScanStatus::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScanReport {
    pub status: ScanStatus,
    pub dirs_seen: u64,
    pub error: Option<String>,
}

/// A walk is complete only when `find` exits 0. A non-zero exit (for example an
/// unreadable subdirectory) means rows beneath it may be missing, so they must
/// not be marked gone.
pub fn walk_complete(exit_code: Option<i32>) -> bool {
    exit_code == Some(0)
}

/// Scan every mount of `server` and record the result in `store`. `now` is
/// called at the start and at the end of the scan.
pub fn scan_server(store: &mut Store, server: &Server, now: impl Fn() -> i64) -> ScanReport {
    let started = now();
    let report = scan_mounts(store, server, started);
    let finished = now();
    if let Err(e) = store.record_scan(
        &server.id,
        started,
        finished,
        report.status.as_str(),
        report.error.as_deref(),
        report.dirs_seen,
    ) {
        eprintln!("recording scan of {}: {e}", server.name);
    }
    report
}

fn scan_mounts(store: &mut Store, server: &Server, now: i64) -> ScanReport {
    let mounts = match browse::list_mounts(server) {
        Ok(m) => m,
        Err(e) => {
            return ScanReport {
                status: ScanStatus::Failed,
                dirs_seen: 0,
                error: Some(e),
            };
        }
    };
    let walk = |mount: &str| ssh::run_remote_status(server, &walk_command(mount));
    scan_mounts_with(store, &server.id, mounts, &walk, now)
}

/// Walk each mount with `walk` and record the results. Split out from
/// `scan_server` so the partial-walk rules can be tested without a host.
pub fn scan_mounts_with(
    store: &mut Store,
    server_id: &str,
    mounts: Vec<String>,
    walk: &dyn Fn(&str) -> Result<ssh::RemoteRun, String>,
    now: i64,
) -> ScanReport {
    if mounts.is_empty() {
        return ScanReport {
            status: ScanStatus::Failed,
            dirs_seen: 0,
            error: Some("no mount points reported".into()),
        };
    }

    let mut dirs_seen = 0u64;
    let mut errors: Vec<String> = Vec::new();
    // Mounts whose walk returned a listing, complete or not.
    let mut listed_mounts = 0usize;
    for mount in &mounts {
        let run = match walk(mount) {
            Ok(run) => run,
            Err(e) => {
                errors.push(format!("{mount}: {e}"));
                continue;
            }
        };
        let rows = parse_walk_output(mount, &run.stdout);
        if let Err(e) = store.upsert_walk(server_id, mount, &rows, now) {
            errors.push(format!("{mount}: {e}"));
            continue;
        }
        // Rows present in this walk are kept; absent ones are only marked gone
        // when the walk finished cleanly.
        dirs_seen += rows.len() as u64;
        listed_mounts += 1;
        if let Err(e) = store.record_mount(server_id, mount, now) {
            errors.push(format!("{mount}: {e}"));
        }
        if walk_complete(run.exit_code) {
            if let Err(e) = store.mark_gone_under(server_id, mount, now) {
                errors.push(format!("{mount}: {e}"));
            }
        } else {
            errors.push(format!("{mount}: find exited with {:?}, not marking rows gone", run.exit_code));
        }
    }

    let status = if errors.is_empty() {
        ScanStatus::Ok
    } else if listed_mounts == 0 {
        ScanStatus::Failed
    } else {
        ScanStatus::Partial
    };
    let error = (!errors.is_empty()).then(|| errors.join("; "));
    ScanReport { status, dirs_seen, error }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walk_command_is_shell_safe_and_bounded() {
        let cmd = walk_command("/mnt/my share");
        assert_eq!(
            cmd,
            "find '/mnt/my share' -xdev -mindepth 1 -maxdepth 4 -type d -print0"
        );
    }

    #[test]
    fn parse_keeps_spaces_quotes_and_newlines_in_names() {
        let out = "/data/a b\0/data/it's\0/data/x\ny\0";
        let rows = parse_walk_output("/data", out);
        let paths: Vec<&str> = rows.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, vec!["/data/a b", "/data/it's", "/data/x\ny"]);
    }

    #[test]
    fn parse_computes_parent_and_depth() {
        let rows = parse_walk_output("/", "/usr\0/usr/local\0/usr/local/bin\0");
        assert_eq!(rows[2].parent, "/usr/local");
        assert_eq!(rows[2].depth, 3);
        assert_eq!(rows[0].parent, "/");
        assert_eq!(rows[0].depth, 1);
    }

    #[test]
    fn parse_drops_skipped_and_out_of_mount_paths() {
        let rows = parse_walk_output("/", "/proc\0/proc/1\0/sys\0/home\0");
        let paths: Vec<&str> = rows.iter().map(|r| r.path.as_str()).collect();
        assert_eq!(paths, vec!["/home"]);
    }

    #[test]
    fn second_lock_is_refused_while_first_is_held() {
        let dir = std::env::temp_dir().join(format!("laits-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lock");
        let first = acquire_lock(&path).unwrap();
        assert!(acquire_lock(&path).is_err());
        drop(first);
        assert!(acquire_lock(&path).is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod scan_status_tests {
    use super::*;

    #[test]
    fn only_exit_zero_is_a_complete_walk() {
        assert!(walk_complete(Some(0)));
        assert!(!walk_complete(Some(1)));
        assert!(!walk_complete(None));
    }
}
