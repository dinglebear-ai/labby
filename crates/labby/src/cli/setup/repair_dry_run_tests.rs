use super::{SetupCommand, unsupported_repair_dry_run};

#[test]
fn only_explicit_repair_dry_run_is_refused() {
    assert!(unsupported_repair_dry_run(
        true,
        Some(&SetupCommand::Repair)
    ));
    assert!(!unsupported_repair_dry_run(
        false,
        Some(&SetupCommand::Repair)
    ));
    assert!(!unsupported_repair_dry_run(
        true,
        Some(&SetupCommand::Check)
    ));
    assert!(!unsupported_repair_dry_run(true, None));
}
