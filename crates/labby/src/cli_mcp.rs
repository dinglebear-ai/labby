//! Standard stdio MCP server for administrator-selected CLI presets, on this
//! machine or on the devices the manifest names.
//!
//! A caller never gives a command, an option or a path. What it may choose is a
//! configured choice, a configured device, or a name the device itself lists.
#[cfg(feature = "gateway")]
mod devices;
mod known;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::Pid;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ErrorData,
    Implementation, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
    Tool, ToolAnnotations,
};
use rmcp::service::RequestContext;
use rmcp::{RoleServer, ServerHandler, ServiceExt};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::mcp::elicitation::{DestructiveConfirmation, confirmation, supports_confirmation};
use known::Effect;

const CONFIG_LIMIT: usize = 64 * 1024;
/// How much a tool may print and how long it may take, unless its preset says more.
const OUTPUT_LIMIT: usize = 64 * 1024;
const MAX_OUTPUT_KB: usize = 4096;
const TOOL_LIMIT: usize = 32;
/// Stands for the time in a tool's arguments.
#[allow(
    clippy::literal_string_with_formatting_args,
    reason = "a manifest's own"
)]
const NOW: &str = "{now}";
const ARG_LIMIT: usize = 32;
const CHOICE_LIMIT: usize = 32;
const RUN_LIMIT: Duration = Duration::from_secs(10);
const MAX_RUN_SECONDS: u64 = 60;
const DEVICE_LIMIT: usize = 32;
const VALUE_LIMIT: usize = 4;
/// Calls at a time. Another one waits.
const SLOTS: usize = 4;
/// Every device at once.
const ALL: &str = "all";
/// Where a command given by name is looked for: never the caller's PATH.
const COMMAND_DIRECTORIES: &[&str] = &[
    "/usr/local/sbin",
    "/usr/local/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    /// Where the tools run. None: on this machine only.
    #[serde(default)]
    devices: Vec<Device>,
    tools: Vec<Preset>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Device {
    name: String,
    /// Its SSH destination. None: this machine.
    ssh: Option<String>,
    /// What this machine is, for the agent that chooses one.
    about: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Preset {
    name: String,
    description: String,
    /// The program, by its path.
    executable: Option<PathBuf>,
    /// The program, by its name: devices keep it in different places.
    command: Option<String>,
    #[serde(default = "root_directory")]
    working_directory: PathBuf,
    #[serde(default)]
    args: Vec<String>,
    // The operator selects one more fixed argument sequence, not raw caller argv.
    #[serde(default)]
    choices: BTreeMap<String, Vec<String>>,
    /// Names the caller gives, each checked against what the machine lists.
    #[serde(default)]
    values: BTreeMap<String, Listed>,
    read_only: Option<bool>,
    effect: Option<Effect>,
    timeout_seconds: Option<u64>,
    output_kb: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Listed {
    description: String,
    /// Arguments with which the same program prints the names, one a line.
    list: Vec<String>,
}

#[derive(Clone, Copy)]
struct Limits {
    time: Duration,
    output: usize,
}

impl Limits {
    fn too_slow(self) -> String {
        format!("it took longer than {} seconds", self.time.as_secs())
    }

    fn too_long(self) -> String {
        format!("it printed more than {} KB", self.output / 1024)
    }
}

/// How a command ended.
#[derive(Debug)]
enum Ran {
    Output(String),
    /// The machine doesn't have the command.
    NoCommand,
    Unreachable(String),
    Failed(String),
}

impl Ran {
    fn output(bytes: Vec<u8>) -> Self {
        String::from_utf8(bytes).map_or_else(
            |_| Self::Failed("its output is not UTF-8".to_owned()),
            Self::Output,
        )
    }
}

/// Why a command failed, short enough to pass on.
fn brief(error: &str) -> String {
    let error = error.trim();
    error
        .chars()
        .filter(|c| !c.is_control())
        .take(300)
        .collect::<String>()
}

/// ARG with the value of each of PLACES in it, none of which is read again.
fn fill(arg: &str, places: &[(String, String)]) -> String {
    let mut filled = String::new();
    let mut rest = arg;
    while let Some((at, (place, value))) = places
        .iter()
        .filter_map(|it| Some((rest.find(&it.0)?, it)))
        .min_by_key(|(at, _)| *at)
    {
        filled.push_str(&rest[..at]);
        filled.push_str(value);
        rest = &rest[at + place.len()..];
    }
    filled + rest
}

/// WORD as a shell would need it, so that a person sees where each one ends.
fn shown(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "%+,-./:=@_".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

fn root_directory() -> PathBuf {
    PathBuf::from("/")
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-')
}

fn bounded_text(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

fn validate_args(args: &[String]) -> bool {
    args.len() <= ARG_LIMIT && args.iter().all(|arg| bounded_text(arg, 1024))
}

fn reject_shell_or_launcher(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return true;
    };
    matches!(
        name,
        "sh" | "bash"
            | "dash"
            | "zsh"
            | "fish"
            | "ksh"
            | "csh"
            | "tcsh"
            | "nu"
            | "busybox"
            | "toybox"
            | "env"
            | "sudo"
            | "su"
            | "doas"
            | "xargs"
            | "ssh"
            | "podman"
            | "kubectl"
            | "nsenter"
            | "unshare"
            | "setsid"
            | "nohup"
            | "timeout"
            | "node"
            | "bun"
            | "deno"
            | "ruby"
            | "perl"
            | "php"
            | "lua"
            | "awk"
            | "gawk"
            | "mawk"
            | "npx"
            | "uvx"
    ) || name.starts_with("python")
}

fn trusted_metadata(metadata: &std::fs::Metadata) -> bool {
    metadata.mode() & 0o6022 == 0
        && (metadata.uid() == 0 || metadata.uid() == nix::unistd::geteuid().as_raw())
}

fn checked_ancestor_directories(path: &Path) -> bool {
    path.ancestors().skip(1).all(|directory| {
        directory
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir() && trusted_metadata(&metadata))
    })
}

fn checked_executable(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && path.canonicalize().ok().as_deref() == Some(path),
        "executable must be an absolute canonical path"
    );
    ensure!(
        checked_ancestor_directories(path),
        "executable directory is not trusted"
    );
    ensure!(
        !reject_shell_or_launcher(path),
        "shells and launchers are unsupported"
    );
    let metadata = path
        .metadata()
        .context("executable metadata is unavailable")?;
    ensure!(
        metadata.is_file()
            && trusted_metadata(&metadata)
            && metadata.permissions().mode() & 0o111 != 0,
        "executable must be a regular non-privileged file not writable by other users"
    );
    // Script interpreters are another executable boundary not represented by
    // the manifest. Use a pinned native application CLI in this first slice.
    let mut header = [0; 4];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .context("executable header is unavailable")?;
    ensure!(
        header == *b"\x7fELF",
        "only native Linux CLI executables are supported"
    );
    Ok(())
}

impl Preset {
    fn effect(&self) -> Result<Effect> {
        match (self.effect, self.read_only) {
            (Some(effect), None) => Ok(effect),
            (None | Some(Effect::Read), Some(true)) => Ok(Effect::Read),
            _ => anyhow::bail!(
                "say what a CLI tool does: read_only = true, or effect = \"read\", \"change\" or \"destroy\""
            ),
        }
    }

    fn limits(&self) -> Limits {
        Limits {
            time: self.timeout_seconds.map_or(RUN_LIMIT, Duration::from_secs),
            output: self.output_kb.map_or(OUTPUT_LIMIT, |kb| kb * 1024),
        }
    }

    fn program(&self) -> Result<&str> {
        match (&self.executable, &self.command) {
            (Some(path), None) => path.to_str().context("the executable's path must be UTF-8"),
            (None, Some(name)) => {
                ensure!(
                    identifier(name) && !name.starts_with('-'),
                    "command is a program's name without a path"
                );
                ensure!(
                    !reject_shell_or_launcher(Path::new(name)),
                    "shells and launchers are unsupported"
                );
                Ok(name)
            }
            _ => anyhow::bail!("give a tool an executable or a command"),
        }
    }

    fn check(&self, only_here: bool) -> Result<()> {
        ensure!(identifier(&self.name), "invalid tool name");
        ensure!(
            bounded_text(&self.description, 512),
            "invalid tool description"
        );
        let effect = self.effect()?;
        let program = self.program()?;
        ensure!(validate_args(&self.args), "invalid fixed argument list");
        ensure!(self.choices.len() <= CHOICE_LIMIT, "too many tool choices");
        ensure!(
            self.choices.iter().all(|(name, args)| {
                identifier(name) && validate_args(args) && args.len() + self.args.len() <= ARG_LIMIT
            }),
            "invalid fixed arguments for a tool choice"
        );
        ensure!(self.values.len() <= VALUE_LIMIT, "too many tool values");
        let none = Vec::new();
        let choices = if self.choices.is_empty() {
            vec![&none]
        } else {
            self.choices.values().collect()
        };
        for choice in choices {
            let args = self
                .args
                .iter()
                .chain(choice)
                .map(String::as_str)
                .collect::<Vec<_>>();
            known::check(program, &args, effect)?;
        }
        // The time would be another one once a person has answered.
        ensure!(
            effect != Effect::Destroy
                || !self
                    .args
                    .iter()
                    .chain(self.choices.values().flatten())
                    .any(|arg| arg.contains(NOW)),
            "a tool that loses data cannot have {NOW} in its arguments: a person confirms the exact command"
        );
        for (name, value) in &self.values {
            ensure!(
                identifier(name) && !matches!(name.as_str(), "device" | "choice" | "now"),
                "invalid name for a tool value"
            );
            ensure!(
                bounded_text(&value.description, 512) && validate_args(&value.list),
                "invalid tool value"
            );
            let place = format!("{{{name}}}");
            ensure!(
                self.args
                    .iter()
                    .chain(self.choices.values().flatten())
                    .any(|arg| arg.contains(&place)),
                "a tool value has no place in the arguments"
            );
            let list = value.list.iter().map(String::as_str).collect::<Vec<_>>();
            known::check(program, &list, Effect::Read)?;
        }
        ensure!(
            self.timeout_seconds
                .is_none_or(|seconds| (1..=MAX_RUN_SECONDS).contains(&seconds)),
            "timeout_seconds goes from 1 to {MAX_RUN_SECONDS}"
        );
        ensure!(
            self.output_kb
                .is_none_or(|kb| (1..=MAX_OUTPUT_KB).contains(&kb)),
            "output_kb goes from 1 to {MAX_OUTPUT_KB}"
        );
        // As with the executable, a call finds out whether a device has it.
        ensure!(
            self.working_directory.is_absolute()
                && self
                    .working_directory
                    .to_str()
                    .is_some_and(|path| bounded_text(path, 1024))
                && (!only_here
                    || self.working_directory.is_dir()
                        && self.working_directory.canonicalize().ok().as_deref()
                            == Some(&self.working_directory)),
            "working directory must be an absolute canonical directory"
        );
        match &self.executable {
            // A device can lack it, which a call finds out.
            Some(path) if !only_here => {
                ensure!(
                    path.is_absolute() && !reject_shell_or_launcher(path),
                    "executable must be an absolute path, not of a shell or launcher"
                );
                Ok(())
            }
            Some(path) => checked_executable(path),
            None => Ok(()),
        }
    }

    // This is an independent user-configured upstream, not the Labby product catalog.
    #[allow(clippy::disallowed_methods)]
    fn tool(&self, devices: &[Device]) -> Tool {
        let effect = self.effect().unwrap_or(Effect::Destroy);
        let mut properties = Map::new();
        if !self.choices.is_empty() {
            properties.insert(
                "choice".to_owned(),
                json!({"type": "string", "enum": self.choices.keys().collect::<Vec<_>>()}),
            );
        }
        for (name, value) in &self.values {
            properties.insert(
                name.clone(),
                json!({"type": "string", "description": value.description}),
            );
        }
        if !devices.is_empty() {
            let mut names = devices
                .iter()
                .map(|device| device.name.as_str())
                .collect::<Vec<_>>();
            if effect == Effect::Read {
                names.push(ALL);
            }
            let mut property = json!({"type": "string", "enum": names});
            let about = devices
                .iter()
                .filter_map(|device| Some(format!("{}: {}", device.name, device.about.as_ref()?)))
                .collect::<Vec<_>>();
            if !about.is_empty() {
                property["description"] = json!(about.join(". "));
            }
            properties.insert("device".to_owned(), property);
        }
        let mut schema = Map::from_iter([
            ("type".to_owned(), json!("object")),
            ("additionalProperties".to_owned(), json!(false)),
        ]);
        if !properties.is_empty() {
            let required = properties.keys().cloned().collect::<Vec<_>>();
            schema.insert("required".to_owned(), json!(required));
        }
        schema.insert("properties".to_owned(), Value::Object(properties));
        let description = match effect {
            Effect::Read => self.description.clone(),
            Effect::Change => format!("{} This changes something.", self.description),
            Effect::Destroy => format!(
                "{} This loses data: a person is asked each time.",
                self.description
            ),
        };
        let mut tool = Tool::new(self.name.clone(), description, Arc::new(schema));
        tool.annotations = Some(
            ToolAnnotations::new()
                .read_only(effect == Effect::Read)
                .destructive(effect == Effect::Destroy),
        );
        tool
    }

    fn select(
        &self,
        params: Option<&Map<String, Value>>,
        devices: &[Device],
    ) -> Result<Selected, ErrorData> {
        let invalid = |message: &str| ErrorData::invalid_params(message.to_owned(), None);
        let mut given = BTreeMap::new();
        for (name, value) in params.into_iter().flatten() {
            let value = value
                .as_str()
                .ok_or_else(|| invalid("every argument is a text"))?;
            given.insert(name.as_str(), value);
        }
        let mut args = self.args.clone();
        if !self.choices.is_empty() {
            let choice = given
                .remove("choice")
                .and_then(|name| self.choices.get(name));
            args.extend_from_slice(choice.ok_or_else(|| invalid("supply a configured choice"))?);
        }
        let mut values = BTreeMap::new();
        for name in self.values.keys() {
            let value = given
                .remove(name.as_str())
                // One that starts with a dash would be an option.
                .filter(|value| bounded_text(value, 1024) && !value.starts_with('-'))
                .ok_or_else(|| invalid(&format!("supply a valid `{name}`")))?;
            values.insert(name.clone(), value.to_owned());
        }
        let targets = if devices.is_empty() {
            Vec::new()
        } else {
            let name = given
                .remove("device")
                .ok_or_else(|| invalid("supply a configured device"))?;
            let read = matches!(self.effect(), Ok(Effect::Read));
            let chosen = devices
                .iter()
                .filter(|device| device.name == name || (read && name == ALL))
                .cloned()
                .collect::<Vec<_>>();
            if chosen.is_empty() {
                return Err(invalid("supply a configured device"));
            }
            chosen
        };
        if !given.is_empty() {
            return Err(invalid(
                "supply only the arguments the tool has (none for a fixed tool)",
            ));
        }
        Ok(Selected {
            args,
            values,
            targets,
        })
    }
}

/// What a caller chose.
struct Selected {
    args: Vec<String>,
    values: BTreeMap<String, String>,
    /// Empty when the manifest has no devices.
    targets: Vec<Device>,
}

fn load_manifest(path: &Path) -> Result<Manifest> {
    ensure!(
        path.is_absolute()
            && path.canonicalize().ok().as_deref() == Some(path)
            && checked_ancestor_directories(path),
        "manifest requires an absolute canonical path in a trusted directory"
    );
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .context("CLI tool manifest could not be opened")?;
    let metadata = file
        .metadata()
        .context("CLI tool manifest metadata is unavailable")?;
    ensure!(
        metadata.is_file() && trusted_metadata(&metadata) && metadata.len() <= CONFIG_LIMIT as u64,
        "manifest must be a bounded regular file not writable by other users"
    );
    let mut text = String::new();
    file.take(CONFIG_LIMIT as u64 + 1)
        .read_to_string(&mut text)
        .context("CLI tool manifest could not be read as UTF-8")?;
    ensure!(text.len() <= CONFIG_LIMIT, "CLI tool manifest is too large");
    let manifest: Manifest = toml::from_str(&text)
        .map_err(|_| anyhow::anyhow!("invalid CLI tool manifest; see Add CLI documentation"))?;
    ensure!(
        (1..=TOOL_LIMIT).contains(&manifest.tools.len()),
        "manifest must contain 1–32 CLI tools"
    );
    check_devices(&manifest.devices, sandboxed())?;
    let mut names = BTreeSet::new();
    for preset in &manifest.tools {
        preset.check(manifest.devices.is_empty())?;
        ensure!(names.insert(&preset.name), "duplicate CLI tool name");
    }
    Ok(manifest)
}

/// Whether this runs, or the gateway will run it, where only system files can
/// be read.
fn sandboxed() -> bool {
    [crate::stdio_sandbox::INSIDE, "LABBY_STDIO_SANDBOX_REQUIRED"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|value| value == "1"))
}

fn check_devices(devices: &[Device], sandboxed: bool) -> Result<()> {
    ensure!(devices.len() <= DEVICE_LIMIT, "too many devices");
    let mut names = BTreeSet::new();
    for device in devices {
        ensure!(
            identifier(&device.name) && device.name != ALL,
            "invalid device name"
        );
        ensure!(names.insert(&device.name), "duplicate device name");
        if let Some(about) = &device.about {
            ensure!(bounded_text(about, 120), "invalid description of a device");
        }
        if let Some(destination) = &device.ssh {
            ensure!(
                !sandboxed,
                "device `{}` is reached over SSH, which the file isolation of this Labby's stdio servers does not allow: it keeps SSH's keys and settings from them",
                device.name
            );
            #[cfg(feature = "gateway")]
            devices::check(destination)?;
            #[cfg(not(feature = "gateway"))]
            anyhow::bail!("this build of Labby cannot reach `{destination}` over SSH");
        }
    }
    Ok(())
}

/// Prepare the restricted stdio selector for a host-provisioned Add CLI manifest.
#[cfg(feature = "gateway")]
pub(crate) fn registration_command(path: &Path) -> Result<(String, Vec<String>)> {
    use labby_gateway::security::guided_cli;
    let args = vec![
        "cli".into(),
        "serve".into(),
        "--manifest".into(),
        path.to_str()
            .context("the manifest path must be UTF-8")?
            .into(),
    ];
    guided_cli::prepare(&args)?;
    load_manifest(path)?;
    Ok((guided_cli::SELECTOR.into(), args))
}

struct ProcessGroup(Pid);

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        // Bound CLI descendants on deadline, MCP cancellation and output caps.
        let _ = killpg(self.0, Signal::SIGKILL);
    }
}

async fn read_capped(reader: impl AsyncRead + Unpin, limits: Limits) -> Result<Vec<u8>> {
    let mut output = Vec::new();
    reader
        .take(limits.output as u64 + 1)
        .read_to_end(&mut output)
        .await?;
    ensure!(output.len() <= limits.output, "{}", limits.too_long());
    Ok(output)
}

/// PROGRAM on this machine. A name is looked up in the system's directories.
fn here(program: &str) -> Option<PathBuf> {
    if program.starts_with('/') {
        return Some(PathBuf::from(program)).filter(|path| path.exists());
    }
    COMMAND_DIRECTORIES
        .iter()
        .find_map(|directory| Path::new(directory).join(program).canonicalize().ok())
}

async fn run_here(program: &str, directory: &Path, args: &[String], limits: Limits) -> Ran {
    let Some(path) = here(program) else {
        return Ran::NoCommand;
    };
    match run_checked(&path, directory, args, limits).await {
        Ok(output) => Ran::output(output),
        Err(error) => Ran::Failed(brief(&error.to_string())),
    }
}

async fn run_checked(
    path: &Path,
    directory: &Path,
    args: &[String],
    limits: Limits,
) -> Result<Vec<u8>> {
    checked_executable(path)?;
    let mut child = Command::new(path)
        .current_dir(directory)
        .args(args)
        .env_clear()
        .env("LANG", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0)
        .spawn()
        .map_err(|_| anyhow::anyhow!("CLI tool could not start"))?;
    let pid = child.id().context("CLI tool process ID is unavailable")?;
    let _group = ProcessGroup(Pid::from_raw(i32::try_from(pid)?));
    let stdout = child
        .stdout
        .take()
        .context("CLI tool stdout is unavailable")?;
    let stderr = child
        .stderr
        .take()
        .context("CLI tool stderr is unavailable")?;
    let (stdout, _stderr, status) = tokio::time::timeout(limits.time, async {
        tokio::try_join!(
            read_capped(stdout, limits),
            read_capped(stderr, limits),
            async { child.wait().await.context("CLI tool wait failed") }
        )
    })
    .await
    .map_err(|_| anyhow::anyhow!(limits.too_slow()))??;
    ensure!(status.success(), "CLI tool exited unsuccessfully");
    Ok(stdout)
}

struct CliMcp {
    tools: Vec<Preset>,
    devices: Vec<Device>,
    #[cfg(feature = "gateway")]
    ssh: crate::dispatch::agent_host::devices::ssh::Ssh,
    // An upstream may be called concurrently or directly, so bound locally too.
    slots: Semaphore,
    shutdown: tokio_util::sync::CancellationToken,
}

impl CliMcp {
    async fn run(&self, preset: &Preset, on: Option<&Device>, args: &[String]) -> Ran {
        let Ok(program) = preset.program() else {
            return Ran::NoCommand;
        };
        #[cfg(feature = "gateway")]
        if let Some(host) = on.and_then(|device| device.ssh.as_deref()) {
            let directory = &preset.working_directory;
            return devices::run(&self.ssh, host, directory, program, args, preset.limits()).await;
        }
        #[cfg(not(feature = "gateway"))]
        let _ = on;
        run_here(program, &preset.working_directory, args, preset.limits()).await
    }

    /// The arguments with the caller's names in them, once the machine itself
    /// has listed each of those names.
    async fn arguments(
        &self,
        preset: &Preset,
        on: Option<&Device>,
        selected: &Selected,
    ) -> Result<Vec<String>, Ran> {
        let now = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S").to_string();
        let mut places = vec![(NOW.to_owned(), now)];
        for (name, value) in &selected.values {
            let list = &preset.values[name].list;
            let names = match self.run(preset, on, list).await {
                Ran::Output(names) => names,
                other => return Err(other),
            };
            if !names.lines().any(|line| line == value) {
                let some = names.lines().take(20).collect::<Vec<_>>().join(", ");
                return Err(Ran::Failed(format!(
                    "it lists no {name} `{value}`. It has: {}",
                    if some.is_empty() { "none" } else { &some }
                )));
            }
            places.push((format!("{{{name}}}"), value.clone()));
        }
        Ok(selected.args.iter().map(|arg| fill(arg, &places)).collect())
    }

    async fn run_selected(&self, preset: &Preset, on: Option<&Device>, selected: &Selected) -> Ran {
        match self.arguments(preset, on, selected).await {
            Ok(args) => self.run(preset, on, &args).await,
            Err(ran) => ran,
        }
    }

    async fn call(
        &self,
        preset: &Preset,
        selected: &Selected,
        request: &CallToolRequestParams,
    ) -> CallToolResponse {
        if selected.targets.is_empty() {
            return self.call_one(preset, None, selected, request).await;
        }
        if let [device] = selected.targets.as_slice() {
            return self.call_one(preset, Some(device), selected, request).await;
        }
        let ran = futures::future::join_all(
            selected
                .targets
                .iter()
                .map(|device| self.run_selected(preset, Some(device), selected)),
        )
        .await;
        let answers = selected
            .targets
            .iter()
            .map(|device| device.name.as_str())
            .zip(ran);
        report(preset, answers).into()
    }

    /// Run a tool on one machine. One that loses data asks the person first.
    async fn call_one(
        &self,
        preset: &Preset,
        on: Option<&Device>,
        selected: &Selected,
        request: &CallToolRequestParams,
    ) -> CallToolResponse {
        let ran = if matches!(preset.effect(), Ok(Effect::Read | Effect::Change)) {
            self.run_selected(preset, on, selected).await
        } else {
            if !supports_confirmation(request) {
                return refuse(
                    "Nothing was run. This loses data, so a person has to confirm it, and the app that asked cannot show them the question.",
                );
            }
            match self.arguments(preset, on, selected).await {
                Err(ran) => ran,
                Ok(args) => match ask(preset, on, &args, request) {
                    DestructiveConfirmation::Proceed => self.run(preset, on, &args).await,
                    DestructiveConfirmation::InputRequired(question) => return question.into(),
                    DestructiveConfirmation::Refused | DestructiveConfirmation::NotAsked => {
                        return refuse("Nothing was run: the person did not confirm it.");
                    }
                    DestructiveConfirmation::AtCapacity => {
                        return refuse(
                            "Nothing was run: too many questions wait for an answer already.",
                        );
                    }
                },
            }
        };
        match on {
            None => plain(ran).into(),
            Some(device) => report(preset, [(device.name.as_str(), ran)]).into(),
        }
    }
}

/// Ask the person about this very command. The answer counts for no other.
fn ask(
    preset: &Preset,
    on: Option<&Device>,
    args: &[String],
    request: &CallToolRequestParams,
) -> DestructiveConfirmation {
    let line = std::iter::once(preset.program().unwrap_or_default())
        .chain(args.iter().map(String::as_str))
        .map(shown)
        .collect::<Vec<_>>()
        .join(" ");
    let place = on.map_or("this machine", |device| device.name.as_str());
    let message = format!(
        "Run `{line}` on {place}? {} It loses data and cannot be undone. Set `confirm` to true to run it.",
        preset.description
    );
    let binding = json!([preset.name, place, args]).to_string();
    // Nothing here says who calls, so everybody who uses this server shares the
    // questions that can wait at a time.
    confirmation(request, message, &binding, "cli")
}

fn refuse(message: &str) -> CallToolResponse {
    CallToolResult::error(vec![ContentBlock::text(message)]).into()
}

/// The answer without devices: what the command printed.
fn plain(ran: Ran) -> CallToolResult {
    let error = match ran {
        Ran::Output(output) => return CallToolResult::success(vec![ContentBlock::text(output)]),
        Ran::NoCommand => "this machine does not have it".to_owned(),
        Ran::Unreachable(error) | Ran::Failed(error) => error,
    };
    CallToolResult::error(vec![ContentBlock::text(format!(
        "CLI tool failed: {error}"
    ))])
}

/// The answer with devices. One without the command is left out.
fn report<'a>(
    preset: &Preset,
    answers: impl IntoIterator<Item = (&'a str, Ran)>,
) -> CallToolResult {
    let (mut devices, mut failed, mut unreachable) = (Map::new(), Map::new(), Map::new());
    let mut without = Vec::new();
    for (name, ran) in answers {
        match ran {
            Ran::Output(output) => devices.insert(name.to_owned(), output.into()),
            Ran::Failed(error) => failed.insert(name.to_owned(), error.into()),
            Ran::Unreachable(error) => unreachable.insert(name.to_owned(), error.into()),
            Ran::NoCommand => {
                without.push(name);
                None
            }
        };
    }
    if devices.is_empty() && failed.is_empty() && unreachable.is_empty() {
        return CallToolResult::error(vec![ContentBlock::text(format!(
            "{} {} not have `{}`",
            without.join(", "),
            if without.len() == 1 { "does" } else { "do" },
            preset.program().unwrap_or_default()
        ))]);
    }
    let nothing = devices.is_empty();
    let mut answer = Map::from_iter([("devices".to_owned(), Value::Object(devices))]);
    for (name, some) in [("failed", failed), ("unreachable", unreachable)] {
        if !some.is_empty() {
            answer.insert(name.to_owned(), Value::Object(some));
        }
    }
    if nothing {
        CallToolResult::structured_error(Value::Object(answer))
    } else {
        CallToolResult::structured(Value::Object(answer))
    }
}

impl ServerHandler for CliMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("labby-cli", env!("CARGO_PKG_VERSION")))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            self.tools
                .iter()
                .map(|preset| preset.tool(&self.devices))
                .collect(),
        ))
    }

    async fn call_tool(
        &self,
        mut request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // rmcp takes `_meta` off the request. It says whether the client can
        // show a question.
        request.meta = Some(context.meta.clone());
        let preset = self
            .tools
            .iter()
            .find(|preset| preset.name == request.name.as_ref())
            .ok_or_else(|| ErrorData::invalid_params("unknown CLI tool", None))?;
        let selected = preset.select(request.arguments.as_ref(), &self.devices)?;
        let work = async {
            let _permit = self.slots.acquire().await;
            self.call(preset, &selected, &request).await
        };
        tokio::select! {
            biased;
            () = self.shutdown.cancelled() => {
                Err(ErrorData::internal_error("CLI tool server is shutting down", None))
            }
            () = context.ct.cancelled() => {
                Err(ErrorData::internal_error("CLI tool call cancelled", None))
            }
            answer = work => Ok(answer),
        }
    }
}

pub(crate) async fn serve(path: &Path) -> Result<()> {
    let manifest = load_manifest(path)?;
    use tokio::signal::unix::{SignalKind, signal};

    let shutdown = tokio_util::sync::CancellationToken::new();
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let server = CliMcp {
        tools: manifest.tools,
        devices: manifest.devices,
        #[cfg(feature = "gateway")]
        ssh: devices::client(),
        slots: Semaphore::new(SLOTS),
        shutdown: shutdown.clone(),
    };
    let running = tokio::select! {
        _ = terminate.recv() => return Ok(()),
        _ = interrupt.recv() => return Ok(()),
        result = server.serve(rmcp::transport::stdio()) => result?,
    };
    let cancel = running.cancellation_token();
    let waiting = running.waiting();
    tokio::pin!(waiting);
    tokio::select! {
        _ = terminate.recv() => (),
        _ = interrupt.recv() => (),
        result = &mut waiting => {
            shutdown.cancel();
            result?;
            return Ok(());
        }
    }
    shutdown.cancel();
    cancel.cancel();
    tokio::time::timeout(Duration::from_secs(2), &mut waiting).await??;
    Ok(())
}

#[cfg(test)]
mod tests;
