//! One name for each setting, and what the older names still do.
//!
//! Every setting has one place, its key in `config.toml`, and one order: a
//! command-line flag, then its variable, then `config.toml`, then the built-in
//! value. [`settle`] runs once at start, after `.env` is loaded. It hands
//! values set only in `config.toml` to the code that reads the variable, puts
//! a number nobody can read aside, and says in the log which older names are in
//! use and which value wins where two disagree. Values never reach the log.

use std::collections::BTreeSet;

use serde_json::Value;

use super::LabConfig;

mod table;
pub(crate) use table::SETTINGS;

/// One setting.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Setting {
    /// Its key in `config.toml`: the one name to use.
    pub key: &'static str,
    pub label: &'static str,
    /// One plain sentence on what it does.
    pub what: &'static str,
    /// What changing it does to somebody, when that is not obvious. May be empty.
    pub effect: &'static str,
    /// The page it is on.
    pub section: &'static str,
    /// The heading it stands under.
    pub group: &'static str,
    /// Behind the Advanced switch, not on the short list.
    pub advanced: bool,
    pub kind: Kind,
    /// The built-in value as JSON; `null` when there is none or it depends.
    pub default: &'static str,
    pub edit: Edit,
    pub apply: Apply,
    /// Environment variables that set it, the one to use first.
    pub variables: &'static [&'static str],
    /// Keys in `config.toml` that set it in older files.
    pub old_keys: &'static [&'static str],
    /// The code reads the variable, so [`settle`] passes the key's value on.
    pub feeds_variable: bool,
}

/// What a setting holds, and so how a page lets somebody choose it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Kind {
    Switch,
    Number {
        min: i64,
        max: i64,
        unit: &'static str,
        step: i64,
        /// Sensible values to pick from.
        picks: &'static [i64],
    },
    /// One of `options` (value, label), or something else when `custom`.
    Choice {
        options: &'static [(&'static str, &'static str)],
        custom: bool,
    },
    /// Like `Choice`, stored as a number between 0 and 1.
    Fraction {
        options: &'static [(&'static str, &'static str)],
    },
    Text,
    Url,
    Path,
    List,
}

/// Who may change a setting on the Settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Edit {
    Admin,
    /// Only the operator: it decides who gets in or what Labby may run.
    Operator,
    /// Shown there, changed on its own page or in the file.
    Elsewhere,
}

/// When a change takes effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Apply {
    Now,
    NewRuns,
    Restart,
}

/// Names that no code reads any more. Files that hold them still load.
pub(crate) const UNUSED_KEYS: &[&str] = &[
    "local_logs.store_path",
    "local_logs.retention_days",
    "local_logs.max_bytes",
    "local_logs.queue_capacity",
    "local_logs.subscriber_capacity",
    "services.tailscale.tailnet",
    "services.built_in_upstream_apis_enabled",
    "mcp.show_all",
    "auth.bootstrap_secret",
    "code_mode.trusted_read_only_tools",
];

/// Variables that no code reads any more.
pub(crate) const UNUSED_VARIABLES: &[&str] = &[
    "LABBY_SHOW_ALL",
    "LABBY_AUTH_BOOTSTRAP_SECRET",
    "LABBY_MCP_PUBLIC_URL",
    "TAILSCALE_TAILNET",
    "LABBY_LOCAL_LOGS_STORE_PATH",
    "LABBY_LOCAL_LOGS_RETENTION_DAYS",
    "LABBY_LOCAL_LOGS_MAX_BYTES",
    "LABBY_LOCAL_LOGS_QUEUE_CAPACITY",
    "LABBY_LOCAL_LOGS_SUBSCRIBER_CAPACITY",
];

/// The setting that `key` names, by its own key only.
pub(crate) fn setting(key: &str) -> Option<&'static Setting> {
    SETTINGS.iter().find(|setting| setting.key == key)
}

/// Something worth saying about the names in use. Never carries a value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Note {
    /// `name` works, and `key` is the name to use.
    Older { name: String, key: &'static str },
    /// Both are set to different things, and `wins` is used.
    Disagree { wins: String, ignored: String },
    /// Two web addresses, each used for its own part.
    TwoAddresses,
    /// `name` holds something that is not a value of this setting.
    Unreadable {
        name: String,
        key: &'static str,
        instead: &'static str,
    },
    /// A sign-in provider is chosen while `auth.mode` still lets only tokens in.
    ProviderWithoutMode,
    /// No code reads `name`.
    Unused { name: String },
}

/// What [`settle`] works out before it touches anything.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Settled {
    pub notes: Vec<Note>,
    /// Variables to set for the code that reads them.
    pub variables: Vec<(&'static str, String)>,
}

const SANDBOX: &str = "gateway.sandbox";
const SANDBOX_ON: &str = "LABBY_STDIO_SANDBOX_REQUIRED";
const SANDBOX_BACKEND: &str = "LABBY_STDIO_SANDBOX_BACKEND";

/// Settings whose variable is a switch that turns the thing off.
const OFF_SWITCHES: &[(&str, &str)] = &[
    ("code_mode.journal", "LABBY_CODE_MODE_JOURNAL_DISABLED"),
    ("gateway.usage_counts", "LABBY_GATEWAY_USAGE_DISABLED"),
];

/// Settings that [`work_out`] handles by themselves, or whose code already
/// checks and reports its own variables.
const OWN_RULES: &[&str] = &[
    SANDBOX,
    "code_mode.journal",
    "gateway.usage_counts",
    "auth.provider",
    "web.disable_auth",
];

/// Work out which names are in use, from the parsed file and the environment.
pub(crate) fn work_out(config: &Value, variable: impl Fn(&str) -> Option<String>) -> Settled {
    let mut settled = Settled::default();
    let variable = |name: &str| variable(name).filter(|value| !value.trim().is_empty());
    for setting in SETTINGS {
        let in_file = value_at(config, setting.key);
        for &old in setting.old_keys {
            if value_at(config, old).is_some() {
                settled.notes.push(Note::Older {
                    name: old.to_owned(),
                    key: setting.key,
                });
            }
        }
        if OWN_RULES.contains(&setting.key) {
            for &name in setting.variables {
                if variable(name).is_some() {
                    settled.notes.push(Note::Older {
                        name: name.to_owned(),
                        key: setting.key,
                    });
                }
            }
            continue;
        }
        let Some(&name) = setting.variables.first() else {
            continue;
        };
        let Some(raw) = variable(name) else {
            if setting.feeds_variable
                && let Some(value) = in_file
            {
                settled.variables.push((name, variable_text(value)));
            }
            continue;
        };
        settled.notes.push(Note::Older {
            name: name.to_owned(),
            key: setting.key,
        });
        if !readable(setting, &raw) {
            // Sign-in settings that make no sense stop Labby from starting,
            // which is safer than guessing who may come in.
            if setting.key.starts_with("auth.") {
                continue;
            }
            if matches!(setting.kind, Kind::Number { .. }) {
                let (instead, text) = match in_file {
                    Some(value) => ("config.toml", variable_text(value)),
                    None if setting.default == "null" => ("the built-in value", String::new()),
                    None => ("the built-in value", setting.default.to_owned()),
                };
                settled.variables.push((name, text));
                settled.notes.push(Note::Unreadable {
                    name: name.to_owned(),
                    key: setting.key,
                    instead,
                });
                continue;
            }
            settled.notes.push(Note::Unreadable {
                name: name.to_owned(),
                key: setting.key,
                instead: "what Labby does without it",
            });
            continue;
        }
        // Both lists count, so they cannot disagree.
        if setting.key == "mcp.allowed_hosts" {
            continue;
        }
        if in_file.is_some_and(|value| !same(setting, value, &raw)) {
            settled.notes.push(Note::Disagree {
                wins: name.to_owned(),
                ignored: format!("{} in config.toml", setting.key),
            });
        }
    }
    sandbox(config, &variable, &mut settled);
    for &(key, name) in OFF_SWITCHES {
        off_switch(config, &variable, key, name, &mut settled);
    }
    addresses(config, &variable, &mut settled);
    provider(config, &variable, &mut settled);
    for &key in UNUSED_KEYS {
        // The one unused key that is always there counts only when it is changed.
        let set = value_at(config, key).is_some_and(|value| match value {
            Value::Bool(on) => key != "services.built_in_upstream_apis_enabled" || !on,
            Value::Array(items) => !items.is_empty(),
            _ => true,
        });
        if set {
            settled.notes.push(Note::Unused {
                name: key.to_owned(),
            });
        }
    }
    for &name in UNUSED_VARIABLES {
        if variable(name).is_some() {
            settled.notes.push(Note::Unused {
                name: name.to_owned(),
            });
        }
    }
    settled
}

fn sandbox(config: &Value, variable: &impl Fn(&str) -> Option<String>, settled: &mut Settled) {
    let kind = value_at(config, SANDBOX).and_then(Value::as_str);
    match (variable(SANDBOX_ON), kind) {
        (Some(raw), kind) => {
            if raw != "1" && switch(&raw) != Some(false) {
                settled.notes.push(Note::Unreadable {
                    name: SANDBOX_ON.to_owned(),
                    key: SANDBOX,
                    instead: "off, because only 1 turns the sandbox on",
                });
            }
            if kind.is_some_and(|kind| (kind != "off") != (raw == "1")) {
                settled.notes.push(Note::Disagree {
                    wins: SANDBOX_ON.to_owned(),
                    ignored: format!("{SANDBOX} in config.toml"),
                });
            }
        }
        (None, Some(kind)) if kind != "off" => {
            settled.variables.push((SANDBOX_ON, "1".to_owned()));
            if variable(SANDBOX_BACKEND).is_none() {
                settled.variables.push((SANDBOX_BACKEND, kind.to_owned()));
            }
        }
        (None, _) => {}
    }
}

fn off_switch(
    config: &Value,
    variable: &impl Fn(&str) -> Option<String>,
    key: &'static str,
    name: &'static str,
    settled: &mut Settled,
) {
    let on = value_at(config, key).and_then(Value::as_bool);
    let Some(raw) = variable(name) else {
        if on == Some(false) {
            settled.variables.push((name, "1".to_owned()));
        }
        return;
    };
    match switch(&raw) {
        Some(off) => {
            if on == Some(off) {
                settled.notes.push(Note::Disagree {
                    wins: name.to_owned(),
                    ignored: format!("{key} in config.toml"),
                });
            }
        }
        None => settled.notes.push(Note::Unreadable {
            name: name.to_owned(),
            key,
            instead: "what Labby does without it",
        }),
    }
}

/// Sign-in and the pages can hold two different web addresses. Each keeps what
/// it does, because changing one could lock people out.
fn addresses(config: &Value, variable: &impl Fn(&str) -> Option<String>, settled: &mut Settled) {
    if variable("LABBY_PUBLIC_URL").is_some() {
        return;
    }
    let address = |key| {
        value_at(config, key)
            .and_then(Value::as_str)
            .map(|url| url.trim().trim_end_matches('/'))
            .filter(|url| !url.is_empty())
    };
    if let (Some(pages), Some(sign_in)) = (address("public_urls.app"), address("auth.public_url"))
        && pages != sign_in
    {
        settled.notes.push(Note::TwoAddresses);
    }
}

fn provider(config: &Value, variable: &impl Fn(&str) -> Option<String>, settled: &mut Settled) {
    let chosen = |name, key| {
        variable(name).or_else(|| {
            value_at(config, key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .filter(|text| !text.trim().is_empty())
        })
    };
    let mode = chosen("LABBY_AUTH_MODE", "auth.mode");
    if chosen("LABBY_AUTH_PROVIDER", "auth.provider").is_some()
        && mode.is_none_or(|mode| mode.trim().eq_ignore_ascii_case("bearer"))
    {
        settled.notes.push(Note::ProviderWithoutMode);
    }
}

/// The value at a dotted key, when the file sets it to something.
pub(crate) fn value_at<'v>(config: &'v Value, key: &str) -> Option<&'v Value> {
    let mut value = config;
    for part in key.split('.') {
        value = value.get(part)?;
    }
    (!value.is_null()).then_some(value)
}

/// `true` for the words that mean on, `false` for those that mean off.
pub(crate) fn switch(raw: &str) -> Option<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

/// A setting's value the way its variable spells it.
fn variable_text(value: &Value) -> String {
    match value {
        Value::Bool(on) => if *on { "1" } else { "0" }.to_owned(),
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .map(variable_text)
            .collect::<Vec<_>>()
            .join(","),
        other => other.to_string(),
    }
}

fn readable(setting: &Setting, raw: &str) -> bool {
    match setting.kind {
        // A number outside its range is still a number: the code that uses it
        // keeps it within bounds. No port is above the highest one.
        Kind::Number { max, unit, .. } => raw
            .trim()
            .parse::<u64>()
            .is_ok_and(|number| unit != "port" || i64::try_from(number).is_ok_and(|n| n <= max)),
        Kind::Switch => switch_reads(setting.variables[0], raw),
        _ => true,
    }
}

/// Whether the code behind `name` takes `raw` for on or off. Two switches that
/// widen access only ever took `1`, and still do.
fn switch_reads(name: &str, raw: &str) -> bool {
    match name {
        "LABBY_ADMIN_ENABLED" | "LABBY_DEV_MODE" => raw == "1" || switch(raw) == Some(false),
        _ => switch(raw).is_some(),
    }
}

fn same(setting: &Setting, in_file: &Value, raw: &str) -> bool {
    let raw = raw.trim();
    match (setting.kind, in_file) {
        (Kind::Switch, Value::Bool(on)) => switch(raw) == Some(*on),
        (Kind::Number { .. }, Value::Number(number)) => raw.parse::<u64>().ok() == number.as_u64(),
        (Kind::List, Value::Array(items)) => {
            let given: BTreeSet<&str> = raw.split(',').map(str::trim).collect();
            items
                .iter()
                .filter_map(Value::as_str)
                .collect::<BTreeSet<_>>()
                == given
        }
        (Kind::Url, Value::String(text)) => text.trim_end_matches('/') == raw.trim_end_matches('/'),
        (_, Value::String(text)) => text.trim().eq_ignore_ascii_case(raw),
        (_, value) => variable_text(value) == raw,
    }
}

/// Hand values from `config.toml` to the code that reads a variable, and say
/// once which older names are in use. Call after `.env` is loaded and before
/// anything reads a setting. `serving` puts the notes in the log at their full
/// level; a one-off command keeps them for `-v`.
pub(crate) fn settle(config: &LabConfig, serving: bool) {
    let file = serde_json::to_value(config).unwrap_or(Value::Null);
    let settled = work_out(&file, |name| std::env::var(name).ok());
    set_variables(&settled.variables);
    report(&settled.notes, serving);
}

/// Set variables the way loading `.env` does; the crate has no other way.
fn set_variables(variables: &[(&'static str, String)]) {
    for (name, value) in variables {
        let line = format!("{name}={}\n", quoted(value));
        if dotenvy::from_read_override(line.as_bytes()).is_err() {
            tracing::warn!(
                setting = name,
                "could not pass this setting on from config.toml; set the variable instead"
            );
        }
    }
}

fn quoted(value: &str) -> String {
    let mut text = String::with_capacity(value.len() + 2);
    text.push('"');
    for character in value.chars() {
        match character {
            '"' | '\\' | '$' => {
                text.push('\\');
                text.push(character);
            }
            '\n' => text.push_str("\\n"),
            _ => text.push(character),
        }
    }
    text.push('"');
    text
}

fn report(notes: &[Note], serving: bool) {
    let mut older = Vec::new();
    let mut unused = Vec::new();
    let mut warnings = Vec::new();
    for note in notes {
        match note {
            Note::Older { name, key } => older.push(format!("{name} is {key}")),
            Note::Unused { name } => unused.push(name.clone()),
            other => warnings.push(other.to_string()),
        }
    }
    let older = older.join(", ");
    let unused = unused.join(", ");
    if !older.is_empty() {
        if serving {
            tracing::info!(
                action = "config.names",
                names = %older,
                "older setting names are in use and keep working; these are their names in config.toml"
            );
        } else {
            tracing::debug!(action = "config.names", names = %older, "older setting names in use");
        }
    }
    if !unused.is_empty() {
        if serving {
            tracing::info!(
                action = "config.names",
                names = %unused,
                "nothing reads these settings any more; they can be deleted"
            );
        } else {
            tracing::debug!(action = "config.names", names = %unused, "unused settings");
        }
    }
    for warning in warnings {
        if serving {
            tracing::warn!(action = "config.names", "{warning}");
        } else {
            tracing::debug!(action = "config.names", "{warning}");
        }
    }
}

impl std::fmt::Display for Note {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Older { name, key } => write!(f, "{name} still works; its name now is {key}"),
            Self::Disagree { wins, ignored } => write!(
                f,
                "{wins} and {ignored} are set to different things; Labby uses {wins}. Delete one of them"
            ),
            Self::TwoAddresses => f.write_str(
                "public_urls.app and auth.public_url hold different web addresses: sign-in uses auth.public_url and the pages use public_urls.app. Save the web address on the Settings page to make them one",
            ),
            Self::Unreadable { name, key, instead } => write!(
                f,
                "Labby can't read the value of {name}, so it uses {instead}. Its name in config.toml is {key}"
            ),
            Self::ProviderWithoutMode => f.write_str(
                "a sign-in provider is chosen, but auth.mode is not \"oauth\", so only the token lets anyone in",
            ),
            Self::Unused { name } => write!(f, "nothing reads {name} any more"),
        }
    }
}

#[cfg(test)]
mod tests;
