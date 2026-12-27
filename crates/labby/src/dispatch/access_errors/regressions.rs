use super::*;

/// An older-schema store keeps its users, so its guidance names the
/// migration and both versions, and never sends anyone through setup.
#[test]
fn older_schema_names_the_migration_and_not_owner_setup() {
    let mapped = map_runtime_error(
        "gateway",
        AccessRuntimeError::SetupRequired(AccessSetupReason::MigrationRequired { found: 8 }),
    );
    assert_eq!(mapped.kind(), "access_setup_required");
    let message = mapped.user_message();
    for phrase in [
        "`labby state access migrate`",
        "schema v8",
        "needs v9",
        "Do not repeat owner setup",
    ] {
        assert!(message.contains(phrase), "{phrase}: {message}");
    }
    for phrase in [
        "`labby setup`",
        "browser owner setup",
        "not been initialized",
    ] {
        assert!(!message.contains(phrase), "{phrase}: {message}");
    }
}
