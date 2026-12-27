use super::*;

fn describe(raw: &str) -> String {
    let error = dotenvy::from_read_iter(raw.as_bytes())
        .find_map(Result::err)
        .expect("text must not parse");
    describe_error(&error, Some(raw))
}

#[test]
fn described_error_names_line_and_key_without_file_contents() {
    let raw =
        "FIRST=ok\n# note\nexport GITHUB_TOKEN=\"value-one\nSECOND=value-two\nTHIRD=value-three\n";
    let described = describe(raw);
    assert!(
        described.starts_with("line 3, key `GITHUB_TOKEN` "),
        "{described}"
    );
    for hidden in ["value-one", "SECOND", "value-two", "value-three"] {
        assert!(!described.contains(hidden), "{described}");
    }
}

#[test]
fn described_error_finds_the_failing_line_past_similar_ones() {
    let described = describe("TOKEN=set\r\nX=TOKEN\r\n\r\nTOKEN\r\n");
    assert!(described.starts_with("line 4 is not"), "{described}");
}

#[test]
fn described_error_never_takes_a_stray_value_for_a_name() {
    for raw in [
        "stray-value-without-equals\n",
        "aBcDeF0123 x=\"y\n",
        "abcdef==\"tail\n",
        "=\"tail\n",
    ] {
        let described = describe(raw);
        assert!(
            described.starts_with("line 1 is not"),
            "{raw:?}: {described}"
        );
    }
}

#[test]
fn valid_assignments_skip_bad_lines_and_keep_file_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".env");
    std::fs::write(&path, b"A=1\nnot an assignment\nB=\xff\nA=2\nC=3\n").unwrap();
    let found: Vec<_> = valid_assignments(&path).collect();
    let expected = [("A", "1"), ("A", "2"), ("C", "3")];
    assert_eq!(
        found,
        expected.map(|(key, value)| (key.to_owned(), value.to_owned()))
    );
    std::fs::remove_file(&path).unwrap();
    assert_eq!(valid_assignments(&path).count(), 0, "missing file");
}

/// A container bind mount of a missing file leaves a directory at `.env`.
#[cfg(unix)]
#[test]
fn valid_assignments_end_when_the_path_is_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || tx.send(valid_assignments(&path).count()));
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(20)), Ok(0));
}
