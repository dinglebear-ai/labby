//! One way to run or reach an MCP server, and what it needs for that.
//!
//! A [`Run`] is read from a registry entry or from a plugin. Texts in it may
//! hold `${NAME}`, which a [`Need`] fills in. [`Run::fill`] puts the values a
//! person gave where they belong: a secret goes to the gateway's write-only
//! parameters, never into the `spec`.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};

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
    #[serde(skip)]
    pub(crate) env: BTreeMap<String, String>,
    #[serde(skip)]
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
    /// What it reaches or runs, for a person to read.
    pub(crate) fn told(mut self) -> Self {
        let words = self.command.iter().chain(
            self.args
                .iter()
                .filter(|arg| !arg.optional)
                .flat_map(|arg| &arg.words),
        );
        self.target = match &self.url {
            Some(url) => url.clone(),
            None => words.map(String::as_str).collect::<Vec<_>>().join(" "),
        };
        self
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
            match &need.goes {
                Goes::Text => {
                    texts.insert(&need.name, value);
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
                        filled.secret_env.insert(name.clone(), value);
                    } else {
                        env.insert(name.clone(), value);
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
            let word = args.iter().find(|word| !word.starts_with('-'))?;
            Some(format!("npm:{}", unversioned(word, '@')))
        }
        "uvx" => {
            let from = args.iter().position(|word| *word == "--from");
            let word = match from {
                Some(at) => args.get(at + 1)?,
                None => args.iter().find(|word| !word.starts_with('-'))?,
            };
            let word = word.split("==").next().unwrap_or(word);
            Some(format!("pypi:{}", unversioned(word, '@')))
        }
        "docker" | "podman" => {
            // The image is the first word with a slash that is no flag's value.
            let image = args
                .iter()
                .find(|word| !word.starts_with(['-', '/', '.']) && word.contains('/'))?;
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
