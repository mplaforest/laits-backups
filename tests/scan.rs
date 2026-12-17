use std::sync::atomic::{AtomicI64, Ordering};

use laits_backup::config::Server;
use laits_backup::index::{ScanStatus, Store, scan_server};
use laits_backup::ssh;

/// Needs LAITS_TEST_DB_URL and the sshd from scripts/e2e.sh (LAITS_E2E_*).
fn env() -> Option<(String, String, u16, String, String)> {
    Some((
        std::env::var("LAITS_TEST_DB_URL").ok()?,
        std::env::var("LAITS_E2E_HOST").ok()?,
        std::env::var("LAITS_E2E_PORT").ok()?.parse().ok()?,
        std::env::var("LAITS_E2E_USER").ok()?,
        std::env::var("LAITS_E2E_AUTHKEYS").ok()?,
    ))
}

#[test]
fn scan_indexes_new_directories_and_drops_removed_ones() {
    let Some((url, host, port, user, authkeys)) = env() else { return };
    let pid = std::process::id();
    let id = format!("scan-test-{pid}");
    let _ = ssh::remove_key(&id);
    ssh::generate_key(&id).unwrap();
    let pubkey = ssh::read_public_key(&id).unwrap();
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().append(true).create(true).open(&authkeys).unwrap();
        writeln!(f, "{pubkey}").unwrap();
    }
    let server = Server { id: id.clone(), name: "scan-test".into(), host, port, user, connected: true };

    // /var/tmp is on a disk filesystem; /tmp is tmpfs and is not indexed.
    let base = format!("/var/tmp/laits-scan-{pid}");
    ssh::run_remote(&server, &format!("mkdir -p {base}/one/two")).unwrap();

    let mut store = Store::connect(&url).unwrap();
    // Strictly increasing clock, so a later scan always has a later timestamp.
    let clock = AtomicI64::new(1_000_000);
    let tick = || clock.fetch_add(1000, Ordering::SeqCst);

    let first = scan_server(&mut store, &server, tick);
    assert_eq!(first.status, ScanStatus::Ok, "{:?}", first.error);
    assert!(first.dirs_seen > 0);
    assert!(store.mount_indexed(&id, "/var").unwrap(), "/var was walked but not recorded");
    let kids = store.children(&id, &base).unwrap();
    assert!(kids.contains(&format!("{base}/one")), "children: {kids:?}");

    ssh::run_remote(&server, &format!("rm -rf {base}/one")).unwrap();
    let second = scan_server(&mut store, &server, tick);
    assert_eq!(second.status, ScanStatus::Ok, "{:?}", second.error);
    let kids = store.children(&id, &base).unwrap();
    assert!(!kids.contains(&format!("{base}/one")), "removed dir still listed: {kids:?}");

    ssh::run_remote(&server, &format!("rm -rf {base}")).unwrap();
    ssh::remove_key(&id).unwrap();
}

#[test]
fn partial_walk_keeps_rows_and_complete_walk_marks_them_gone() {
    use laits_backup::index::{ScanStatus, scan_mounts_with};
    use laits_backup::ssh::RemoteRun;

    let Some((url, ..)) = env() else { return };
    let mut store = Store::connect(&url).unwrap();
    let sid = format!("partial-test-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    let run = |stdout: &str, exit_code: Option<i32>| RemoteRun {
        stdout: stdout.to_string(),
        stderr: String::new(),
        exit_code,
    };
    let mounts = vec!["/x".to_string()];

    // Full walk: a and b present.
    let full = |_: &str| Ok(run("/x/a\0/x/b\0", Some(0)));
    assert_eq!(scan_mounts_with(&mut store, &sid, mounts.clone(), &full, 1000).status, ScanStatus::Ok);
    assert_eq!(store.children(&sid, "/x").unwrap(), vec!["/x/a", "/x/b"]);

    // Walk exits 1 (an unreadable subdirectory hides b): b must survive.
    let partial = |_: &str| Ok(run("/x/a\0", Some(1)));
    let report = scan_mounts_with(&mut store, &sid, mounts.clone(), &partial, 2000);
    assert_eq!(report.status, ScanStatus::Partial);
    assert_eq!(store.children(&sid, "/x").unwrap(), vec!["/x/a", "/x/b"]);

    // Clean walk without b: now b is gone.
    let clean = |_: &str| Ok(run("/x/a\0", Some(0)));
    assert_eq!(scan_mounts_with(&mut store, &sid, mounts, &clean, 3000).status, ScanStatus::Ok);
    assert_eq!(store.children(&sid, "/x").unwrap(), vec!["/x/a"]);
}
