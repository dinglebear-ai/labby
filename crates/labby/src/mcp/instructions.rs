//! The server instructions Labby sends with `initialize` and `server/discover`.
//!
//! Clients cut these off: Claude Code at 4,096 characters (2,048 before
//! 2.1.296), and OpenAI asks for a first 512 characters that stand alone. So
//! the order is deliberate: how to find a tool, when to use Stash and the
//! safety rules come first, then skills, then detail. Say only what the tool
//! descriptions do not, and only what this caller can use on this route.
//! Long-form guidance belongs in the `using-codemode`, `using-snippets` and
//! `using-labby` skills.

use super::peer_contract::PeerContract;

/// What the instructions may describe to one caller on one route.
#[derive(Debug, Clone, Default)]
pub(super) struct InstructionsContext {
    /// Skills are served on this route.
    pub(super) skills: bool,
    /// Labby's own skills are served too, not only a Loadout's chosen ones.
    pub(super) own_skills: bool,
    pub(super) stash: Option<StashAccess>,
    pub(super) code_mode: Option<CodeModeInstructions>,
}

/// How this caller reaches Stash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StashAccess {
    /// As `labby::stash` inside `codemode`, with `{ stash: id }` file handles.
    CodeMode,
    /// As the listed `stash` tool.
    Tool,
    /// As the listed `stash` tool, for a caller who may only read.
    ReadOnlyTool,
    /// As the listed `stash` tool, bound to the route's Team.
    TeamTool,
}

/// Code Mode as this caller sees it. At least one of `execute` and `read` holds.
#[derive(Debug, Clone, Default)]
pub(super) struct CodeModeInstructions {
    /// `codemode` is listed.
    pub(super) execute: bool,
    /// `codemode_read` is listed.
    pub(super) read: bool,
    /// An administrator on the root route: saved snippets and Labby's own
    /// resources are open to scripts.
    pub(super) admin: bool,
    /// Resources are served on this route.
    pub(super) resources: bool,
    /// Runs can keep artifacts for later. A Team route cannot.
    pub(super) artifacts: bool,
    pub(super) limits: CodeModeLimits,
}

#[derive(Debug, Clone, Copy, Default)]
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

const OWN_SKILLS: &str = " Start with `skill://labby/using-codemode/SKILL.md` for calls and files. Also: `making-pages` (visual pages), `using-labby` (running Labby)";

const OWN_SKILLS_ADMIN: &str = ", `using-snippets` (saved scripts)";

const STASH_CODE_MODE: &str = "Stash keeps and shares files, in folders: `callTool(\"labby::stash\", { action: \"help\" })` lists its actions. To save a file from a disk, use `stash.upload_link`, never base64. Give the user a file's `open_url`, and another agent its `stash://` URI, which `codemode.readResource(uri)` opens.";

const STASH_TOOL: &str = "Stash keeps and shares files, in folders: call `stash` with `{ action: \"help\" }` to see its actions. To save a file from a disk, use `stash.upload_link`, never base64. Give the user a file's `open_url`, and another agent its `stash://` URI.";

const STASH_FILES: &str = "Stash files have `stash://` URIs. Call `stash` with `{ action: \"help\" }` to see what it can do.";

const ARTIFACTS: &str = "For large output, `writeArtifact(path, text, { contentType })` returns an `artifact_id` that only you can open later, with `codemode.readArtifact(id)`.";

const ARTIFACTS_IN_STASH: &str =
    " It also puts a copy in Stash for a while; add `stash: { folder }` to keep it.";

const ARTIFACTS_EXPIRE: &str = " Old artifacts are removed.";

const ARTIFACTS_AS_INPUT: &str = " To give an upstream tool a file, pass ";

const ARTIFACTS_END: &str = ", plus `as: \"base64\"` or `as: \"text\"` if it takes a string.";

/// Render the instructions for one caller.
pub(super) fn server_instructions(context: &InstructionsContext) -> String {
    let mut out = String::from("Labby connects you to the user's MCP servers, skills and files.");
    if let Some(code_mode) = &context.code_mode {
        out.push_str(" Most of their tools are not in your list: before you say something can't be done, search with `codemode.search()` in ");
        out.push_str(match (code_mode.execute, code_mode.read) {
            (true, true) => "`codemode` or read-only `codemode_read`.",
            (true, false) => "`codemode`.",
            (false, _) => "`codemode_read`, which can only read.",
        });
    }
    out.push_str(match context.stash {
        Some(StashAccess::CodeMode) => {
            " To keep a file for the user or pass one to another agent, use their Stash, `labby::stash`."
        }
        Some(StashAccess::Tool) => {
            " To keep a file for the user or pass one to another agent, use their Stash, the `stash` tool."
        }
        Some(StashAccess::ReadOnlyTool) => " The `stash` tool opens the user's stored files.",
        Some(StashAccess::TeamTool) => {
            " The `stash` tool holds the Team's shared files, which every member can read."
        }
        None => "",
    });
    push_paragraph(&mut out, SAFETY);
    if context.skills {
        push_paragraph(&mut out, SKILLS);
        if context.code_mode.is_some() {
            out.push_str(SKILLS_FALLBACK);
        }
        if context.own_skills {
            match &context.code_mode {
                None => out.push_str(OWN_SKILL),
                Some(code_mode) => {
                    out.push_str(OWN_SKILLS);
                    if code_mode.admin {
                        out.push_str(OWN_SKILLS_ADMIN);
                    }
                    out.push('.');
                }
            }
        }
    }
    match context.stash {
        Some(StashAccess::CodeMode) => push_paragraph(&mut out, STASH_CODE_MODE),
        Some(StashAccess::Tool) => push_paragraph(&mut out, STASH_TOOL),
        Some(StashAccess::ReadOnlyTool | StashAccess::TeamTool) => {
            push_paragraph(&mut out, STASH_FILES);
        }
        None => {}
    }
    if let Some(code_mode) = &context.code_mode {
        push_code_mode(&mut out, code_mode, context.stash);
    }
    out
}

fn push_code_mode(out: &mut String, code_mode: &CodeModeInstructions, stash: Option<StashAccess>) {
    push_paragraph(
        out,
        if code_mode.admin {
            "Search also finds skills, prompts, commands, subagents and saved snippets."
        } else {
            "Search also finds skills, prompts, commands and subagents."
        },
    );
    out.push_str(" JavaScript variables do not carry over between runs.");
    if code_mode.resources {
        out.push_str(" `codemode.listResources(server)` lists a server's resources");
        out.push_str(if code_mode.admin {
            "; pass `\"labby\"` for Labby's own status and limits."
        } else {
            "."
        });
    }
    if code_mode.execute && code_mode.artifacts {
        push_paragraph(out, ARTIFACTS);
        out.push_str(if stash == Some(StashAccess::CodeMode) {
            ARTIFACTS_IN_STASH
        } else {
            ARTIFACTS_EXPIRE
        });
        out.push_str(ARTIFACTS_AS_INPUT);
        out.push_str(if stash == Some(StashAccess::CodeMode) {
            "`{ artifact: id }` or `{ stash: id }`"
        } else {
            "`{ artifact: id }`"
        });
        out.push_str(ARTIFACTS_END);
        if code_mode.read {
            out.push_str(if stash == Some(StashAccess::CodeMode) {
                " `codemode_read` can open artifacts, but not write them or use Stash."
            } else {
                " `codemode_read` can open artifacts, but not write them."
            });
        }
    }
    let limits = code_mode.limits;
    push_paragraph(
        out,
        &format!(
            "Current limits per run: {} ms, {} tool calls, {} bytes or about {} tokens returned.",
            limits.timeout_ms,
            limits.max_calls,
            limits.max_response_bytes,
            limits.max_response_tokens
        ),
    );
}

fn push_paragraph(out: &mut String, paragraph: &str) {
    out.push_str("\n\n");
    out.push_str(paragraph);
}

impl PeerContract {
    /// What this caller's instructions may describe. Each part follows the same
    /// gates as `visible_tool_descriptors`.
    pub(super) async fn instructions_context(&self) -> InstructionsContext {
        let skills = cfg!(feature = "skills") && self.route_scope.exposes_skills();
        let base = InstructionsContext {
            skills,
            own_skills: skills && self.route_scope.only_skills().is_none(),
            ..InstructionsContext::default()
        };
        #[cfg(feature = "gateway")]
        let bound = {
            use super::peer_contract::ProjectPeerListing;
            match &self.audience.project_listing {
                ProjectPeerListing::Legacy => false,
                ProjectPeerListing::Unavailable => return InstructionsContext::default(),
                ProjectPeerListing::Bound { .. } => true,
            }
        };
        #[cfg(not(feature = "gateway"))]
        let bound = false;
        // A Project decides per action which of Labby's services it admits, so
        // its instructions name none of them.
        let stash = (!bound
            && self.audience.native_stash_caller
            && self.route_scope.exposes_tools()
            && self.route_scope.only_files().is_none()
            && self.service_visible_on_mcp("stash"))
        .then_some(());
        let stash = match stash {
            None => None,
            Some(()) if self.route_scope.bound_team_id().is_some() => Some(StashAccess::TeamTool),
            Some(()) if !self.stash_writes_allowed() => Some(StashAccess::ReadOnlyTool),
            Some(()) if self.stash_is_in_code_mode().await => Some(StashAccess::CodeMode),
            Some(()) => Some(StashAccess::Tool),
        };
        InstructionsContext {
            stash,
            code_mode: self.code_mode_instructions().await,
            ..base
        }
    }

    /// Saving and sharing need more than `lab:read`, as `codemode` does.
    fn stash_writes_allowed(&self) -> bool {
        self.audience.code_mode_execute_allowed
    }

    async fn stash_is_in_code_mode(&self) -> bool {
        self.code_mode_visibility().await.exposes_synthetic_tools()
            && self.code_mode_native_reachable().await
    }

    #[cfg(not(feature = "gateway"))]
    #[allow(clippy::unused_async)] // same call shape in both builds
    async fn code_mode_instructions(&self) -> Option<CodeModeInstructions> {
        None
    }

    #[cfg(feature = "gateway")]
    async fn code_mode_instructions(&self) -> Option<CodeModeInstructions> {
        let manager = self.gateway_manager.as_ref()?;
        if !self.code_mode_visibility().await.exposes_synthetic_tools()
            || !self.project_admits_code_mode()
        {
            return None;
        }
        let config = manager.code_mode_config().await;
        let execute = self.audience.code_mode_execute_allowed;
        let read = self.audience.code_mode_read_allowed && config.read_tool_enabled;
        (execute || read).then(|| CodeModeInstructions {
            execute,
            read,
            admin: self.audience.admin_apps_visible && self.route_scope.is_root(),
            resources: self.route_scope.exposes_resources(),
            artifacts: self.route_scope.bound_team_id().is_none(),
            limits: CodeModeLimits {
                timeout_ms: config.timeout_ms,
                max_calls: labby_codemode::effective_storage_limits()["max_calls_per_run"]
                    .as_u64()
                    .unwrap_or_default(),
                max_response_bytes: config.max_response_bytes,
                max_response_tokens: config.max_response_tokens,
            },
        })
    }
}

#[cfg(test)]
mod tests;
