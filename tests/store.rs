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
