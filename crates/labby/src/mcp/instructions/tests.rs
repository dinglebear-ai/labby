use super::{CodeModeInstructions, CodeModeLimits, InstructionsContext, server_instructions};

/// Claude Code before 2.1.296 showed only this many characters.
const OLDEST_CLIENT_CUT: usize = 2048;
/// OpenAI asks for the most important guidance in this many characters.
const FIRST_LOOK: usize = 512;

fn context(read_tool: bool) -> InstructionsContext {
    InstructionsContext {
        skills: true,
        own_skills: true,
        stash: true,
        code_mode: Some(CodeModeInstructions {
            native_services: true,
            read_tool,
            limits: Some(CodeModeLimits {
                timeout_ms: 300_000,
                max_calls: 512,
                max_response_bytes: 1_048_576,
                max_response_tokens: 100_000,
            }),
        }),
    }
}

#[test]
fn fullest_instructions_fit_the_shortest_client_cut() {
    for read_tool in [true, false] {
        let text = server_instructions(&context(read_tool));
        let length = text.encode_utf16().count();
        assert!(length <= OLDEST_CLIENT_CUT, "{length} characters: {text}");
    }
}

#[test]
fn finding_tools_and_safety_come_in_the_first_look() {
    for read_tool in [true, false] {
        let text = server_instructions(&context(read_tool));
        let first: String = text.chars().take(FIRST_LOOK).collect();
        for needed in [
            "codemode.search()",
            "`labby::stash`",
            "Access is not permission",
            "does not undo a write",
            "Keep secrets out of output and files.",
        ] {
            assert!(first.contains(needed), "{needed} missing from: {first}");
        }
    }
}

#[test]
fn only_what_the_route_serves_is_described() {
    let bare = server_instructions(&InstructionsContext::default());
    assert!(!bare.contains("codemode"), "{bare}");
    assert!(!bare.contains("skills/list"), "{bare}");
    assert!(!bare.to_lowercase().contains("stash"), "{bare}");
    assert!(bare.contains("Access is not permission"), "{bare}");

    let skills_only = server_instructions(&InstructionsContext {
        skills: true,
        ..Default::default()
    });
    assert!(skills_only.contains("skills/list"), "{skills_only}");
    assert!(!skills_only.contains("codemode"), "{skills_only}");
    assert!(!skills_only.contains("skill://labby/"), "{skills_only}");
}

#[test]
fn read_tool_and_limits_are_named_only_when_known() {
    let mut off = context(false);
    off.code_mode.as_mut().expect("code mode").limits = None;
    let text = server_instructions(&off);
    assert!(!text.contains("codemode_read"), "{text}");
    assert!(!text.contains("Current limits"), "{text}");
    assert!(server_instructions(&context(true)).contains("codemode_read"));
}

#[test]
fn stash_is_named_the_way_this_route_reaches_it() {
    let text = server_instructions(&InstructionsContext {
        stash: true,
        ..Default::default()
    });
    assert!(text.contains("the `stash` tool"), "{text}");
    assert!(!text.contains("labby::stash"), "{text}");
    assert!(!text.contains("callTool"), "{text}");
}
