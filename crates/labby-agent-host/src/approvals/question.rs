//! What a rule may answer at all, and what a question is about.
//!
//! An agent does not say why it asks. Claude's adapter leaves its lasting yes,
//! `allow-with-updates`, out of a question that a safety check, an ask rule or
//! a hook raised, so a rule answers only where that yes is offered. For
//! `WebFetch`, `Skill` and the tools without a form of their own it offers a
//! lasting yes either way, under another id or none: no rule answers those.
//!
//! Codex runs ordinary commands in its sandbox without asking. What it asks
//! about is to leave the sandbox, or is risky, so no rule answers Codex.

use std::path::Path;

use serde_json::Value;

use super::folder::{Machine, is_tame};
use super::{command, text};
use crate::ProviderKind;

/// Claude's modes in which it changes things and asks the person.
const MODES: &[&str] = &["default", "acceptEdits"];
/// The id of the yes that Claude leaves out where a rule must not answer.
pub(crate) const LASTING: &str = "allow-with-updates";
/// Who set up an MCP server: the person or Labby, and not what is in a
/// repository or a plugin, which can give its server any name.
const SOURCES: &[&str] = &[
    "user",
    "dynamic",
    "managed",
    "enterprise",
    "claudeai",
    "sdk",
];
/// What a question says of itself when it is no plain one.
const SPECIAL: &[&str] = &[
    "safety",
    "sandbox",
    "dangerous",
    "sensitive",
    "hook",
    "ask rule",
    "suspicious",
];
/// What an MCP tool that runs commands or writes files is called: a rule for
/// the tool would allow everything it can run.
const RUNS: &[&str] = &[
    "bash",
    "sh",
    "shell",
    "exec",
    "execute",
    "exec_command",
    "execute_command",
    "run_command",
    "run_shell_command",
    "shell_command",
    "command",
    "run",
    "terminal",
    "powershell",
    "ssh",
    "write_stdin",
    "edit",
    "multiedit",
    "write",
    "write_file",
    "edit_file",
    "notebookedit",
    "apply_patch",
];
/// What a `Bash` call can have. Anything else may change what it does.
const BASH_INPUT: &[&str] = &[
    "command",
    "description",
    "timeout",
    "run_in_background",
    "dangerouslyDisableSandbox",
];

/// A permission question, as the agent asked it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Question<'a> {
    pub(crate) provider: &'a ProviderKind,
    /// The modes the agent is in, goes to, or is shown to be in.
    pub(crate) modes: &'a [&'a Value],
    /// The session only reads, or a client would run the call.
    pub(crate) off_limits: bool,
    pub(crate) cwd: &'a Path,
    /// The tool as the agent names it, not as it shows it.
    pub(crate) tool: &'a str,
    pub(crate) input: &'a Value,
    /// The MCP server of the tool, as the adapter reports it.
    pub(crate) server: &'a Value,
    pub(crate) options: &'a [Value],
    /// Why the agent asks, where it says so.
    pub(crate) reason: Option<&'a str>,
}

/// What a question is about, for rules to match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Subject<'a> {
    /// The tool, and the command's name for `Bash`.
    Rule(&'a str, String),
    /// The file or folder it reads or changes.
    File(&'a Path),
}

/// Whether a rule can be for the MCP tool `tool`, whatever its server.
pub(super) fn is_mcp_rule(tool: &str) -> bool {
    let Some((server, name)) = tool
        .strip_prefix("mcp__")
        .and_then(|rest| rest.split_once("__"))
    else {
        return false;
    };
    let plain = |part: &str| {
        !part.is_empty()
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
    };
    // A server's name can have `__` in it too, so look at every end.
    let runs = tool
        .match_indices("__")
        .any(|(at, _)| RUNS.contains(&tool[at + 2..].trim_matches('_').to_lowercase().as_str()));
    plain(server) && plain(name) && !runs
}

/// An MCP server's name as it is in the names of its tools.
fn in_tool_name(server: &str) -> String {
    server
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

impl<'a> Question<'a> {
    /// What the question is about, when a rule may answer it.
    pub(super) fn subject(&self, machine: &Machine) -> Option<Subject<'a>> {
        self.is_plain().then(|| self.about(machine)).flatten()
    }

    /// Whether it is a plain question of Claude in a mode that changes things.
    fn is_plain(&self) -> bool {
        let mode = |mode: &&Value| mode.as_str().is_some_and(|mode| MODES.contains(&mode));
        let reason = self.reason.unwrap_or_default().to_lowercase();
        *self.provider == ProviderKind::Claude
            && !self.off_limits
            && !self.modes.is_empty()
            && self.modes.iter().all(mode)
            && !SPECIAL.iter().any(|special| reason.contains(special))
            && self.once().is_some()
            && self.options.iter().any(|option| {
                text(option, "optionId") == Some(LASTING)
                    && text(option, "kind") == Some("allow_always")
            })
    }

    /// The option that allows only this call, which the question opens with.
    pub(super) fn once(&self) -> Option<&'a str> {
        let first = self.options.first()?;
        (text(first, "kind") == Some("allow_once"))
            .then(|| text(first, "optionId"))
            .flatten()
    }

    fn about(&self, machine: &Machine) -> Option<Subject<'a>> {
        match self.tool {
            "Bash" => self.command(machine),
            "Read" | "Edit" | "Write" => self.file("file_path"),
            "NotebookEdit" => self.file("notebook_path"),
            "Glob" => self.search("pattern"),
            "Grep" => self.search("glob"),
            tool => {
                let name = in_tool_name(text(self.server, "name")?);
                let source = text(self.server, "source")?;
                let its_own = tool
                    .strip_prefix("mcp__")
                    .and_then(|rest| rest.strip_prefix(&name))
                    .is_some_and(|rest| rest.starts_with("__"));
                (its_own && SOURCES.contains(&source) && is_mcp_rule(tool))
                    .then(|| Subject::Rule(tool, String::new()))
            }
        }
    }

    fn command(&self, machine: &Machine) -> Option<Subject<'a>> {
        let input = self.input.as_object()?;
        let known = input.keys().all(|key| BASH_INPUT.contains(&key.as_str()));
        let sandboxed = input
            .get("dangerouslyDisableSandbox")
            .is_none_or(|off| *off == false);
        let command = text(self.input, "command")?;
        let sensitive = || command::paths(command).any(|word| machine.is_sensitive(self.cwd, word));
        if !known || !sandboxed {
            return None;
        }
        let action = command::action(command)?;
        (!sensitive()).then_some(Subject::Rule("Bash", action))
    }

    fn file(&self, key: &str) -> Option<Subject<'a>> {
        text(self.input, key).map(|path| Subject::File(Path::new(path)))
    }

    /// A search that names its folder, and stays in it.
    fn search(&self, pattern: &str) -> Option<Subject<'a>> {
        let tame = match self.input.get(pattern) {
            None | Some(Value::Null) => pattern != "pattern",
            Some(pattern) => pattern.as_str().is_some_and(is_tame),
        };
        tame.then(|| self.file("path")).flatten()
    }
}

#[cfg(test)]
mod tests;
