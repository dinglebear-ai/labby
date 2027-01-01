use super::{Kind, identifiers, subject, terms};

fn names(text: &str) -> Vec<(Kind, String)> {
    identifiers(text)
        .into_iter()
        .map(|one| (one.kind, one.name))
        .collect()
}

#[test]
fn terms_are_different_words_in_lower_case() {
    assert_eq!(terms("Lane 2, lane \"2\" ÉTÉ ??"), ["lane", "2", "été"]);
    assert_eq!(terms("?? -- "), Vec::<String>::new());
}

#[test]
fn identifiers_are_paths_hosts_and_issues() {
    assert_eq!(
        names("Is /srv/Backups/ on Lab.Example or in EX-17?"),
        [
            (Kind::Path, "/srv/Backups".to_owned()),
            (Kind::Host, "lab.example".to_owned()),
            (Kind::Issue, "ex-17".to_owned()),
        ]
    );
    assert_eq!(
        names("Look in /srv/backups."),
        [(Kind::Path, "/srv/backups".to_owned())]
    );
    assert_eq!(
        names("a-b well-known 17 /srv EX-17-b …"),
        Vec::<(Kind, String)>::new()
    );
}

#[test]
fn abbreviations_numbers_and_word_pairs_name_nothing() {
    let text = "E.g. 22.4 or v1.20.3, i.e. and/or read/write 24/7 in UTF-8 with GPT-5";
    assert_eq!(names(text), []);
    assert_eq!(
        names("10.0.0.7 src/main.rs lab-tools/web"),
        [
            (Kind::Host, "10.0.0.7".to_owned()),
            (Kind::Path, "src/main.rs".to_owned()),
            (Kind::Path, "lab-tools/web".to_owned()),
        ]
    );
}

#[test]
fn a_subject_is_what_a_fact_says_it_is_for() {
    assert_eq!(subject("For project Atlas, use lane 3"), "atlas");
    assert_eq!(subject("for the Atlas team, use lane 3"), "the atlas team");
    assert_eq!(subject("For Atlas use lane 3"), "");
    assert_eq!(subject("Før Atlas, use lane 3"), "");
}
