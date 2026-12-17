//! Background daemon: keeps the directory index current for connected hosts.

use std::process::exit;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use laits_backup::config::{self, Config};
use laits_backup::index::{Store, acquire_lock, scan_server};

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn main() {
    let db = match config::load_db_config() {
        Ok(Some(db)) => db,
        Ok(None) => {
            eprintln!("laits-backupd: no database settings at {}", config::db_config_path().display());
            exit(1);
        }
        Err(e) => {
            eprintln!("laits-backupd: {e}");
            exit(1);
        }
    };

    let lock_path = config::config_dir().join("laits-backupd.lock");
    let _lock = match acquire_lock(&lock_path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("laits-backupd: {e}");
            exit(1);
        }
    };

    if let Err(e) = Store::connect(&db.url) {
        eprintln!("laits-backupd: {e}");
        exit(1);
    }

    let interval = Duration::from_secs(db.interval_minutes * 60);
    loop {
        run_round(&db.url);
        thread::sleep(interval);
    }
}

/// Scan every connected host once, one at a time. A failure to reach the
/// database is logged and retried on the next round.
fn run_round(url: &str) {
    let mut store = match Store::connect(url) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("laits-backupd: {e}; retrying next round");
            return;
        }
    };
    let cfg = match Config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("laits-backupd: {e}");
            return;
        }
    };
    for server in cfg.servers.iter().filter(|s| s.connected) {
        let report = scan_server(&mut store, server, now_secs);
        match &report.error {
            None => eprintln!("laits-backupd: {}: {} ({} dirs)", server.name, report.status.as_str(), report.dirs_seen),
            Some(e) => eprintln!("laits-backupd: {}: {} ({} dirs): {e}", server.name, report.status.as_str(), report.dirs_seen),
        }
    }
}
