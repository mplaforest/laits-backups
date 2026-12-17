use laits_backup::index::{DirRow, Store};

fn url() -> Option<String> {
    std::env::var("LAITS_TEST_DB_URL").ok()
}

#[test]
fn upsert_then_mark_gone_then_recreate() {
    let Some(url) = url() else { return };
    let mut s = Store::connect(&url).unwrap();
    // Unique per run so rows from earlier runs cannot leak into this one.
    let sid = format!("test-srv-{}-{}", std::process::id(), std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    let row = |p: &str, parent: &str, d: u32| DirRow { path: p.into(), parent: parent.into(), depth: d };
    let long = format!("/data/{}", "x".repeat(400));
    s.upsert_walk(&sid, "/data", &[row("/data/a b", "/data", 1), row(&long, "/data", 1)], 100).unwrap();
    let mut kids = s.children(&sid, "/data").unwrap();
    kids.sort();
    assert_eq!(kids.len(), 2);
    assert!(kids.contains(&long));

    s.upsert_walk(&sid, "/data", &[row("/data/a b", "/data", 1)], 200).unwrap();
    s.mark_gone_under(&sid, "/data", 200).unwrap();
    assert_eq!(s.children(&sid, "/data").unwrap(), vec!["/data/a b".to_string()]);

    s.upsert_walk(&sid, "/data", &[row(&long, "/data", 1)], 300).unwrap();
    assert_eq!(s.children(&sid, "/data").unwrap().len(), 2);
}

#[test]
fn mount_is_indexed_only_after_it_is_recorded() {
    let Some(url) = url() else { return };
    let mut s = Store::connect(&url).unwrap();
    let sid = format!("mount-test-{}-{}", std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos());
    assert!(!s.mount_indexed(&sid, "/data").unwrap());
    s.record_mount(&sid, "/data", 100).unwrap();
    s.record_mount(&sid, "/data", 200).unwrap();
    assert!(s.mount_indexed(&sid, "/data").unwrap());
    assert!(!s.mount_indexed(&sid, "/new").unwrap());
}

#[test]
fn connect_errors_do_not_echo_the_password() {
    let err = Store::connect("mysql://laits_backup:hunter2-secret@localhost:notaport/laits_backup")
        .err()
        .expect("bad url must fail");
    assert!(!err.contains("hunter2-secret"), "error leaks the password: {err}");
}

#[test]
fn many_concurrent_stores_do_not_exhaust_the_server() {
    // The picker opens one Store per listing request; a burst of expansions
    // must not run the server out of connections.
    let Some(url) = url() else { return };
    let handles: Vec<_> = (0..40)
        .map(|_| {
            let url = url.clone();
            std::thread::spawn(move || {
                let mut s = Store::connect(&url).map_err(|e| e.to_string())?;
                s.last_scan_ok("no-such-host").map_err(|e| e.to_string())?;
                Ok::<(), String>(())
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap().expect("store connect under load");
    }
}
