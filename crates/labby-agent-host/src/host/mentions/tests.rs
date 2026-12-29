use super::*;

fn typed(text: &str, offset: usize) -> Option<(String, usize, usize)> {
    word(text, offset).map(|word| (word.typed, word.start, word.end))
}

fn is(typed: &str, start: usize, end: usize) -> Option<(String, usize, usize)> {
    Some((typed.to_owned(), start, end))
}

#[test]
fn a_mention_starts_a_word_and_ends_with_it() {
    assert_eq!(typed("@", 1), is("", 0, 1));
    assert_eq!(typed("look at @Src/ma", 15), is("src/ma", 8, 15));
    // Only what is before the cursor is looked for, and the whole word goes.
    assert_eq!(typed("see @main.rs now", 7), is("ma", 4, 12));
    assert_eq!(typed("a\n@b", 4), is("b", 2, 4));
    for (text, offset) in [
        ("me@example.com", 14),
        ("@main", 0),
        ("@main ", 6),
        ("say @", 4),
        ("", 0),
        ("(@x", 3),
    ] {
        assert_eq!(typed(text, offset), None, "{text:?}");
    }
}

#[test]
fn offsets_are_utf_16_units() {
    // The emoji takes two.
    assert_eq!(typed("🎉 @é", 5), is("é", 3, 5));
    assert_eq!(typed("🎉 @é🎉", 5), is("é", 3, 7));
    // In the middle of one: what is before it counts.
    assert_eq!(typed("@🎉", 2), is("", 0, 3));
}

#[test]
fn quotes_hold_a_name_with_spaces() {
    assert_eq!(typed("@\"", 2), is("", 0, 2));
    assert_eq!(typed("@\"my fi", 7), is("my fi", 0, 7));
    assert_eq!(typed("@\"my file\" x", 5), is("my ", 0, 10));
    // Before the quote there is nothing to look for yet.
    assert_eq!(typed("@\"my\"", 1), is("", 0, 5));
    // The second quote ends it, and one of another word does not.
    assert_eq!(typed("@\"my file\" x", 12), None);
    assert_eq!(typed("@\"my and \"x\"", 4), is("my", 0, 4));
    assert_eq!(typed("@\"my\nx", 6), None);
}

#[test]
fn a_name_with_spaces_goes_in_quotes() {
    let word = word("see @m", 6).unwrap();
    // The space after it is the client's: a folder can go on.
    assert_eq!(word.item("src", json!({}))["insertText"], "@src");
    let item = word.item("my file", json!({}));
    assert_eq!(item["insertText"], "@\"my file\"");
    assert_eq!(
        (&item["rangeStart"], &item["rangeEnd"]),
        (&json!(4), &json!(6))
    );
    let chat = word.chat("ahp-chat:/c", "Say \"hi\"\n to them");
    assert_eq!(chat["insertText"], "@\"Say 'hi' to them\"");
    assert_eq!(chat["attachment"]["label"], "Say \"hi\"\n to them");
}
