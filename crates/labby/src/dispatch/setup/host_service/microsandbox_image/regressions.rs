use super::*;

#[test]
fn rewriting_a_shared_line_keeps_its_other_contents() {
    let pinned = format!("docker.io/library/debian@{DIGEST}");
    for (before, after) in [
        ("debian HTTP_PROXY=http://proxy", " HTTP_PROXY=http://proxy"),
        ("debian \\", " \\"),
        ("\"debian\" OTHER=1", " OTHER=1"),
        ("'debian' OTHER=1", " OTHER=1"),
        ("debian", ""),
    ] {
        let input = format!("[Service]\nEnvironment={MSB_IMAGE_ENV}={before}\nTasksMax=9");
        assert_eq!(
            rewrite_systemd_environment(&input, MSB_IMAGE_ENV, &pinned).unwrap(),
            format!("[Service]\nEnvironment={MSB_IMAGE_ENV}={pinned}{after}\nTasksMax=9")
        );
    }
    assert_eq!(
        rewrite_systemd_environment(
            &format!("Environment=\"{MSB_IMAGE_ENV}=debian\" \"OTHER=a b\"\n"),
            MSB_IMAGE_ENV,
            &pinned
        )
        .unwrap(),
        format!("Environment=\"{MSB_IMAGE_ENV}={pinned}\" \"OTHER=a b\"\n")
    );
}
