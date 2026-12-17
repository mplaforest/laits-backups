//! Directory index: remote walk, parsing, and the MariaDB store.

use mysql::prelude::Queryable;
use mysql::{Pool, PooledConn, TxOpts};

use crate::browse::SKIPPED_PATHS;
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
    conn: PooledConn,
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
    /// Open a pooled connection and create the tables if needed.
    pub fn connect(url: &str) -> Result<Store, String> {
        let pool = Pool::new(url).map_err(|e| format!("database url: {e}"))?;
        let conn = pool.get_conn().map_err(|e| format!("connecting to database: {e}"))?;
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
}
