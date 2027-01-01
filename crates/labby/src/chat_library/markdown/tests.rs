use super::*;

const REVIEWER: &str = "---\nname: reviewer\ndescription: Reviews a diff\ntools: Read, Bash(git log, git diff)\nmodel: opus\ncolor: red\nmaxTurns: 4\n---\n\nYou review.\n\nRun ${CLAUDE_PLUGIN_ROOT}/scripts/check.sh.\n";

#[test]
fn a_claude_agent_becomes_a_codex_one() {
    let agent = parse(REVIEWER, "file").unwrap();
    assert_eq!(agent.name, "reviewer");
    assert_eq!(
        agent.tools.as_deref().unwrap(),
        ["Read", "Bash(git log, git diff)"]
    );
    assert_eq!(agent.lost, ["maxTurns", "model", "tools"]);
    let codex = agent.codex_toml("reviewer", "/kit");
    let codex: toml::Table = codex.parse().unwrap();
    assert_eq!(codex.keys().collect::<Vec<_>>().len(), 3, "{codex}");
    assert_eq!(codex["name"].as_str(), Some("reviewer"));
    assert_eq!(codex["description"].as_str(), Some("Reviews a diff"));
    assert_eq!(
        codex["developer_instructions"].as_str(),
        Some("You review.\n\nRun /kit/scripts/check.sh.")
    );
}

#[test]
fn a_model_that_codex_has_stays_and_claudes_do_not() {
    let model = |name: &str| {
        let text =
            format!("---\ndescription: d\nmodel: {name}\nmodel_reasoning_effort: high\n---\nx");
        let agent = parse(&text, "file").unwrap();
        let codex: toml::Table = agent.codex_toml("file", "").parse().unwrap();
        assert_eq!(codex["model_reasoning_effort"].as_str(), Some("high"));
        codex
            .get("model")
            .map(|model| model.as_str().unwrap().to_owned())
    };
    assert_eq!(model("gpt-5.6-sol").as_deref(), Some("gpt-5.6-sol"));
    for claude in [
        "inherit",
        "sonnet",
        "opus[1m]",
        "claude-opus-5",
        "us.anthropic.claude-haiku-5",
    ] {
        assert_eq!(model(claude), None, "{claude}");
    }
}

#[test]
fn a_description_that_is_no_valid_yaml_is_read_as_claude_code_does() {
    let text = "---\nname: helper\ndescription: Use this when: the user asks. Examples: <example>user: \"hi\"</example>\ntools: [\"Read\", \"Grep\"]\n---\nHelp.";
    let agent = parse(text, "file").unwrap();
    assert_eq!(
        agent.description,
        "Use this when: the user asks. Examples: <example>user: \"hi\"</example>"
    );
    assert_eq!(agent.name, "helper");
}

#[test]
fn what_is_no_agent_is_left_out() {
    assert_eq!(parse("# Agents\n\nHow to write one.\n", "README"), None);
    assert_eq!(parse("---\nname: x\n---\nbody", "x"), None);
    assert_eq!(parse("---\ndescription: never closed\n", "x"), None);
    let named_by_file = parse("---\r\ndescription: d\r\n---\r\nbody\r\n", "by-file").unwrap();
    assert_eq!(named_by_file.name, "by-file");
    assert!(named_by_file.has_body());
    assert!(!parse("---\ndescription: d\n---\n", "x").unwrap().has_body());
}

#[test]
fn a_codex_agent_needs_what_codex_needs() {
    let good = "name = \"a\"\ndescription = \"d\"\ndeveloper_instructions = \"i\"\nsandbox_mode = \"read-only\"";
    assert_eq!(parse_codex(good), Ok(("a".to_owned(), "d".to_owned())));
    assert!(parse_codex("name = ").is_err());
    assert!(parse_codex("name = \"a\"\ndescription = \"d\"").is_err());
}
