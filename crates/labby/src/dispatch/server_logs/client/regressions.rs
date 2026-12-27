#[test]
fn a_day_split_over_several_files_counts_as_one_day() {
    let dir = tempfile::tempdir().unwrap();
    for (name, bytes) in [
        ("lab.2026-12-06.log", 90),
        ("lab.2026-12-07.log", 60),
        ("lab.2026-12-07.1.log", 60),
    ] {
        std::fs::File::create(dir.path().join(name))
            .unwrap()
            .set_len(bytes)
            .unwrap();
    }
    let days = crate::dispatch::server_logs::oversized_log_files_in(dir.path(), 100).unwrap();
    assert_eq!(days.len(), 1);
    assert_eq!(
        (days[0].name.as_str(), days[0].bytes),
        ("lab.2026-12-07.log", 120)
    );
}
