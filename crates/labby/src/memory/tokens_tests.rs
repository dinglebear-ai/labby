use super::{Tokenizer, split};

fn tokenizer() -> Tokenizer {
    Tokenizer::read(
        br###"{"model": {"vocab": {"lane": 1, "bill": 2, "##ing": 3, "##s": 4, ",": 5, "cafe": 6}}}"###,
    )
    .unwrap()
}

#[test]
fn words_are_cut_into_known_pieces() {
    assert_eq!(
        tokenizer().encode("Lanes, BILLINGS Caf\u{e9} nowhere"),
        [101, 1, 4, 5, 2, 3, 4, 6, 100, 102]
    );
    assert_eq!(tokenizer().encode(""), [101, 102]);
}

#[test]
fn a_long_text_keeps_its_start_and_its_last_token() {
    let ids = tokenizer().encode(&"lane ".repeat(1000));
    assert_eq!(ids.len(), 256);
    assert_eq!((ids[254], ids[255]), (1, 102));
    assert_eq!(tokenizer().encode(&"a".repeat(5000)), [101, 100, 102]);
}

#[test]
fn signs_and_chinese_characters_stand_alone() {
    assert_eq!(
        split("don't \u{201c}go\u{201d}\u{2026}\n山海 a\u{0}b"),
        [
            "don", "'", "t", "\u{201c}", "go", "\u{201d}", "\u{2026}", "山", "海", "ab"
        ]
    );
}

#[test]
fn a_file_without_a_vocabulary_is_refused() {
    assert!(Tokenizer::read(b"{}").is_err());
}
