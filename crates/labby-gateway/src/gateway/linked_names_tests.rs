use super::*;

fn names(configured: &[&str], links: &[(&str, &[&str])]) -> Vec<String> {
    let links = links
        .iter()
        .map(|(link, namespaces)| {
            (
                (*link).to_owned(),
                namespaces.iter().map(|name| (*name).to_owned()).collect(),
            )
        })
        .collect();
    public_names(configured.iter().copied(), &links)
        .into_values()
        .collect()
}

#[test]
fn a_free_name_is_kept() {
    assert_eq!(names(&["main"], &[("main", &["tracker"])]), ["tracker"]);
}

#[test]
fn a_configured_upstream_keeps_its_name() {
    assert_eq!(
        names(&["main", "tracker"], &[("main", &["tracker"])]),
        ["main.tracker"]
    );
    // Discovery shows `git-host` as `git_host`, so either spelling is taken.
    assert_eq!(
        names(&["main", "git-host"], &[("main", &["Git_Host"])]),
        ["main.Git_Host"]
    );
}

#[test]
fn labbys_own_names_are_taken() {
    for name in ["labby", "Labby", "state", "git", "codemode", "main"] {
        assert_eq!(
            names(&["main"], &[("main", &[name])]),
            [format!("main.{name}")]
        );
    }
}

#[test]
fn two_links_with_one_namespace_both_say_which() {
    assert_eq!(
        names(
            &["east", "west"],
            &[("east", &["tracker", "wiki"]), ("west", &["tracker"])]
        ),
        ["east.tracker", "wiki", "west.tracker"]
    );
}

#[test]
fn a_namespace_with_no_free_name_is_left_out() {
    assert_eq!(
        names(
            &["main", "tracker", "main.tracker"],
            &[("main", &["tracker"])]
        ),
        [""; 0]
    );
}

#[test]
fn a_chain_keeps_the_name_the_nearer_labby_gave() {
    assert_eq!(
        names(&["near"], &[("near", &["far.tracker"])]),
        ["far.tracker"]
    );
}
