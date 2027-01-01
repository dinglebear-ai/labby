use super::*;

#[test]
fn a_request_carries_other_arguments_only_when_there_are_some() {
    let query = |arguments: &[(&str, &str)]| CompletionQuery {
        target: "ci/greet".to_owned(),
        argument: "who".to_owned(),
        value: "a".to_owned(),
        arguments: arguments
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
    };
    let bare = request(Reference::for_prompt("ci/greet"), query(&[]));
    assert!(bare.context.is_none());
    assert_eq!((&*bare.argument.name, &*bare.argument.value), ("who", "a"));
    let filled = request(
        Reference::for_prompt("ci/greet"),
        query(&[("tone", "calm")]),
    );
    assert_eq!(
        filled.context.unwrap().get_argument("tone").unwrap(),
        "calm"
    );
}
