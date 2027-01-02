use super::*;
use std::os::unix::fs::PermissionsExt;

/// A stand-in `op` that prints a value chosen by the reference's item.
fn fake_op(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("op");
    std::fs::write(
        &path,
        r#"#!/bin/sh
[ "$1" = read ] && [ "$2" = --no-newline ] && [ "$3" = -- ] || { echo "bad args: $*" >&2; exit 2; }
case "$4" in
  op://Pool/claude/token) printf 'not-a-real-token' ;;
  op://Pool/empty/token) ;;
  op://Pool/held/token) printf 'not-a-real-token'; sleep 5 & ;;
  op://Pool/slow/token) sleep 5 ;;
  *) echo '[ERROR] "missing" isn'"'"'t an item in the "Pool" vault' >&2; exit 1 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn reads_a_reference_without_a_trailing_newline() {
    let dir = tempfile::tempdir().unwrap();
    let op = fake_op(dir.path());
    assert_eq!(
        read_with(&op, "op://Pool/claude/token").unwrap(),
        "not-a-real-token"
    );
}

#[test]
fn reports_op_errors_without_values() {
    let dir = tempfile::tempdir().unwrap();
    let op = fake_op(dir.path());
    let error = read_with(&op, "op://Pool/missing/token").unwrap_err();
    assert_eq!(
        error,
        OnePasswordError::Failed {
            detail: r#"[ERROR] "missing" isn't an item in the "Pool" vault"#.into()
        }
    );
    assert_eq!(
        read_with(&op, "op://Pool/empty/token").unwrap_err(),
        OnePasswordError::InvalidValue
    );
}

#[test]
fn the_deadline_covers_a_slow_op_and_pipes_held_open_after_it_exits() {
    let dir = tempfile::tempdir().unwrap();
    let op = fake_op(dir.path());
    for reference in ["op://Pool/slow/token", "op://Pool/held/token"] {
        let started = Instant::now();
        assert_eq!(
            read_within(&op, reference, Duration::from_millis(500)).unwrap_err(),
            OnePasswordError::TimedOut,
            "{reference}"
        );
        assert!(started.elapsed() < Duration::from_secs(3), "{reference}");
    }
}

#[test]
fn refuses_malformed_references_before_running_op() {
    let missing = Path::new("/nonexistent/op");
    for reference in [
        "op:/Pool/item/field",
        "op://Pool/item",
        "op://Pool//field",
        "op://Pool/item/field\n--account=x",
        "https://example.com/a/b",
    ] {
        assert_eq!(
            read_with(missing, reference).unwrap_err(),
            OnePasswordError::InvalidReference,
            "{reference}"
        );
    }
    assert!(matches!(
        read_with(missing, "op://Pool/item/field").unwrap_err(),
        OnePasswordError::Unavailable { .. }
    ));
}

#[test]
fn accepts_sections_and_query_attributes() {
    assert!(validate("op://Pool/item/section/field").is_ok());
    assert!(validate("op://Pool/item/one-time password?attribute=otp").is_ok());
    assert!(is_reference("op://Pool/item/field"));
    assert!(!is_reference("sk-not-a-reference"));
}
