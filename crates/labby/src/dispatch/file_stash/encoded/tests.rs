use super::*;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};

fn png() -> Vec<u8> {
    [
        &b"\x89PNG\r\n\x1a\n"[..],
        &[7; 900],
        b"\0\0\0\0IEND\xaeB`\x82",
    ]
    .concat()
}

#[test]
fn base64_that_was_cut_is_refused_as_a_file() {
    for (text, bytes) in [
        ("YWJj", Some(&b"abc"[..])),
        ("YWI=", Some(b"ab")),
        ("YWI", None),
        ("YWI==", None),
        ("-_8", Some(b"\xfb\xff")),
    ] {
        assert_eq!(decode_given(text).as_deref(), bytes, "{text}");
    }
}

#[test]
fn a_whole_file_is_found_however_it_was_encoded() {
    let png = png();
    let plain = STANDARD.encode(&png);
    let wrapped: String = plain
        .as_bytes()
        .chunks(76)
        .map(|line| format!("{}\n", std::str::from_utf8(line).unwrap()))
        .collect();
    for text in [
        plain.clone(),
        wrapped,
        format!("data:image/png;base64,{plain}"),
        URL_SAFE_NO_PAD.encode(&png),
    ] {
        let found = whole_file(&text).expect("a picture");
        assert_eq!(found.bytes, png);
        assert_eq!(found.content_type, "image/png");
    }
    let webp = [&b"RIFF\x34\0\0\0WEBP"[..], &[1; 48]].concat();
    for (bytes, content_type) in [
        (
            [&b"\xff\xd8\xff"[..], &[1; 60], b"\xff\xd9"].concat(),
            "image/jpeg",
        ),
        ([&b"GIF89a"[..], &[1; 60], b";"].concat(), "image/gif"),
        (webp, "image/webp"),
        (
            [&b"%PDF-1.7\n"[..], &[b' '; 60], b"%%EOF\n"].concat(),
            "application/pdf",
        ),
        (
            [&b"PK\x03\x04"[..], &[1; 60], b"PK\x05\x06", &[0; 18]].concat(),
            "application/zip",
        ),
    ] {
        let found = whole_file(&STANDARD.encode(bytes)).expect(content_type);
        assert_eq!(found.content_type, content_type);
    }
}

#[test]
fn a_part_of_a_file_and_ordinary_text_stay_text() {
    let encoded = STANDARD.encode(png());
    let (first, rest) = encoded.split_at(1100);
    for text in [first, rest, "# Notes", "", "iVBORw=="] {
        assert_eq!(whole_file(text), None, "{text}");
    }
    assert!(looks_encoded(first));
    assert!(!looks_encoded(rest), "too short to be sure");
    for text in [
        "A sentence, and then another one. ".repeat(60),
        "a".repeat(4000),
        "0123456789abcdef".repeat(200),
    ] {
        assert!(!looks_encoded(&text), "{text}");
        assert_eq!(whole_file(&text), None);
    }
}

#[test]
fn a_file_gets_the_name_it_should_have_had() {
    let found = |content_type, ending| Found {
        bytes: Vec::new(),
        content_type,
        ending,
    };
    let picture = found("image/png", "png");
    for (given, name) in [
        ("shot.png", "shot.png"),
        ("shot.png.b64", "shot.png"),
        ("shot.b64", "shot.png"),
        ("shot.txt", "shot.png"),
        ("shot", "shot.png"),
        ("v1.2", "v1.2.png"),
        (".b64", "file.png"),
    ] {
        assert_eq!(picture.named(given), (name.to_owned(), Some("image/png")));
    }
    let photo = found("image/jpeg", "jpg");
    assert_eq!(photo.named("a.jpeg").0, "a.jpeg");
    let archive = found("application/zip", "zip");
    assert_eq!(
        archive.named("plan.docx.txt"),
        ("plan.docx".to_owned(), None)
    );
    assert_eq!(archive.named("plan.b64").0, "plan.zip");
}
