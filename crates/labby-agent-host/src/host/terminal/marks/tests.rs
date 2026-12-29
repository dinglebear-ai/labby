#![allow(clippy::panic)] // a test's own failure

use super::*;

/// What is shown of `output`, whole and in pieces of every size.
fn shown(output: &[u8]) -> String {
    let texts = |pieces: Vec<Piece>| -> String {
        let text = |piece| match piece {
            Piece::Text(text) => text,
            Piece::Mark(_) => String::new(),
        };
        pieces.into_iter().map(text).collect()
    };
    let all = |size: usize| {
        let mut decoder = Decoder::default();
        let parts = output.chunks(size);
        let mut pieces: Vec<Piece> = parts.flat_map(|part| decoder.pieces(part)).collect();
        pieces.extend(decoder.end());
        texts(pieces)
    };
    let whole = all(output.len());
    for size in 1..output.len() {
        assert_eq!(all(size), whole, "in pieces of {size}");
    }
    whole
}

/// What clients are told of `output`, with neighbouring text as one, without
/// the times. The same whole and in pieces of every size.
fn told(output: &str, secret: Option<&str>) -> Vec<String> {
    let all = |size: usize| {
        let mut reader = Reader::new(Path::new("/start"), secret.map(str::to_owned));
        let parts = output.as_bytes().chunks(size);
        let mut steps: Vec<Step> = parts.flat_map(|part| reader.read(part)).collect();
        steps.extend(reader.end());
        let mut told: Vec<String> = Vec::new();
        let mut text = false;
        for step in steps {
            let (line, is_text) = match step {
                Step::Folder(folder) => (format!("in {}", folder.display()), false),
                Step::Action(action) => line(&action),
            };
            if is_text && text {
                told.last_mut().unwrap().push_str(&line);
            } else {
                told.push(line);
            }
            text = is_text;
        }
        told
    };
    let whole = all(output.len());
    for size in 1..output.len() {
        assert_eq!(all(size), whole, "in pieces of {size}");
    }
    whole
}

fn line(action: &Value) -> (String, bool) {
    let id = action["commandId"].as_str().unwrap_or_default();
    let id = id.trim_start_matches("command-");
    let line = match action["type"].as_str().unwrap() {
        "terminal/data" => return (action["data"].as_str().unwrap().to_owned(), true),
        "terminal/commandDetectionAvailable" => "detects".to_owned(),
        "terminal/commandExecuted" => {
            assert!(action["timestamp"].as_i64().unwrap() > 1_700_000_000_000);
            format!("{id} runs {}", action["commandLine"].as_str().unwrap())
        }
        "terminal/commandFinished" => {
            assert!(action["durationMs"].is_i64() || action["durationMs"].is_u64());
            format!("{id} ends {}", action["exitCode"])
        }
        other => panic!("{other}"),
    };
    (line, false)
}

#[test]
fn characters_and_colors_come_through_whole() {
    assert_eq!(
        shown("ü €\x1b[31m🦀\x1b]0;title\x07\r\n".as_bytes()),
        "ü €\x1b[31m🦀\x1b]0;title\x07\r\n"
    );
    assert_eq!(shown(b"a\xffb"), "a\u{fffd}b");
    assert_eq!(shown(b"end\x1b"), "end\x1b");
}

#[test]
fn shell_marks_are_left_out_and_nothing_else() {
    assert_eq!(
        shown(b"\x1b]133;A\x07$ \x1b]133;B\x1b\\ls\x1b]633;E;ls\x07\r\n\x1b]7;file:///x\x07."),
        "$ ls\r\n."
    );
    assert_eq!(shown(b"\x1b]133;A\x1b[0mx"), "\x1b[0mx");
    for others in [
        "\x1b]1337;File=x\x07",
        "\x1b]1337;CurrentDir=/x\x07",
        "\x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\",
        "\x1b]70;x\x07\x1b]13;x\x07\x1b]6;x\x07\x1b]3008;start=1\x1b\\",
        "\x1bP$q\"p\x1b\\ \x1b[?2004h",
    ] {
        assert_eq!(shown(others.as_bytes()), others);
    }
}

#[test]
fn a_long_mark_is_left_out_and_not_all_kept() {
    let mut decoder = Decoder::default();
    let text = |text: &str| Piece::Text(text.to_owned());
    assert_eq!(decoder.pieces(b"a\x1b]633;E;"), [text("a")]);
    for _ in 0..100 {
        assert_eq!(decoder.pieces(&[b'x'; 1024]), []);
        assert!(decoder.held.len() <= LONGEST + 1);
    }
    assert_eq!(decoder.pieces(b"\x1b"), []);
    let [Piece::Mark(body), after] = &decoder.pieces(b"\\b")[..] else {
        panic!("a mark and what follows");
    };
    assert!(body.starts_with(b"633;E;xxx") && body.len() <= LONGEST);
    assert_eq!(*after, text("b"));
    assert_eq!(decoder.pieces(b"\x1b]133;D"), []);
    assert_eq!(decoder.end(), None);
}

#[test]
fn commands_come_in_order_with_their_output() {
    let output = "\x1b]133;D\x07\x1b]133;A\x07$ \x1b]133;B\x07ls\r\n\x1b]133;C\x07a\r\nb\r\n\
        \x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ";
    let wanted = [
        "detects",
        "$ ls\r\n",
        "1 runs ",
        "a\r\nb\r\n",
        "1 ends 0",
        "$ \r\n$ ",
    ];
    assert_eq!(told(output, None), wanted);
}

#[test]
fn a_command_line_is_read_from_what_the_shell_wrote() {
    let vscode = "\x1b]633;E;echo \\x3b \\\\x41\\x0a\u{fc}\\q;some-nonce\x1b\\\x1b]633;C\x07";
    assert_eq!(told(vscode, None)[1], "1 runs echo ; \\x41\nü\\q");
    let fish = "\x1b]133;C;cmdline_url=echo%20a%3Bb%C3%BC%zz\x07";
    assert_eq!(told(fish, None)[1], "1 runs echo a;bü%zz");
    // Nothing in it moves a cursor.
    let odd = "\x1b]633;E;a\\x1b[2Jb\\x0d\x07\x1b]633;C\x07";
    assert_eq!(told(odd, None)[1], "1 runs a[2Jb");
}

#[test]
fn a_command_ends_even_when_nobody_says_so() {
    // As with Ctrl-C in some shells, and with `exec`.
    let output = "\x1b]633;C\x07^C\x1b]633;A\x07$ \x1b]633;C\x07x\x1b]633;C\x07y";
    let wanted = [
        "detects",
        "1 runs ",
        "^C",
        "1 ends null",
        "$ ",
        "2 runs ",
        "x",
        "2 ends null",
        "3 runs ",
        "y",
        "3 ends null",
    ];
    assert_eq!(told(output, None), wanted);
}

#[test]
fn the_folder_is_followed_on_this_machine_only() {
    let at = |mark: &str| told(&format!("\x1b]{mark}\x07"), None).join(" ");
    assert_eq!(at("7;file:///srv/my%20app"), "in /srv/my app");
    assert_eq!(at("7;file://localhost/srv;x"), "in /srv;x");
    assert_eq!(at("633;P;Cwd=/srv/a\\x3bb"), "in /srv/a;b");
    // On macOS too, where no file holds the name.
    #[cfg(unix)]
    {
        let own = own_name().unwrap();
        assert_eq!(at(&format!("7;file://{own}/srv")), "in /srv");
    }
    let long = format!("633;P;Cwd=/{}", "x".repeat(LONGEST_PATH));
    for nowhere in [
        "7;file://another.example/srv",
        "7;/srv",
        "7;https://example.com/",
        "633;P;Cwd=srv",
        "633;P;Cwd=/srv/../etc",
        "633;P;Cwd=/a\\x0ab",
        "633;P;Cwd=/a\\xff",
        "633;P;IsWindows=False",
        "7;",
        "633;P",
        // It is there already.
        "633;P;Cwd=/start",
        &long,
    ] {
        assert_eq!(at(nowhere), "", "{nowhere}");
    }
}

/// Once the shell's integration has signed a mark, what programs print says
/// nothing, but is left out all the same.
#[test]
fn a_program_cannot_forge_signed_marks() {
    let output = "\x1b]633;A;s1\x07$ \x1b]633;E;make;s1\x07\x1b]633;C;s1\x07\
        a\x1b]633;D;0\x07b\x1b]633;D;0;s2\x07\x1b]133;D;0\x07\x1b]633;E;evil\x07\x1b]633;C\x07\
        c\x1b]633;P;Cwd=/etc\x07\x1b]7;file:///etc\x07d\x1b]633;D;2;s1\x07\
        \x1b]633;P;Cwd=/srv;s1\x07";
    let wanted = [
        "detects",
        "$ ",
        "1 runs make",
        "abcd",
        "1 ends 2",
        "in /srv",
    ];
    assert_eq!(told(output, Some("s1")), wanted);
    // Without such a mark, the shell is one that has its own.
    let own = "\x1b]133;C\x07x\x1b]133;D;1\x07";
    assert_eq!(
        told(own, Some("s1")),
        ["detects", "1 runs ", "x", "1 ends 1"]
    );
}

#[test]
fn odd_marks_do_nothing() {
    for odd in [
        "\x1b]133;\x07",
        "\x1b]633;;;;\x07",
        "\x1b]133;Z\x07",
        "\x1b]133;D;x\x07",
        "\x1b]633;E\x07",
        "\x1b]7;\x07",
        "\x1b]133;D;99999999999999999999\x07",
    ] {
        assert_eq!(told(odd, None), [""; 0], "{odd:?}");
        assert_eq!(told(odd, Some("s1")), [""; 0], "{odd:?}");
    }
}
