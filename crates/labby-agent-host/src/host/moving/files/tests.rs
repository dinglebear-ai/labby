use super::*;

#[test]
fn a_history_the_agent_began_anew_does_not_pass_for_the_kept_one() {
    let folder = tempfile::tempdir().unwrap();
    let id = "40daa2cf-304c-4639-9dc3-37de02c7e6b4";
    let from = Transcript::new(folder.path().join(format!("{id}.jsonl")), id);
    std::fs::write(&from.main, "all").unwrap();
    let kept = from.kept(id);
    take_away(&from, &kept).unwrap();
    std::fs::write(&from.main, "new").unwrap();
    give_back(&from, &kept).unwrap_err();
    assert_eq!(std::fs::read(&kept.main).unwrap(), b"all");
    std::fs::remove_file(&from.main).unwrap();
    give_back(&from, &kept).unwrap();
    assert_eq!(std::fs::read(&from.main).unwrap(), b"all");
}
