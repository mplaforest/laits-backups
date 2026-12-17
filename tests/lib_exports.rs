#[test]
fn library_exposes_browse_and_config() {
    let _ = laits_backup::browse::SKIPPED_PATHS;
    let _ = laits_backup::config::config_dir();
}
