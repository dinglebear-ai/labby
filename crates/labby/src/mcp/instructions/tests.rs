use super::{
    CodeModeInstructions, CodeModeLimits, InstructionsContext, OWN_SKILLS, OWN_SKILLS_ADMIN,
    StashAccess, server_instructions,
};

/// Claude Code before 2.1.296 showed only this many characters.
const OLDEST_CLIENT_CUT: usize = 2048;
/// OpenAI asks for the most important guidance in this many characters.
const FIRST_LOOK: usize = 512;

/// Every combination a caller can have, with the widest numbers allowed.
fn every_context() -> Vec<InstructionsContext> {
    let mut all = Vec::new();
    for (execute, read) in [(true, true), (true, false), (false, true), (false, false)] {
        for stash in [
            None,
            Some(StashAccess::CodeMode),
            Some(StashAccess::Tool),
            Some(StashAccess::ReadOnlyTool),
            Some(StashAccess::TeamTool),
        ] {
            for admin in [true, false] {
                all.push(InstructionsContext {
                    skills: true,
                    own_skills: true,
                    stash,
                    code_mode: (execute || read).then_some(CodeModeInstructions {
                        execute,
                        read,
                        admin,
                        resources: true,
                        artifacts: true,
                        limits: CodeModeLimits {
                            timeout_ms: 300_000,
                            max_calls: 2048,
                            max_response_bytes: 1_048_576,
                            max_response_tokens: 256_000,
                        },
                    }),
                });
            }
        }
    }
    all
}

#[test]
fn every_caller_gets_text_within_the_shortest_client_cut() {
    for context in every_context() {
        let text = server_instructions(&context);
        let length = text.encode_utf16().count();
        assert!(length <= OLDEST_CLIENT_CUT, "{length} characters: {text}");
    }
}

#[test]
fn finding_tools_stash_and_safety_come_in_the_first_look() {
    for context in every_context() {
        let text = server_instructions(&context);
        let first: String = text.chars().take(FIRST_LOOK).collect();
        for needed in [
            context.code_mode.as_ref().map(|_| "codemode.search()"),
            context.stash.map(|stash| match stash {
                StashAccess::CodeMode => "`labby::stash`.",
                _ => "`stash` tool",
            }),
            Some("Access is not permission"),
            Some("does not undo a write"),
            Some("Keep secrets out of output and files."),
        ]
        .into_iter()
        .flatten()
        {
            assert!(first.contains(needed), "{needed} missing from: {first}");
        }
    }
}

#[test]
fn a_bare_context_names_no_feature() {
    let bare = server_instructions(&InstructionsContext::default());
    assert!(!bare.contains("codemode"), "{bare}");
    assert!(!bare.contains("skills/list"), "{bare}");
    assert!(!bare.to_lowercase().contains("stash"), "{bare}");
    assert!(bare.contains("Access is not permission"), "{bare}");
}

#[cfg(feature = "skills")]
#[test]
fn every_skill_named_is_bundled() {
    for name in [
        "using-codemode",
        "using-snippets",
        "making-pages",
        "using-labby",
    ] {
        assert!(
            format!("{OWN_SKILLS}{OWN_SKILLS_ADMIN}").contains(name),
            "{name}"
        );
        let uri = format!("skill://labby/{name}/SKILL.md");
        assert!(crate::skills::is_bundled_skill_uri(&uri), "{uri}");
    }
}

#[test]
fn schema_guidance_only_appears_for_code_mode_callers() {
    for context in every_context() {
        let text = server_instructions(&context);
        assert_eq!(
            text.contains("codemode.describe(path)"),
            context.code_mode.is_some()
        );
    }
}
