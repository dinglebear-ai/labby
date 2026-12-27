use super::*;
use labby_runtime::gateway_config::GatewayConfig;

const KEYS: &[&str] = &[
    "code_mode",
    "upstream_request_timeout_ms",
    "upstream",
    "upstream_pending",
    "loadouts",
    "gateway",
];

const HAND_WRITTEN: &str = r#"# Household gateway. Ask before changing.

# Slow links need more time.
upstream_request_timeout_ms = 45000 # ms

# The media server.
[[upstream]]
name = "alpha" # keep first
url = "http://127.0.0.1:1/mcp"
future_key = "kept"

[code_mode]
# Off until the runner is sized.
enabled = false

[vendor.example]
answer = 42 # not ours

# The backup server.
[[upstream]]
name  =  "beta"
url = "http://127.0.0.1:2/mcp"
expose_tools = ["one"] # reviewed
# end of file
"#;

fn parse(raw: &str) -> anyhow::Result<GatewayConfig> {
    Ok(toml::from_str(raw)?)
}

fn edit(raw: &str, change: impl FnOnce(&mut GatewayConfig)) -> String {
    let mut candidate = parse(raw).unwrap();
    change(&mut candidate);
    let rendered = render_owned_config(raw, &candidate, KEYS, &[], parse).unwrap();
    assert_eq!(
        toml::to_string(&parse(&rendered).unwrap()).unwrap(),
        toml::to_string(&candidate).unwrap(),
        "{rendered}"
    );
    rendered
}

fn upstream(name: &str) -> labby_runtime::gateway_config::UpstreamConfig {
    toml::from_str(&format!(
        "name = \"{name}\"\nurl = \"http://127.0.0.1:9/mcp\""
    ))
    .unwrap()
}

#[test]
fn an_edit_that_changes_nothing_leaves_every_byte() {
    assert_eq!(edit(HAND_WRITTEN, |_| {}), HAND_WRITTEN);
    let crlf = HAND_WRITTEN.replace('\n', "\r\n");
    assert_eq!(edit(&crlf, |_| {}), crlf);
}

#[test]
fn an_edit_keeps_windows_line_endings() {
    let crlf = HAND_WRITTEN.replace('\n', "\r\n");
    let rendered = edit(&crlf, |cfg| cfg.upstream_request_timeout_ms = Some(60_000));
    assert_eq!(rendered, crlf.replace("45000 # ms", "60000 # ms"));
}

#[test]
fn windows_line_endings_do_not_change_newlines_in_values() {
    let raw = HAND_WRITTEN.replace('\n', "\r\n");
    let rendered = edit(&raw, |cfg| {
        cfg.upstream[0]
            .headers
            .insert("note".into(), "first\nsecond".into());
    });
    assert!(!rendered.replace("\r\n", "").contains('\n'));
    assert_eq!(
        parse(&rendered).unwrap().upstream[0].headers["note"],
        "first\nsecond"
    );
}

#[test]
fn a_changed_value_keeps_its_comment_and_everything_else() {
    let rendered = edit(HAND_WRITTEN, |cfg| {
        cfg.upstream_request_timeout_ms = Some(60_000);
        cfg.code_mode.enabled = true;
        cfg.upstream[1].expose_tools = Some(vec!["one".into(), "two".into()]);
    });
    let expected = HAND_WRITTEN
        .replace("45000 # ms", "60000 # ms")
        .replace("enabled = false", "enabled = true")
        .replace("[\"one\"] # reviewed", "[\"one\", \"two\"] # reviewed");
    assert_eq!(rendered, expected);
}

#[test]
fn adding_then_removing_an_entry_restores_the_file() {
    let added = edit(HAND_WRITTEN, |cfg| cfg.upstream.push(upstream("gamma")));
    assert!(added.contains("name = \"gamma\""), "{added}");
    assert!(!added.contains("task_after_ms"), "{added}");
    for line in HAND_WRITTEN.lines() {
        assert!(added.contains(line), "lost {line:?} in\n{added}");
    }
    let removed = edit(&added, |cfg| {
        cfg.upstream.pop();
    });
    assert_eq!(removed, HAND_WRITTEN);
}

#[test]
fn removing_the_first_entry_keeps_the_file_header_and_other_entries() {
    let raw = "# Header.\n\n# About alpha.\n[[upstream]]\nname = \"alpha\"\nurl = \"http://127.0.0.1:1/mcp\"\n\n# About beta.\n[[upstream]]\nname = \"beta\"\nurl = \"http://127.0.0.1:2/mcp\"\n";
    let rendered = edit(raw, |cfg| {
        cfg.upstream.remove(0);
    });
    assert_eq!(
        rendered,
        "# Header.\n\n\n# About beta.\n[[upstream]]\nname = \"beta\"\nurl = \"http://127.0.0.1:2/mcp\"\n"
    );
    let rendered = edit(&rendered, |cfg| cfg.upstream.clear());
    assert_eq!(rendered, "# Header.\n\n\n");
}

#[test]
fn a_renamed_entry_is_edited_in_place() {
    let rendered = edit(HAND_WRITTEN, |cfg| cfg.upstream[0].name = "omega".into());
    assert_eq!(rendered, HAND_WRITTEN.replace("\"alpha\"", "\"omega\""));
}

#[test]
fn a_section_missing_from_the_file_gains_only_the_changed_value() {
    let rendered = edit("# Notes only", |cfg| cfg.code_mode.enabled = false);
    assert_eq!(rendered, "# Notes only\n[code_mode]\nenabled = false\n");
}

#[test]
fn a_cleared_optional_value_is_removed() {
    let rendered = edit(HAND_WRITTEN, |cfg| {
        cfg.upstream_request_timeout_ms = None;
        cfg.upstream[1].expose_tools = None;
    });
    assert!(
        !rendered.contains("upstream_request_timeout_ms"),
        "{rendered}"
    );
    assert!(!rendered.contains("expose_tools"), "{rendered}");
    assert!(rendered.contains("# The media server."), "{rendered}");
}

#[test]
fn inline_and_dotted_spellings_are_edited() {
    let raw = "# Inline.\n\ncode_mode.enabled = false\ngateway = { extra_stdio_commands = [\"a\"] }\nupstream = [{ name = \"alpha\", url = \"http://127.0.0.1:1/mcp\" }]\n";
    let rendered = edit(raw, |cfg| {
        cfg.code_mode.enabled = true;
        cfg.gateway.disable_spawn_guard = true;
        cfg.upstream.push(upstream("beta"));
    });
    assert!(rendered.starts_with("# Inline.\n\n"), "{rendered}");
    assert!(rendered.contains("code_mode.enabled = true"), "{rendered}");
}

#[test]
fn reordered_entries_are_written_in_their_new_order() {
    let rendered = edit(HAND_WRITTEN, |cfg| cfg.upstream.reverse());
    assert!(rendered.starts_with("# Household gateway."), "{rendered}");
    assert!(rendered.contains("answer = 42 # not ours"), "{rendered}");
    assert!(
        rendered.contains("# Off until the runner is sized."),
        "{rendered}"
    );
}

#[test]
fn an_explicit_key_goes_below_the_header() {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Versioned {
        #[serde(default = "one")]
        config_version: u32,
    }
    fn one() -> u32 {
        1
    }
    let rendered = render_owned_config(
        "# Header.\n\n[other]\na = 1\n",
        &Versioned { config_version: 1 },
        &["config_version"],
        &["config_version"],
        |raw| Ok(toml::from_str(raw)?),
    )
    .unwrap();
    assert!(
        rendered.starts_with("# Header.\n\nconfig_version = 1\n"),
        "{rendered}"
    );
    assert!(rendered.ends_with("[other]\na = 1\n"), "{rendered}");
}

#[test]
fn comments_leave_and_stay_with_the_entry_they_touch() {
    let raw = "[[upstream]]
name = \"alpha\"
url = \"http://127.0.0.1:1/mcp\"
# alpha: enabled = false

# About beta.
[[upstream]]
name = \"beta\"
url = \"http://127.0.0.1:2/mcp\"

[upstream.headers]
x-one = \"1\"
# beta: x-two = \"2\"

# ---- Runner ----

# Sized later.
[code_mode]
enabled = false
# code mode: kinds
";
    let without_beta = edit(raw, |cfg| {
        cfg.upstream.pop();
    });
    assert_eq!(
        without_beta,
        "[[upstream]]
name = \"alpha\"
url = \"http://127.0.0.1:1/mcp\"
# alpha: enabled = false

# ---- Runner ----

# Sized later.
[code_mode]
enabled = false
# code mode: kinds
"
    );
    let without_alpha = edit(raw, |cfg| {
        cfg.upstream.remove(0);
    });
    assert!(
        without_alpha.starts_with("\n# About beta.\n[[upstream]]"),
        "{without_alpha}"
    );
    assert!(!without_alpha.contains("# alpha:"), "{without_alpha}");

    let added = edit(raw, |cfg| cfg.upstream.push(upstream("gamma")));
    assert!(
        added.contains("# beta: x-two = \"2\"\n\n[[upstream]]\nname = \"gamma\""),
        "{added}"
    );
    assert!(
        added.contains("\n\n# ---- Runner ----\n\n# Sized later.\n[code_mode]"),
        "{added}"
    );
    let restored = edit(&added, |cfg| {
        cfg.upstream.pop();
    });
    assert_eq!(restored, raw);
}

#[test]
fn another_entry_in_the_same_place_inherits_nothing() {
    let raw = "# About alpha.\n[[upstream]]\nname = \"alpha\"\nurl = \"http://127.0.0.1:1/mcp\"\nfuture_secret = \"s3cret\"\n";
    let rendered = edit(raw, |cfg| cfg.upstream = vec![upstream("beta")]);
    assert!(!rendered.contains("s3cret"), "{rendered}");
    assert!(!rendered.contains("alpha"), "{rendered}");
}

#[test]
fn repeated_names_edit_their_own_entry() {
    let raw = "[[upstream]]\nname = \"twin\"\nurl = \"http://127.0.0.1:1/mcp\"\nmark = 1\n\n[[upstream]]\nname = \"twin\"\nurl = \"http://127.0.0.1:2/mcp\"\nmark = 2\n";
    let rendered = edit(raw, |cfg| {
        cfg.upstream.remove(0);
    });
    assert!(rendered.contains("mark = 2"), "{rendered}");
    assert!(!rendered.contains("mark = 1"), "{rendered}");
}

#[test]
fn an_edit_that_cannot_read_back_as_intended_is_refused() {
    #[derive(serde::Serialize)]
    struct Fixed {
        value: u32,
    }
    // An unrelated line of the file keeps overriding the value.
    let parse = |raw: &str| {
        let value = u32::from(!raw.contains("pinned"));
        Ok(Fixed { value })
    };
    let error = render_owned_config(
        "pinned = true\nvalue = 0\n",
        &Fixed { value: 1 },
        &["value"],
        &[],
        parse,
    )
    .unwrap_err();
    assert!(error.to_string().contains("as intended"), "{error}");
}

#[test]
fn settings_that_do_not_load_are_replaced_beside_the_other_sections() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let cfg = GatewayConfig {
        upstream: vec![upstream("alpha")],
        ..Default::default()
    };
    for (raw, kept) in [
        (
            "upstream = 7\n\n[vendor.example]\nanswer = 42 # ours\n",
            true,
        ),
        ("not toml = [", false),
    ] {
        std::fs::write(&path, raw).unwrap();
        crate::gateway::config::write_gateway_config(&path, &cfg).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert_eq!(written.contains("answer = 42 # ours"), kept, "{written}");
        assert_eq!(parse(&written).unwrap().upstream.len(), 1, "{written}");
    }
}

/// Deterministic pseudo-random choices, so a failure repeats with its seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap() % sides
    }

    fn flip(&mut self) -> bool {
        self.roll(2) == 0
    }
}

/// One hand-written entry. Every line of it carries its mark.
fn written_entry(dice: &mut Dice, table: &str, mark: &str) -> String {
    let mut text = format!("# about {mark}\n[[{table}]] # head {mark}\n");
    let name = ["name", "\"name\"", "'name'", "name  "][dice.roll(4)];
    text += &format!("{name} = \"ünï.[{mark}] #\"\n");
    text += &format!("url = 'http://127.0.0.1:1/{mark}' # url {mark}\n");
    if dice.flip() {
        text += &format!("future_key = \"future {mark}\"\n");
    }
    if dice.flip() {
        text += "enabled = false\n";
    }
    if dice.flip() {
        text += &format!("priority = 2.5 # priority {mark}\n");
    }
    if dice.flip() {
        text += &format!("expose_tools = [\n  \"a {mark}\", # first {mark}\n  \"b\",\n]\n");
    }
    match dice.roll(4) {
        0 => text += &format!("headers = {{ x-a = \"secret {mark}\", \"x b\" = \"2\" }}\n"),
        1 => text += &format!("headers.x-a = \"secret {mark}\"\nheaders.\"x b\" = \"2\"\n"),
        2 => text += &format!("\n[{table}.headers]\nx-a = \"secret {mark}\"\n'x b' = \"2\"\n"),
        _ => {}
    }
    if dice.flip() {
        text += &format!("# tail {mark}\n");
    }
    text + "\n"
}

fn written_file(dice: &mut Dice, next: &mut usize) -> String {
    let mut text = String::new();
    if dice.flip() {
        text += "# file header\n#\n\n";
    }
    if dice.flip() {
        text += "upstream_request_timeout_ms = 1_000 # timeout note\n\n";
    }
    let dotted = dice.roll(4) == 0;
    if dotted {
        text += "code_mode.enabled = false # code note\n\n";
    }
    let mut sections = vec!["# vendor note\n[vendor.\"a b\"]\nupstream = \"kept\"\n\n".to_string()];
    if !dotted && dice.flip() {
        sections.push(
            "# code header\n[code_mode]\nenabled = false # code note\nfuture = 1\n\n".to_string(),
        );
    }
    for _ in 0..dice.roll(5) {
        *next += 1;
        sections.push(written_entry(dice, "upstream", &format!("x{next}x")));
    }
    for _ in 0..dice.roll(3) {
        *next += 1;
        sections.push(written_entry(
            dice,
            "upstream_pending",
            &format!("x{next}x"),
        ));
    }
    while !sections.is_empty() {
        text += &sections.swap_remove(dice.roll(sections.len()));
    }
    if dice.flip() {
        text += "# end note\n";
    }
    text
}

fn mark_of(entry: &labby_runtime::gateway_config::UpstreamConfig) -> String {
    let url = entry.url.as_deref().unwrap();
    url.rsplit('/').next().unwrap().to_string()
}

fn random_change(dice: &mut Dice, cfg: &mut GatewayConfig, next: &mut usize) {
    *next += 1;
    let mark = format!("x{next}x");
    let count = cfg.upstream.len();
    match dice.roll(12) {
        0 | 1 => {
            let mut entry = upstream(&format!("new {mark}"));
            entry.url = Some(format!("http://127.0.0.1:1/{mark}"));
            if dice.flip() {
                entry
                    .headers
                    .insert("x-n".into(), format!("secret {mark}\n\"q\""));
            }
            cfg.upstream.push(entry);
        }
        2 if !cfg.upstream_pending.is_empty() => {
            let index = dice.roll(cfg.upstream_pending.len());
            let approved = cfg.upstream_pending.remove(index);
            cfg.upstream.push(approved);
        }
        3 => {
            cfg.upstream_request_timeout_ms = dice.flip().then_some(2_000);
        }
        4 => cfg.code_mode.enabled = !cfg.code_mode.enabled,
        5 => {
            cfg.code_mode = Default::default();
        }
        _ if count == 0 => {}
        6 | 7 => {
            cfg.upstream.remove(dice.roll(count));
        }
        choice => {
            let entry = &mut cfg.upstream[dice.roll(count)];
            match choice {
                8 => entry.name = format!("renamed {next}"),
                9 => {
                    entry.headers.remove("x-a");
                    entry.priority = 1.0;
                }
                10 => {
                    entry.enabled = !entry.enabled;
                    entry.expose_tools = dice.flip().then(|| vec!["c".into()]);
                }
                _ => {
                    entry.headers.clear();
                    entry.headers_env.insert("x y".into(), "NAME".into());
                }
            }
        }
    }
}

#[test]
fn random_edits_of_random_files_read_back_and_keep_comments_in_place() {
    for seed in 0..500_u64 {
        let mut dice = Dice(seed);
        let mut next = 0;
        let mut raw = written_file(&mut dice, &mut next);
        let crlf = dice.roll(4) == 0;
        if crlf {
            raw = raw.replace('\n', "\r\n");
        }
        for step in 0..6 {
            let before = raw.clone();
            let mut after = parse(&raw).unwrap();
            random_change(&mut dice, &mut after, &mut next);
            // `edit` checks that the file reads back as exactly this change.
            raw = edit(&raw, |cfg| *cfg = after.clone());
            let context =
                format!("seed {seed} step {step}\n--- before\n{before}\n--- after\n{raw}");

            let entries = || after.upstream.iter().chain(&after.upstream_pending);
            let kept: Vec<String> = entries().map(mark_of).collect();
            let mut owner = String::new();
            for line in raw.lines() {
                for id in 1..=next {
                    let mark = format!("x{id}x");
                    assert!(
                        !line.contains(&mark) || kept.contains(&mark),
                        "{mark} was removed, {context}"
                    );
                }
                // Comments describe the entry they stand on or below.
                if let Some(mark) = line.strip_prefix("# about ") {
                    owner = mark.to_string();
                } else if line.starts_with("[[") {
                    let mark = line.split("# head ").nth(1).unwrap_or_default();
                    assert!(mark.is_empty() || mark == owner, "{line}, {context}");
                    owner = mark.to_string();
                } else if let Some(url) = line.split("127.0.0.1:1/").nth(1) {
                    let mark = url.split(['\'', '"']).next().unwrap();
                    assert!(owner.is_empty() || mark == owner, "{line}, {context}");
                    owner = mark.to_string();
                } else if let Some(mark) = line.strip_prefix("# tail ") {
                    assert_eq!(mark, owner, "{line}, {context}");
                }
            }
            for note in [
                "# file header",
                "# vendor note",
                "upstream = \"kept\"",
                "# end note",
            ] {
                assert_eq!(
                    before.contains(note),
                    raw.contains(note),
                    "{note}, {context}"
                );
            }
            for id in 1..=next {
                let about = format!("# about x{id}x");
                let stayed = entries().any(|entry| mark_of(entry) == format!("x{id}x"));
                let moved = after
                    .upstream
                    .last()
                    .is_some_and(|e| mark_of(e) == format!("x{id}x"));
                if before.contains(&about) && stayed && !moved {
                    assert!(raw.contains(&about), "{about}, {context}");
                }
            }
        }
    }
}
