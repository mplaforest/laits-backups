# Directory Index Daemon Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Store directory listings for each connected host in a local MariaDB database, refreshed by a daemon, so the backup picker reads from the database instead of querying hosts live.

**Architecture:** The crate becomes a library (`src/lib.rs`) shared by the GUI binary (`src/main.rs`) and a new daemon binary (`src/bin/laits-backupd.rs`). A new `index` module builds the remote walk command, parses its output, and reads and writes the database. The picker reads children from `index` when the path is within depth 4 and the host has been scanned, and otherwise runs the existing live `find`.

**Tech Stack:** Rust 2024, `mysql` crate (28.x, pure Rust client), MariaDB 11.8 on localhost, existing `eframe`/`egui` GUI, OpenSSH client via `std::process::Command`.

**Spec:** `docs/superpowers/specs/2026-12-17-directory-index-design.md`

## Global Constraints

- Linux targets only; no Windows code paths.
- Index depth is exactly 4 levels, counted from each mount point (`find -maxdepth 4` relative to the mount).
- Skipped paths: `/proc`, `/sys`, `/dev`, `/run` (`browse::SKIPPED_PATHS`), and the pseudo-filesystem types already excluded by `browse::list_mounts`.
- Walks use `find -xdev`; directories only (`-type d`).
- Scan interval default: 60 minutes.
- Database: `laits_backup` on `localhost`, user `laits_backup`, only that database's privileges.
- Database credentials live in `~/.config/laits-backup/db.conf`, mode 0600. Never in `servers.json`.
- A directory row is marked gone only after a walk of its mount exits successfully. A failed or partial walk never marks rows gone.
- Single daemon instance, enforced by an exclusive lock on `~/.config/laits-backup/laits-backupd.lock`.

## Review Focus

1. Directory names containing spaces, quotes, newlines, or non-ASCII characters — must be indexed and returned exactly, with no shell or SQL breakage.
2. Paths longer than 255 characters — must be stored and retrieved intact (no `VARCHAR(255)` truncation).
3. Host unreachable or `find` failing mid-walk — previously indexed rows must survive; the scan is recorded as `failed` or `partial`.
4. A directory deleted and later recreated — its row must come back as present (`gone_at` cleared), not be duplicated.
5. The GUI started while MariaDB is down or `db.conf` is missing — the picker must still work through live listing.

Each line above has its test in the task that owns the code.

---

### Task 1: Split the crate into a library and the GUI binary

**Files:**
- Create: `src/lib.rs`
- Modify: `src/main.rs`
- Modify: `Cargo.toml`

**Interfaces:**
- Consumes: existing modules `app`, `browse`, `config`, `ssh`.
- Produces: library modules `pub mod browse; pub mod config; pub mod ssh; pub mod index;` (`index` is an empty placeholder until Task 2). The `app` module stays binary-only and is declared in `main.rs`.

- [ ] **Step 1: Write the failing test**

Create `tests/lib_exports.rs`:

```rust
#[test]
fn library_exposes_browse_and_config() {
    let _ = laits_backup::browse::SKIPPED_PATHS;
    let _ = laits_backup::config::config_dir();
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --test lib_exports`
Expected: FAIL with "unresolved import `laits_backup`" (no library target yet).

- [ ] **Step 3: Implement the library target**

`src/lib.rs` declares `pub mod browse; pub mod config; pub mod ssh; pub mod index;`. `src/index.rs` is a placeholder containing only a module doc comment. In `src/main.rs`, replace `mod browse; mod config; mod ssh;` with `use laits_backup::{browse, config, ssh};`, and keep `mod app;`. In `src/app.rs`, change `use crate::browse` and `use crate::config`/`crate::ssh` paths to `laits_backup::...` as needed. `Cargo.toml` needs no change: the package name `laits-backup` maps the library to `laits_backup`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test`
Expected: all pre-existing unit tests (5 pass, 1 ignored) plus `library_exposes_browse_and_config` pass.

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml src/lib.rs src/index.rs src/main.rs src/app.rs tests/lib_exports.rs
git commit -m "Split crate into library and GUI binary"
```

---

### Task 2: Walk command and output parser

**Files:**
- Modify: `src/index.rs`
- Test: unit tests inside `src/index.rs`

**Interfaces:**
- Consumes: `ssh::shell_quote(&str) -> String`, `browse::SKIPPED_PATHS`.
- Produces:
  - `pub fn walk_command(mount: &str) -> String`
  - `pub struct DirRow { pub path: String, pub parent: String, pub depth: u32 }`
  - `pub fn parse_walk_output(mount: &str, out: &str) -> Vec<DirRow>`

- [ ] **Step 1: Write the failing tests**

```rust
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
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test index::`
Expected: FAIL with "cannot find function `walk_command`".

- [ ] **Step 3: Implement**

- `walk_command`: `format!("find {} -xdev -mindepth 1 -maxdepth 4 -type d -print0", ssh::shell_quote(mount))`.
- `parse_walk_output`: split on `\0`, drop empty items, drop any path equal to or under a `SKIPPED_PATHS` entry, drop paths not under `mount` (for `mount == "/"` any absolute path qualifies). `depth` is the number of components below `mount`, where a direct child of `mount` has depth 1. `parent` is the path with its last component removed; for a direct child of `/`, the parent is `/`. Sort the result by path.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test index::`
Expected: 4 tests pass.

- [ ] **Step 5: Commit**

```bash
git add src/index.rs
git commit -m "Add walk command and output parser for directory index"
```

---

### Task 3: Database configuration file

**Files:**
- Modify: `src/config.rs`
- Test: unit tests in `src/config.rs`

**Interfaces:**
- Consumes: `config_dir()`.
- Produces:
  - `pub struct DbConfig { pub url: String, pub interval_minutes: u64 }`
  - `pub fn db_config_path() -> PathBuf` (returns `config_dir().join("db.conf")`)
  - `pub fn parse_db_conf(text: &str) -> Result<DbConfig, String>`
  - `pub fn load_db_config() -> Result<Option<DbConfig>, String>` (`Ok(None)` when the file is absent)

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn parses_db_conf_with_defaults() {
    let c = parse_db_conf("url=mysql://laits_backup:secret@localhost:3306/laits_backup\n").unwrap();
    assert_eq!(c.url, "mysql://laits_backup:secret@localhost:3306/laits_backup");
    assert_eq!(c.interval_minutes, 60);
}

#[test]
fn parses_interval_and_ignores_comments() {
    let c = parse_db_conf("# comment\nurl=mysql://u:p@localhost/laits_backup\ninterval_minutes=15\n").unwrap();
    assert_eq!(c.interval_minutes, 15);
}

#[test]
fn rejects_missing_url_and_zero_interval() {
    assert!(parse_db_conf("interval_minutes=5\n").is_err());
    assert!(parse_db_conf("url=mysql://u:p@localhost/x\ninterval_minutes=0\n").is_err());
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test config::`
Expected: FAIL with "cannot find function `parse_db_conf`".

- [ ] **Step 3: Implement**

`parse_db_conf` reads `key=value` lines, skipping blank lines and lines starting with `#`. `url` is required. `interval_minutes` defaults to 60 and must be at least 1. `load_db_config` reads `db_config_path()` and returns `Ok(None)` if it does not exist. In `save`/creation paths nothing writes this file in this task; the file is created by hand (documented in Task 8).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test config::`
Expected: all config tests pass (including the existing ones).

- [ ] **Step 5: Commit**

```bash
git add src/config.rs
git commit -m "Read database settings from db.conf"
```

---

### Task 4: Schema and store

**Files:**
- Modify: `Cargo.toml` (add `mysql = "28"` and `sha2 = "0.10"` under `[dependencies]`)
- Modify: `src/index.rs`
- Test: `tests/store.rs` (integration; requires a database)

**Interfaces:**
- Consumes: `DirRow`, `DbConfig`.
- Produces:
  - `pub struct Store { conn: mysql::PooledConn }` with `pub fn connect(url: &str) -> Result<Store, String>` (runs `migrate` before returning)
  - `pub fn migrate(&mut self) -> Result<(), String>`
  - `pub fn upsert_walk(&mut self, server_id: &str, mount: &str, dirs: &[DirRow], now: i64) -> Result<(), String>`
  - `pub fn mark_gone_under(&mut self, server_id: &str, mount: &str, now: i64) -> Result<(), String>`
  - `pub fn children(&mut self, server_id: &str, parent: &str) -> Result<Vec<String>, String>`
  - `pub fn last_scan_ok(&mut self, server_id: &str) -> Result<Option<i64>, String>`
  - `pub fn record_scan(&mut self, server_id: &str, started: i64, finished: i64, status: &str, error: Option<&str>, dirs_seen: u64) -> Result<(), String>`

`now` values are Unix seconds, passed in (not read inside the store) so tests are deterministic.

- [ ] **Step 1: Write the failing test**

`tests/store.rs`, skipped unless `LAITS_TEST_DB_URL` is set:

```rust
use laits_backup::index::{DirRow, Store};

fn url() -> Option<String> { std::env::var("LAITS_TEST_DB_URL").ok() }

#[test]
fn upsert_then_mark_gone_then_recreate() {
    let Some(url) = url() else { return };
    let mut s = Store::connect(&url).unwrap();
    let sid = "test-srv-1";
    let row = |p: &str, parent: &str, d: u32| DirRow { path: p.into(), parent: parent.into(), depth: d };
    let long = format!("/data/{}", "x".repeat(400));
    s.upsert_walk(sid, "/data", &[row("/data/a b", "/data", 1), row(&long, "/data", 1)], 100).unwrap();
    let mut kids = s.children(sid, "/data").unwrap();
    kids.sort();
    assert_eq!(kids.len(), 2);
    assert!(kids.contains(&long));

    s.upsert_walk(sid, "/data", &[row("/data/a b", "/data", 1)], 200).unwrap();
    s.mark_gone_under(sid, "/data", 200).unwrap();
    assert_eq!(s.children(sid, "/data").unwrap(), vec!["/data/a b".to_string()]);

    s.upsert_walk(sid, "/data", &[row(&long, "/data", 1)], 300).unwrap();
    assert_eq!(s.children(sid, "/data").unwrap().len(), 2);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `LAITS_TEST_DB_URL=mysql://laits_backup:PASSWORD@localhost/laits_backup cargo test --test store`
Expected: FAIL to compile with "no `Store` in `index`". Without the variable set, the test passes trivially, so always run it with the variable set.

- [ ] **Step 3: Implement**

Schema, run by `migrate` with `CREATE TABLE IF NOT EXISTS`:

```sql
CREATE TABLE dirs (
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
);
CREATE TABLE mounts (
  server_id VARCHAR(64) NOT NULL,
  mount_hash BINARY(32) NOT NULL,
  mount MEDIUMTEXT NOT NULL,
  last_seen BIGINT NOT NULL,
  PRIMARY KEY (server_id, mount_hash)
);
CREATE TABLE scans (
  id BIGINT AUTO_INCREMENT PRIMARY KEY,
  server_id VARCHAR(64) NOT NULL,
  started_at BIGINT NOT NULL,
  finished_at BIGINT NOT NULL,
  status VARCHAR(16) NOT NULL,
  error TEXT NULL,
  dirs_seen BIGINT NOT NULL,
  KEY by_server (server_id, status, finished_at)
);
```

Hash columns are `SHA2(path, 256)`, computed in SQL, so MariaDB and Rust never disagree. Do not index `path` directly: it can exceed index limits.

- `upsert_walk`: `INSERT ... ON DUPLICATE KEY UPDATE last_seen = VALUES(last_seen), gone_at = NULL`, using bound parameters for every value. Insert `parent_hash` as `SHA2(?, 256)`.
- `mark_gone_under`: set `gone_at = ?` on rows with this `server_id`, `mount` equal to `mount`, `gone_at IS NULL`, and `last_seen < now`.
- `children`: select `path` where `server_id = ?`, `parent_hash = SHA2(?, 256)`, `gone_at IS NULL`, ordered by path.
- `last_scan_ok`: `MAX(finished_at)` from `scans` where status is `ok`.
- Use `mysql::prelude::Queryable` and `params!`. Values are never interpolated into SQL.

- [ ] **Step 4: Run test to verify it passes**

Run: `LAITS_TEST_DB_URL=mysql://laits_backup:PASSWORD@localhost/laits_backup cargo test --test store`
Expected: PASS. This requires MariaDB running and the database created. Task 8 covers that setup; the test can be run only after it.

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml Cargo.lock src/index.rs tests/store.rs
git commit -m "Add MariaDB schema and directory store"
```

---

### Task 5: Scan one host

**Files:**
- Modify: `src/index.rs`
- Test: `tests/scan.rs` (integration; needs `LAITS_TEST_DB_URL` and the e2e sshd)

**Interfaces:**
- Consumes: `browse::list_mounts(&Server) -> Result<Vec<String>, String>`, `ssh::run_remote`, `walk_command`, `parse_walk_output`, `Store`.
- Produces:
  - `pub enum ScanStatus { Ok, Partial, Failed }` (with `as_str() -> &'static str` returning `ok`, `partial`, `failed`)
  - `pub struct ScanReport { pub status: ScanStatus, pub dirs_seen: u64, pub error: Option<String> }`
  - `pub fn scan_server(store: &mut Store, server: &Server, now: impl Fn() -> i64) -> ScanReport`

Behavior: call `browse::list_mounts`. If it fails, record `failed` and return. For each mount, run the walk command through `ssh::run_remote`. If the walk succeeds, call `upsert_walk`, then `mark_gone_under`, and count the rows. If a walk fails, record the error, keep going with other mounts, and set the status to `partial` (or `failed` if every mount failed). Record one `scans` row per call via `record_scan`. `now` is a closure so tests can supply fixed times.

- [ ] **Step 1: Write the failing test**

`tests/scan.rs`, skipped unless `LAITS_TEST_DB_URL` and `LAITS_E2E_HOST`/`LAITS_E2E_PORT`/`LAITS_E2E_USER` are set (they match `scripts/e2e.sh`). The test:
1. Creates `/tmp/laits-scan-<pid>/one/two` on the test host (via `ssh::run_remote`).
2. Builds a `Server` for it and calls `scan_server`.
3. Asserts the status is `Ok` and that `children(server_id, <dir>/...)` contains `one` at depth 1 under the scan root.
4. Removes `one` on the host, scans again, and asserts `one` is no longer in `children`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test --test scan`
Expected: FAIL to compile with "cannot find function `scan_server`".

- [ ] **Step 3: Implement** `scan_server` and `ScanStatus` as described above.

- [ ] **Step 4: Run test to verify it passes**

Run the e2e harness with the database variable set: `LAITS_TEST_DB_URL=... ./scripts/e2e.sh`, extended in Task 7 to run `--test scan`. Until Task 7, run it directly: `LAITS_TEST_DB_URL=... LAITS_E2E_HOST=127.0.0.1 LAITS_E2E_PORT=2222 LAITS_E2E_USER=$(id -un) cargo test --test scan` with a throwaway sshd already started on port 2222.
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add src/index.rs tests/scan.rs
git commit -m "Scan one host into the directory index"
```

---

### Task 6: Daemon binary

**Files:**
- Create: `src/bin/laits-backupd.rs`
- Modify: `src/index.rs` (add `pub fn acquire_lock(path: &Path) -> Result<std::fs::File, String>`)
- Test: unit test for `acquire_lock` in `src/index.rs`

**Interfaces:**
- Consumes: `config::load_db_config`, `config::Config::load`, `Store::connect`, `scan_server`, `config::config_dir()`.
- Produces: `laits-backupd` binary with no arguments. Runs forever: lock, connect, scan every connected server, sleep `interval_minutes`, repeat.

Behavior:
- `acquire_lock` opens `path` with create and write, then `File::try_lock()`. If the lock is held, return `Err("another laits-backupd is running")`. The returned `File` must be kept alive for the daemon's lifetime.
- If `db.conf` is missing, print a message to stderr and exit with status 1.
- If the database connection fails at startup, print the error and exit with status 1. Within the loop, a connection error is logged and retried on the next interval, so the daemon does not exit on a transient failure.
- Only servers with `connected == true` are scanned, one at a time.

- [ ] **Step 1: Write the failing test**

In `src/index.rs` tests:

```rust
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
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test index::tests::second_lock`
Expected: FAIL with "cannot find function `acquire_lock`".

- [ ] **Step 3: Implement** `acquire_lock` and the binary as described. Use `std::thread::sleep` between scan rounds and `eprintln!` for logging.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test index::tests::second_lock` then `cargo build --bins`.
Expected: test passes; both binaries build.

- [ ] **Step 5: Commit**

```bash
git add src/bin/laits-backupd.rs src/index.rs
git commit -m "Add laits-backupd scan daemon"
```

---

### Task 7: Picker reads from the index

**Files:**
- Modify: `src/app.rs` (`spawn_children`, `poll_listings`, and the app state struct to hold an optional store)
- Modify: `src/browse.rs` (a pure helper `pub fn use_index(mount: &str, path: &str) -> bool`)
- Test: unit test for `use_index` in `src/browse.rs`
- Modify: `scripts/e2e.sh` (also run `--test scan` and `--test store` when `LAITS_TEST_DB_URL` is set)

**Interfaces:**
- Consumes: `index::Store::connect`, `Store::children`, `Store::last_scan_ok`, `config::load_db_config`.
- Produces: `browse::use_index(mount: &str, path: &str) -> bool` returns true when `path` is `mount` itself or lies at most 4 levels below it (the same depth rule as the walk). The picker passes the mount that contains the node's path.

Behavior:
- At GUI start, `BackupApp::new` tries `load_db_config` and `Store::connect`. Either failure is logged to the status bar and the app continues with no store (live listing only).
- `spawn_children`: when a store is available, `use_index(mount, path)` is true for the node's mount, and `last_scan_ok` is `Some`, query the store on the background thread and send `Listing::Children` with its results. Otherwise run the existing live `list_children`.
- The store is opened inside the background thread for each request, because `Store` is not `Send` across the UI's shared state. Pass the `db.conf` URL and reconnect per request; this is acceptable at picker frequency.

- [ ] **Step 1: Write the failing test**

In `src/browse.rs` tests:

```rust
#[test]
fn index_covers_depth_four_only() {
    assert!(use_index("/", "/"));
    assert!(use_index("/", "/a/b/c/d"));
    assert!(!use_index("/", "/a/b/c/d/e"));
    assert!(use_index("/mnt/x", "/mnt/x/a"));
    assert!(!use_index("/mnt/x", "/mnt/x/a/b/c/d/e"));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test browse::tests::index_covers`
Expected: FAIL with "cannot find function `use_index`".

- [ ] **Step 3: Implement** `use_index` and the `spawn_children` change. Store the `db.conf` URL in the app state, not the `Store` itself.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test` and, with a database set up, `LAITS_TEST_DB_URL=... ./scripts/e2e.sh`.
Expected: all unit tests pass; the e2e script reports `e2e OK`.

- [ ] **Step 5: Commit**

```bash
git add src/app.rs src/browse.rs scripts/e2e.sh
git commit -m "Read the backup picker's listings from the directory index"
```

---

### Task 8: Database setup and runbook

**Files:**
- Modify: `README.md`

**Interfaces:**
- Consumes: the schema from Task 4 (created by the daemon, not by this task).
- Produces: documented setup steps. No code.

This task needs the user's approval before running: starting MariaDB changes system state. Ask first (see the design doc's open items).

- [ ] **Step 1: Ask for approval**

Ask the user: "OK to start the local MariaDB service, create the `laits_backup` database and user, and write `~/.config/laits-backup/db.conf` with a generated password?" Wait for the answer.

- [ ] **Step 2: Start and secure the database** (after approval)

Run: `systemctl enable --now mariadb`, then create the database and user with a generated password, granting privileges only on `laits_backup.*`.
Expected: `mariadb -u laits_backup -p laits_backup -e 'SELECT 1'` succeeds.

- [ ] **Step 3: Write `db.conf`**

Write `~/.config/laits-backup/db.conf` with `url=` and optional `interval_minutes=`, mode 0600.
Expected: `ls -l` shows `-rw-------`.

- [ ] **Step 4: Document in README**

Add a "Directory index" section: the database setup, the `db.conf` format, how to run `laits-backupd`, and the lock file.

- [ ] **Step 5: Commit**

```bash
git add README.md
git commit -m "Document directory index setup"
```

---

## Coverage Check

- Spec: mount scan with pseudo-fs exclusions → Task 2 (`walk_command`, skip list), Task 5 (`scan_server`).
- Spec: depth 4 from mount point, `-xdev`, dirs only → Task 2.
- Spec: MariaDB, `dirs`/`mounts`/`scans` tables, hashed keys → Task 4.
- Spec: no gone-marking on failure → Task 5 and Review Focus 3.
- Spec: daemon loop, 60 min default, flock single instance → Task 3 (interval), Task 6.
- Spec: credentials in `db.conf` 0600 → Task 3, Task 8.
- Spec: picker reads index, falls back live → Task 7.
- Spec: testing with e2e harness → Tasks 5, 7.
