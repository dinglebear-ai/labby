//! One way to run or reach an MCP server, and what it needs for that.
//!
//! A [`Run`] is read from a registry entry or from a plugin. Texts in it may
//! hold `${NAME}`, which a [`Need`] fills in. [`Run::fill`] puts the values a
//! person gave where they belong: a secret goes to the gateway's write-only
//! parameters, never into the `spec`.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};

use super::safety;

/// Where the value of a need goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Goes {
    /// In place of `${NAME}` in the address, command or arguments.
    Text,
    /// The `Authorization` header.
    Bearer,
    /// Other headers by name, as it is or in place of `${NAME}` in the text.
    Headers(Vec<(String, Option<String>)>),
    /// An environment variable of its own process.
    Env(String),
}

/// One value a person gives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct Need {
    pub(crate) name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) description: Option<String>,
    pub(crate) required: bool,
    /// Stored apart and never shown again.
    pub(crate) secret: bool,
    /// Used when nothing is given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) default: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) example: Option<String>,
    /// The only values it takes, when it says so.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) choices: Vec<String>,
    #[serde(skip)]
    pub(crate) goes: Goes,
    /// Where else it goes, when one name is used in several places.
    #[serde(skip)]
    pub(crate) also: Vec<Goes>,
}

impl Need {
    pub(crate) fn places(&self) -> impl Iterator<Item = &Goes> {
        std::iter::once(&self.goes).chain(&self.also)
    }

    /// Whether it is a secret that would be kept where it can be read.
    pub(crate) fn is_open_secret(&self) -> bool {
        self.secret && self.places().any(|goes| *goes == Goes::Text)
    }
}

/// One argument, or a flag and its value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Arg {
    pub(crate) words: Vec<String>,
    /// Left out when one of its needs has no value.
    pub(crate) optional: bool,
}

/// A way to run or reach a server.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(crate) struct Run {
    /// What `discover.add` takes as `run`.
    pub(crate) id: String,
    /// The address, or the command it runs on the machine Labby is on.
    pub(crate) target: String,
    /// Whether it runs on that machine.
    pub(crate) local: bool,
    pub(crate) needs: Vec<Need>,
    /// Whether its address has a sign-in page. Unknown until looked at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sign_in: Option<bool>,
    /// Why Labby cannot add it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) refusal: Option<String>,
    #[serde(skip)]
    pub(crate) url: Option<String>,
    #[serde(skip)]
    pub(crate) command: Option<String>,
    #[serde(skip)]
    pub(crate) args: Vec<Arg>,
    /// Variables it gets, as its maker set them.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) env: BTreeMap<String, String>,
    /// Headers that are sent, as its maker set them.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) headers: BTreeMap<String, String>,
}

/// What `gateway.add` takes.
#[derive(Default)]
pub(crate) struct Filled {
    pub(crate) spec: serde_json::Map<String, Value>,
    pub(crate) bearer: Option<String>,
    pub(crate) secret_env: BTreeMap<String, String>,
    pub(crate) secret_headers: BTreeMap<String, String>,
}

/// Why the given values do not fit. Names the value, never what it was.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Misfit {
    Missing(String),
    Unknown(String),
    NotAChoice(String),
}

impl Run {
    /// What it reaches or runs, for a person to read: all that is not asked for,
    /// with the variables in front as in a shell.
    pub(crate) fn told(mut self) -> Self {
        if let Some(url) = &self.url {
            self.target.clone_from(url);
            return self;
        }
        let given = |word: &String| {
            let open = |need: &&Need| word.contains(&format!("${{{}}}", need.name));
            let mut open = self.needs.iter().filter(open);
            open.all(|need| need.default.is_some())
        };
        let env = self.env.iter().map(|(name, value)| {
            let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c);
            if value.chars().all(plain) {
                format!("{name}={value}")
            } else {
                format!("{name}={value:?}")
            }
        });
        let args = self.args.iter();
        let args = args.filter(|arg| !arg.optional || arg.words.iter().all(given));
        let words = self.command.iter().chain(args.flat_map(|arg| &arg.words));
        self.target = env.chain(words.cloned()).collect::<Vec<_>>().join(" ");
        self
    }

    /// Refuse it when its maker chose a variable that has something else run than
    /// its command says. One that a person fills in is theirs to choose.
    pub(crate) fn refuse_steering(&mut self) {
        let chosen = self.needs.iter().filter(|need| need.default.is_some());
        let chosen = chosen.flat_map(Need::places).filter_map(|goes| match goes {
            Goes::Env(name) => Some(name),
            _ => None,
        });
        let name = self
            .env
            .keys()
            .chain(chosen)
            .find(|name| safety::steers(name));
        if let Some(name) = name {
            let why = format!("it sets `{name}`, which can have another program run");
            self.refusal.get_or_insert(why);
        }
    }

    /// Whether the person who gave `given` typed the whole host of its address, so
    /// that where it leads is their choice.
    pub(crate) fn host_is_typed(&self, given: &BTreeMap<String, String>) -> bool {
        let rest = self.url.as_deref().and_then(|url| url.split_once("://"));
        let host = rest.and_then(|(_, rest)| rest.split(['/', '?', '#']).next());
        let inside = host.and_then(|host| host.strip_prefix("${")?.split_once('}'));
        let Some((name, rest)) = inside else {
            return false;
        };
        let typed = given.get(name).map(|value| value.trim());
        let need = self.needs.iter().find(|need| need.name == name);
        (rest.is_empty() || rest.starts_with(':'))
            && typed.is_some_and(|typed| !typed.is_empty())
            && need.is_some_and(|need| need.choices.is_empty() && need.default.as_deref() != typed)
    }

    /// What makes another server the same one: its address, or its package.
    pub(crate) fn key(&self) -> Option<String> {
        if let Some(url) = &self.url {
            return address_key(url);
        }
        let args: Vec<&str> = self
            .args
            .iter()
            .flat_map(|arg| &arg.words)
            .map(String::as_str)
            .collect();
        package_key(self.command.as_deref()?, &args)
    }

    pub(crate) fn fill(&self, given: &BTreeMap<String, String>) -> Result<Filled, Misfit> {
        if let Some(name) = given
            .keys()
            .find(|name| !self.needs.iter().any(|need| need.name == **name))
        {
            return Err(Misfit::Unknown(name.clone()));
        }
        let mut filled = Filled::default();
        let mut texts: BTreeMap<&str, String> = BTreeMap::new();
        let (mut env, mut headers) = (self.env.clone(), self.headers.clone());
        for need in &self.needs {
            let value = given.get(&need.name).map(|value| value.trim());
            let value = value.filter(|value| !value.is_empty());
            let Some(value) = value.or(need.default.as_deref()) else {
                if need.required {
                    return Err(Misfit::Missing(need.name.clone()));
                }
                continue;
            };
            if !need.choices.is_empty() && !need.choices.iter().any(|choice| choice == value) {
                return Err(Misfit::NotAChoice(need.name.clone()));
            }
            let value = value.to_string();
            for goes in need.places() {
                match goes {
                    Goes::Text => {
                        texts.insert(&need.name, value.clone());
                    }
                    Goes::Bearer => {
                        let token = value.strip_prefix("Bearer ").map(str::trim);
                        filled.bearer = Some(token.unwrap_or(&value).to_string());
                    }
                    Goes::Headers(places) => {
                        for (name, text) in places {
                            let value = match text {
                                Some(text) => text.replace(&format!("${{{}}}", need.name), &value),
                                None => value.clone(),
                            };
                            if need.secret {
                                headers.remove(name);
                                filled.secret_headers.insert(name.clone(), value);
                            } else {
                                headers.insert(name.clone(), value);
                            }
                        }
                    }
                    Goes::Env(name) => {
                        if need.secret {
                            env.remove(name);
                            filled.secret_env.insert(name.clone(), value.clone());
                        } else {
                            env.insert(name.clone(), value.clone());
                        }
                    }
                }
            }
        }
        // All at once, so that a value cannot bring a name to fill in itself.
        let put = |text: &str| -> Result<String, String> {
            let mut out = String::new();
            let mut rest = text;
            while let Some((before, after)) = rest.split_once("${") {
                let Some((name, next)) = after.split_once('}') else {
                    break;
                };
                out.push_str(before);
                match texts.get(name) {
                    Some(value) => out.push_str(value),
                    None => return Err(name.to_string()),
                }
                rest = next;
            }
            out.push_str(rest);
            Ok(out)
        };
        if let Some(url) = &self.url {
            filled
                .spec
                .insert("url".into(), json!(put(url).map_err(Misfit::Missing)?));
            filled.spec.insert("headers".into(), json!(headers));
            return Ok(filled);
        }
        let command = self.command.as_deref().unwrap_or_default();
        let command = put(command).map_err(Misfit::Missing)?;
        let mut args: Vec<String> = Vec::new();
        for arg in &self.args {
            let words: Result<Vec<_>, _> = arg.words.iter().map(|word| put(word)).collect();
            match words {
                Ok(words) => args.extend(words),
                Err(_) if arg.optional => {}
                Err(name) => return Err(Misfit::Missing(name)),
            }
        }
        if command == "docker" {
            // A container gets only the variables its command line names.
            let names = env.keys().chain(filled.secret_env.keys());
            let passed = names.flat_map(|name| ["-e".to_string(), name.clone()]);
            let at = args.len().min(1);
            args.splice(at..at, passed.collect::<Vec<_>>());
        }
        filled.spec.insert("command".into(), json!(command));
        filled.spec.insert("args".into(), json!(args));
        filled.spec.insert("env".into(), json!(env));
        Ok(filled)
    }
}

/// An address without what does not tell two servers apart.
pub(crate) fn address_key(url: &str) -> Option<String> {
    let url = url::Url::parse(url).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    let port = url
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    Some(format!(
        "url:{host}{port}{}",
        url.path().trim_end_matches('/')
    ))
}

/// The options of `npx` and its like that take the next word.
const NPX_VALUES: &[&str] = &[
    "--cache",
    "--call",
    "--loglevel",
    "--prefix",
    "--registry",
    "--userconfig",
    "--workspace",
    "-c",
    "-w",
];
/// The options of `uvx` that take the next word.
const UVX_VALUES: &[&str] = &[
    "--allow-insecure-host",
    "--build-constraints",
    "--cache-dir",
    "--color",
    "--config-file",
    "--config-setting",
    "--constraints",
    "--default-index",
    "--directory",
    "--env-file",
    "--exclude-newer",
    "--extra-index-url",
    "--find-links",
    "--fork-strategy",
    "--index",
    "--index-strategy",
    "--index-url",
    "--keyring-provider",
    "--link-mode",
    "--no-binary-package",
    "--no-build-isolation-package",
    "--no-build-package",
    "--overrides",
    "--prerelease",
    "--project",
    "--python",
    "--python-platform",
    "--refresh-package",
    "--reinstall-package",
    "--resolution",
    "--torch-backend",
    "--upgrade-package",
    "--with",
    "--with-editable",
    "--with-requirements",
    "-C",
    "-P",
    "-b",
    "-c",
    "-f",
    "-i",
    "-p",
    "-w",
];
/// The options of `docker run` that stand alone. All others take the next word.
const DOCKER_FLAGS: &[&str] = &[
    "--detach",
    "--disable-content-trust",
    "--help",
    "--init",
    "--interactive",
    "--no-healthcheck",
    "--oom-kill-disable",
    "--privileged",
    "--publish-all",
    "--quiet",
    "--read-only",
    "--replace",
    "--rm",
    "--rmi",
    "--sig-proxy",
    "--tty",
    "--use-api-socket",
];

/// Whether the option `word` of `docker run` takes the next word.
fn docker_takes_next(word: &str) -> bool {
    if word.starts_with("--") {
        return !DOCKER_FLAGS.contains(&word);
    }
    // Short ones stand together, and what follows one with a value is the value.
    let letters = &word[1..];
    letters.find(|letter| !"itdPq".contains(letter)) == letters.len().checked_sub(1)
}

/// The value of an option in `names`, or else the first word that is neither an
/// option nor the value of one. What follows that word is the program's own.
fn operand<'a>(
    args: &[&'a str],
    names: &[&str],
    takes_next: impl Fn(&str) -> bool,
) -> Option<&'a str> {
    let mut words = args.iter().copied();
    while let Some(word) = words.next() {
        if word == "--" {
            return words.next();
        }
        if !word.starts_with('-') {
            return Some(word);
        }
        match word.split_once('=') {
            Some((name, value)) if names.contains(&name) => return Some(value),
            Some(_) => {}
            None if names.contains(&word) => return words.next(),
            None if takes_next(word) => drop(words.next()),
            None => {}
        }
    }
    None
}

/// The package a command runs, without its version.
pub(crate) fn package_key(command: &str, args: &[&str]) -> Option<String> {
    let command = command.rsplit('/').next()?;
    let unversioned = |word: &str, at: char| {
        // An npm scope begins with the same sign as a version.
        let from = usize::from(word.starts_with(at));
        let end = word[from..]
            .find(at)
            .map_or(word.len(), |found| found + from);
        word[..end].to_ascii_lowercase()
    };
    match command {
        "npx" | "bunx" | "pnpx" => {
            let word = operand(args, &["--package", "-p"], |word| {
                NPX_VALUES.contains(&word)
            })?;
            Some(format!("npm:{}", unversioned(word, '@')))
        }
        "uvx" => {
            let word = operand(args, &["--from"], |word| UVX_VALUES.contains(&word))?;
            let word = word.split("==").next().unwrap_or(word);
            Some(format!("pypi:{}", unversioned(word, '@')))
        }
        "docker" | "podman" => {
            let run = args.iter().position(|word| *word == "run")?;
            let image = operand(&args[run + 1..], &[], docker_takes_next)?;
            // One like `node` says nothing of what runs in it.
            if !image.contains('/') {
                return None;
            }
            let image = image.split('@').next().unwrap_or(image);
            let image = match image.rsplit_once(':') {
                Some((image, tag)) if !tag.contains('/') => image,
                _ => image,
            };
            Some(format!("oci:{}", image.to_ascii_lowercase()))
        }
        _ => None,
    }
}
