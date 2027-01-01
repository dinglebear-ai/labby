//! The server instructions Labby sends with `initialize` and `server/discover`.
//!
//! Clients cut these off: Claude Code at 4,096 characters (2,048 before
//! 2.1.296), and OpenAI asks for a first 512 characters that stand alone. So
//! the order is deliberate: how to find a tool, when to use Stash and the
//! safety rules come first, then skills, then detail. Say only what the tool descriptions do
//! not, and only what this route serves. Long-form guidance belongs in the
//! `using-codemode`, `using-snippets` and `using-labby` skills.

/// What the instructions may describe on this route.
#[derive(Debug, Clone, Default)]
pub(super) struct InstructionsContext {
    /// Skills are served on this route.
    pub(super) skills: bool,
    /// Labby's own skills are served too, not only a Loadout's chosen ones.
    pub(super) own_skills: bool,
    pub(super) stash: bool,
    pub(super) code_mode: Option<CodeModeInstructions>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct CodeModeInstructions {
    /// Labby's own services are the `labby` upstream, so Stash is
    /// `labby::stash` rather than a listed tool.
    pub(super) native_services: bool,
    /// `codemode_read` is advertised next to `codemode`.
    pub(super) read_tool: bool,
    /// `None` while the configuration is being updated.
    pub(super) limits: Option<CodeModeLimits>,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CodeModeLimits {
    pub(super) timeout_ms: u64,
    pub(super) max_calls: u64,
    pub(super) max_response_bytes: usize,
    pub(super) max_response_tokens: usize,
}

const SAFETY: &str = "Access is not permission: do only what the user asked. A timeout or error does not undo a write: check `side_effects` and the real state before retrying. Keep secrets out of output and files.";

const SKILLS: &str = "Skills guide specific tasks. Call `skills/list`, then `skills/get` with a `skill://` URI and `resources/read` for its files (MCP extension `io.modelcontextprotocol/skills`).";

const SKILLS_FALLBACK: &str = " If your client can't call those, use `codemode.listSkills()`, `codemode.getSkill(uri)` and `codemode.readSkill(uri)`.";

const OWN_SKILL: &str = " For Labby itself, start with `skill://labby/using-labby/SKILL.md`.";

const OWN_SKILLS: &str = " Start with `skill://labby/using-codemode/SKILL.md` for calls and files. Also: `using-snippets` (saved scripts), `making-pages` (visual pages), `using-labby` (running Labby).";

const STASH_NATIVE: &str = "Stash keeps any file, in folders, and can share it: `callTool(\"labby::stash\", { action: \"help\" })` lists what it can do. To hand a file to another agent, pass its `stash://` URI, which `codemode.readResource(uri)` opens.";

const STASH_TOOL: &str = "Stash keeps any file, in folders, and can share it. Start with `{ action: \"help\" }`. Pass a file's `stash://` URI to hand it to another agent.";

const CODE_MODE: &str = "Search also finds skills, prompts, commands, subagents and saved snippets. JavaScript variables do not carry over between runs. `codemode.listResources(server)` lists a server's resources; administrators can pass `\"labby\"` for Labby's status and limits.";

const FILES: &str = "For large output, `writeArtifact(path, text, { contentType })` returns an `artifact_id` (if you are signed in) for `codemode.readArtifact(id)` in later runs. Old artifacts are removed. To give an upstream tool a file, pass `{ artifact: id }` or `{ stash: id }`, adding `as: \"base64\"` or `as: \"text\"` if it takes contents as a string. Files a tool returns are saved as artifacts.";

/// Render the instructions for one route.
pub(super) fn server_instructions(context: &InstructionsContext) -> String {
    let mut out = String::from("Labby connects you to the user's MCP servers, skills and files.");
    let native = context
        .code_mode
        .as_ref()
        .is_some_and(|code_mode| code_mode.native_services);
    if let Some(code_mode) = &context.code_mode {
        out.push_str(" The servers' tools are not in your tool list: before you say something can't be done, search with `codemode.search()` in ");
        out.push_str(if code_mode.read_tool {
            "`codemode` or read-only `codemode_read`."
        } else {
            "`codemode`."
        });
    }
    if context.stash {
        out.push_str(
            " Save what the user should keep or another agent needs in their Stash, with ",
        );
        out.push_str(if native {
            "`labby::stash`."
        } else {
            "the `stash` tool."
        });
    }
    push_paragraph(&mut out, SAFETY);
    if context.skills {
        push_paragraph(&mut out, SKILLS);
        if context.code_mode.is_some() {
            out.push_str(SKILLS_FALLBACK);
        }
        if context.own_skills {
            out.push_str(if context.code_mode.is_some() {
                OWN_SKILLS
            } else {
                OWN_SKILL
            });
        }
    }
    if context.stash {
        push_paragraph(&mut out, if native { STASH_NATIVE } else { STASH_TOOL });
    }
    if let Some(code_mode) = &context.code_mode {
        push_paragraph(&mut out, CODE_MODE);
        push_paragraph(&mut out, FILES);
        if code_mode.read_tool {
            out.push_str(" `codemode_read` can't write them.");
        }
        if let Some(limits) = code_mode.limits {
            push_paragraph(
                &mut out,
                &format!(
                    "Current limits for one run: {} ms, {} tool calls, and a response of {} bytes or about {} tokens. These override the tool description.",
                    limits.timeout_ms,
                    limits.max_calls,
                    limits.max_response_bytes,
                    limits.max_response_tokens
                ),
            );
        }
    }
    out
}

fn push_paragraph(out: &mut String, paragraph: &str) {
    out.push_str("\n\n");
    out.push_str(paragraph);
}

#[cfg(test)]
mod tests;
