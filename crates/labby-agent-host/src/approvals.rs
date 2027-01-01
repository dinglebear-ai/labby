//! Questions of agents that a person has answered for good: rules for commands
//! and tools, and folders they trust.
//!
//! Each owner has one list, which the host looks at before it asks anyone. So a
//! rule made in one app holds in every other, and with none open.
//!
//! - **Only a plain question is answered** (`question`). A question that a
//!   safety check, an ask rule or a hook raised goes to the person, and so does
//!   any in plan mode or from a session that only reads.
//! - **A command gets a name before it is matched** (`command`). One that can
//!   do more than its name says gets none.
//! - **Some folders are never trusted** (`folder`), and neither are settings
//!   and keys in one that is.
//! - **What can't be read answers nothing** (`store`). A list shows the error,
//!   and a change is refused.
//! - **An answer is for one call.** The agent never gets a lasting yes, so a
//!   rule that is removed stops at once.
//!
//! Rules answer Claude. Codex asks only about leaving its sandbox and about
//! risky commands, which a rule must not answer, so it always asks. A rule
//! still says which agent it is for.
//!
//! Who may change a list is for the surface to check, before it gets here.

mod command;
mod folder;
mod question;
mod store;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{AgentHostError, OwnerId, Result};
use folder::Machine;
use question::Subject;
pub(crate) use question::{LASTING, Question};
use store::{Kept, Store};

/// Most rules, and most folders, one owner can have.
pub const MAX_RULES: usize = 500;
/// How long questions go to the person after the disk hung.
const REST: Duration = Duration::from_secs(60);
/// Longest name of a tool or an action.
const MAX_NAME: usize = 200;
/// The agent whose questions rules answer.
const CLAUDE: &str = "claude";

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// An answer given for good.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub id: String,
    /// `Bash`, or an MCP tool as the agent names it.
    pub tool: String,
    /// For `Bash`, the command's program and action. Else empty.
    #[serde(rename = "match")]
    pub matches: String,
    pub on: bool,
    /// The agent whose questions it answers.
    pub agent: String,
    /// In milliseconds since 1970.
    pub made_at: i64,
    /// The app it was made in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub made_in: Option<String>,
    /// It comes from the Labby this one follows, and is changed there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub followed: bool,
}

impl Rule {
    /// Whether it covers only that very command, and not its usual options.
    #[must_use]
    pub fn is_exact(&self) -> bool {
        self.tool == "Bash" && !command::is_general(&self.matches)
    }

    /// How the rule is shown: what it allows.
    #[must_use]
    pub fn label(&self) -> String {
        if self.matches.is_empty() {
            return self.tool.clone();
        }
        self.matches.clone()
    }
}

/// A folder on this machine whose files agents read and change unasked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub path: String,
    pub on: bool,
    pub made_at: i64,
}

/// All that one owner has allowed for good.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct List {
    pub rules: Vec<Rule>,
    pub folders: Vec<Folder>,
}

/// A rule to save.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewRule {
    pub tool: String,
    #[serde(rename = "match", default)]
    pub matches: String,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub made_in: Option<String>,
}

impl NewRule {
    /// How the rule is shown to the person who can make it.
    pub(crate) fn label(&self) -> String {
        let tool = self.tool.strip_prefix("mcp__");
        match tool.and_then(|tool| tool.split_once("__")) {
            Some((server, tool)) => format!("{tool} from {server}"),
            None if command::is_general(&self.matches) => self.matches.clone(),
            None => format!("exactly \u{201c}{}\u{201d}", self.matches),
        }
    }
}

/// What an import did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Imported {
    pub rules: usize,
    pub folders: usize,
    /// Those that were here already, which stay as they are.
    pub known: usize,
    pub skipped: Vec<Skipped>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub what: String,
    pub why: String,
}

/// A question that the list answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Answer {
    /// The agent's option to pick, which allows this call alone.
    pub(crate) option: String,
    /// What allows it, for the chat and the log.
    pub(crate) by: By,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum By {
    Rule { id: String, label: String },
    Folder(String),
}

impl By {
    /// The rule's id, for the log. A folder's path says what somebody works on.
    pub(crate) fn id(&self) -> &str {
        match self {
            Self::Rule { id, .. } => id,
            Self::Folder(_) => "a trusted folder",
        }
    }

    /// What the chat shows of it.
    pub(crate) fn shown(&self) -> Value {
        match self {
            Self::Rule { id, label } => json!({"rule": {"id": id, "label": label}}),
            Self::Folder(path) => json!({"folder": path}),
        }
    }
}

/// Every owner's rules and folders.
#[derive(Debug, Clone)]
pub struct Approvals {
    store: Arc<Store>,
    /// Nobody waits for the rules until then, since the disk hung.
    rests_until: Arc<Mutex<Option<Instant>>>,
    machine: Machine,
    /// How long the disk of a test hangs.
    #[cfg(test)]
    pub(crate) hangs: Duration,
}

fn now() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

fn invalid(why: impl Into<String>) -> AgentHostError {
    AgentHostError::InvalidRequest(why.into())
}

fn is_name(text: &str) -> bool {
    !text.is_empty() && text.len() <= MAX_NAME && !text.chars().any(char::is_control)
}

/// `new` as a rule that can answer something, or why it can't.
fn checked(new: NewRule) -> Result<Rule> {
    let agent = new.agent.unwrap_or_else(|| CLAUDE.to_owned());
    if agent != CLAUDE {
        return Err(invalid(format!(
            "rules answer Claude only, so one for {agent:?} would do nothing"
        )));
    }
    if !is_name(&new.tool) || new.matches.len() > command::MAX_COMMAND {
        return Err(invalid("a rule needs the tool it allows"));
    }
    if new.tool == "Bash" {
        match command::action(&new.matches) {
            Some(action) if action == new.matches => {}
            Some(action) => {
                return Err(invalid(format!(
                    "a rule names a program and its action: use {action:?}"
                )));
            }
            None => {
                return Err(invalid(format!(
                    "{:?} can't have a rule: it can run more than it says",
                    new.matches
                )));
            }
        }
    } else if !question::is_mcp_rule(&new.tool) {
        return Err(invalid(format!(
            "{:?} can't have a rule: only commands and tools of MCP servers that don't run \
             commands can",
            new.tool
        )));
    } else if !new.matches.is_empty() {
        return Err(invalid("a rule for an MCP tool allows all its uses"));
    }
    Ok(Rule {
        id: uuid::Uuid::new_v4().to_string(),
        tool: new.tool,
        matches: new.matches,
        on: true,
        agent,
        made_at: now(),
        made_in: new.made_in.filter(|app| is_name(app)),
        followed: false,
    })
}

fn is_same(one: &Rule, other: &Rule) -> bool {
    (&one.tool, &one.matches, &one.agent) == (&other.tool, &other.matches, &other.agent)
}

fn gone(what: &str) -> AgentHostError {
    AgentHostError::NotFound(format!("that {what} is not in the list any more"))
}

fn full(what: &str) -> AgentHostError {
    AgentHostError::Conflict(format!(
        "there are {MAX_RULES} {what} already; remove some first"
    ))
}

impl Approvals {
    /// The lists in the file at `path`, which is made with the first rule.
    /// `private` is Labby's own folder.
    #[must_use]
    pub fn new(path: PathBuf, private: PathBuf) -> Self {
        Self::on(path, std::env::home_dir(), private)
    }

    fn on(path: PathBuf, home: Option<PathBuf>, private: PathBuf) -> Self {
        Self {
            store: Arc::new(Store::new(path)),
            rests_until: Arc::default(),
            machine: Machine {
                home,
                private: Some(private),
            },
            #[cfg(test)]
            hangs: Duration::ZERO,
        }
    }

    /// Do `work`, which waits for the disk, on a thread that may.
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Self) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || {
            #[cfg(test)]
            std::thread::sleep(this.hangs);
            work(&this)
        })
        .await
        .map_err(|error| AgentHostError::Unavailable(format!("approval rules: {error}")))?
    }

    /// Everything `owner` has allowed for good.
    pub async fn list(&self, owner: &OwnerId) -> Result<List> {
        let owner = owner.clone();
        self.run(move |this| {
            let (rules, folders) = this.store.read(&owner)?;
            Ok(List { rules, folders })
        })
        .await
    }

    /// Save a rule. One that is there already is turned on.
    pub async fn add_rule(&self, owner: &OwnerId, new: NewRule) -> Result<Rule> {
        let owner = owner.clone();
        self.run(move |this| {
            let rule = checked(new)?;
            this.store.change(|tx| {
                let rules = store::rules(tx, &owner, Kept::Here)?;
                if let Some(known) = rules.iter().find(|known| is_same(known, &rule)) {
                    store::set_rule(tx, &owner, &known.id, true)?;
                    return Ok(Rule {
                        on: true,
                        ..known.clone()
                    });
                }
                if rules.len() >= MAX_RULES {
                    return Err(full("rules"));
                }
                store::add_rule(tx, &owner, Kept::Here, &rule)?;
                Ok(rule)
            })
        })
        .await
    }

    /// The folder at `path` as it is kept, or why it can't be trusted: where it
    /// leads now, so that a link cannot be turned elsewhere. One that is not
    /// there could be anything once it is.
    fn folder(&self, path: &Path) -> std::result::Result<String, String> {
        let at = self.machine.trustable(path)?;
        if !at.is_dir() {
            return Err(format!("{} is not a folder", path.display()));
        }
        let path = at.to_str().ok_or("the folder's path is not plain text")?;
        Ok(path.to_owned())
    }

    /// Trust a folder of this machine. One that is there already is turned on.
    pub async fn add_folder(&self, owner: &OwnerId, path: &str) -> Result<Folder> {
        let (owner, path) = (owner.clone(), PathBuf::from(path));
        self.run(move |this| {
            let path = this.folder(&path).map_err(invalid)?;
            this.store.change(|tx| {
                let folders = store::folders(tx, &owner)?;
                if let Some(known) = folders.iter().find(|known| known.path == path) {
                    store::set_folder(tx, &owner, &path, true)?;
                    return Ok(Folder {
                        on: true,
                        ..known.clone()
                    });
                }
                if folders.len() >= MAX_RULES {
                    return Err(full("folders"));
                }
                let folder = Folder {
                    path,
                    on: true,
                    made_at: now(),
                };
                store::add_folder(tx, &owner, &folder)?;
                Ok(folder)
            })
        })
        .await
    }

    /// Turn the rule `id` on or off.
    pub async fn set_rule(&self, owner: &OwnerId, id: &str, on: bool) -> Result<()> {
        let (owner, id) = (owner.clone(), id.to_owned());
        self.run(move |this| {
            let found = this
                .store
                .change(|tx| store::set_rule(tx, &owner, &id, on))?;
            found.then_some(()).ok_or_else(|| gone("rule"))
        })
        .await
    }

    /// Turn the trust in the folder `path` on or off.
    pub async fn set_folder(&self, owner: &OwnerId, path: &str, on: bool) -> Result<()> {
        let (owner, path) = (owner.clone(), path.to_owned());
        self.run(move |this| {
            let found = this
                .store
                .change(|tx| store::set_folder(tx, &owner, &path, on))?;
            found.then_some(()).ok_or_else(|| gone("folder"))
        })
        .await
    }

    pub async fn remove_rule(&self, owner: &OwnerId, id: &str) -> Result<()> {
        let (owner, id) = (owner.clone(), id.to_owned());
        self.run(move |this| {
            let found = this
                .store
                .change(|tx| store::remove_rule(tx, &owner, &id))?;
            found.then_some(()).ok_or_else(|| gone("rule"))
        })
        .await
    }

    pub async fn remove_folder(&self, owner: &OwnerId, path: &str) -> Result<()> {
        let (owner, path) = (owner.clone(), path.to_owned());
        self.run(move |this| {
            let found = this
                .store
                .change(|tx| store::remove_folder(tx, &owner, &path))?;
            found.then_some(()).ok_or_else(|| gone("folder"))
        })
        .await
    }

    /// Take in rules and folders that an app kept itself: `{rules: [{tool,
    /// match, on, agent, made}], folders: [{path, on, made}]}`. What Labby's
    /// own checks refuse is left out and named. Doing it again changes nothing.
    pub async fn import(
        &self,
        owner: &OwnerId,
        given: Value,
        made_in: Option<String>,
    ) -> Result<Imported> {
        let owner = owner.clone();
        self.run(move |this| this.import_now(&owner, &given, made_in.as_deref()))
            .await
    }

    fn import_now(
        &self,
        owner: &OwnerId,
        given: &Value,
        made_in: Option<&str>,
    ) -> Result<Imported> {
        let part = |key: &str| match given.get(key) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(all)) if all.len() <= MAX_RULES => Ok(all.clone()),
            Some(_) => Err(invalid(format!(
                "{key:?} must be a list of at most {MAX_RULES}"
            ))),
        };
        let (rules, folders) = (part("rules")?, part("folders")?);
        let mut done = Imported::default();
        let made_at = |one: &Value| one["made"].as_i64().or_else(|| one["made_at"].as_i64());
        let mut skip = |what: String, error: &AgentHostError| {
            let why = match error {
                AgentHostError::InvalidRequest(why) => why.clone(),
                other => other.to_string(),
            };
            done.skipped.push(Skipped { what, why });
        };
        let mut new_rules = Vec::new();
        for one in &rules {
            let (tool, matches) = (
                text(one, "tool").unwrap_or_default(),
                text(one, "match").unwrap_or_default(),
            );
            let agent = text(one, "agent").filter(|agent| !agent.is_empty());
            match checked(NewRule {
                tool: tool.to_owned(),
                matches: matches.to_owned(),
                agent: agent.map(str::to_owned),
                made_in: made_in.map(str::to_owned),
            }) {
                Ok(rule) => new_rules.push(Rule {
                    // One that does not say so is off: a rule only allows.
                    on: one["on"] == true,
                    made_at: made_at(one).unwrap_or(rule.made_at),
                    ..rule
                }),
                Err(error) => skip(format!("{tool} {matches}").trim().to_owned(), &error),
            }
        }
        let mut new_folders = Vec::new();
        for one in &folders {
            let path = text(one, "path").unwrap_or_default();
            match self.folder(Path::new(path)) {
                Ok(path) => new_folders.push(Folder {
                    path,
                    on: one["on"] == true,
                    made_at: made_at(one).unwrap_or_else(now),
                }),
                Err(why) => skip(path.to_owned(), &invalid(why)),
            }
        }
        self.store.change(|tx| {
            let mut rules = store::rules(tx, owner, Kept::Here)?;
            for rule in new_rules {
                if rules.iter().any(|known| is_same(known, &rule)) {
                    done.known += 1;
                    continue;
                }
                if rules.len() >= MAX_RULES {
                    return Err(full("rules"));
                }
                store::add_rule(tx, owner, Kept::Here, &rule)?;
                rules.push(rule);
                done.rules += 1;
            }
            let known = store::folders(tx, owner)?;
            let mut known: HashSet<String> = known.into_iter().map(|one| one.path).collect();
            for folder in new_folders {
                if known.contains(&folder.path) {
                    done.known += 1;
                    continue;
                }
                if known.len() >= MAX_RULES {
                    return Err(full("folders"));
                }
                store::add_folder(tx, owner, &folder)?;
                known.insert(folder.path);
                done.folders += 1;
            }
            Ok(())
        })?;
        Ok(done)
    }

    /// The rules of `owner` for a Labby that follows this one: those made here
    /// that are on. Folders stay on their machine.
    pub async fn to_followers(&self, owner: &OwnerId) -> Result<Vec<Rule>> {
        let list = self.list(owner).await?;
        let shared = |rule: &Rule| rule.on && !rule.followed;
        Ok(list.rules.into_iter().filter(shared).collect())
    }

    /// Make `rules` all that `owner` has from the Labby this one follows; none
    /// when it follows none any more. Each is checked as one made here is, and
    /// one this Labby knows nothing of is left out.
    ///
    /// `held` is let go once it is done, also when nobody waits for it any more.
    pub async fn follow(
        &self,
        owner: &OwnerId,
        rules: Vec<Rule>,
        held: impl Send + 'static,
    ) -> Result<()> {
        let owner = owner.clone();
        self.run(move |this| {
            let _held = held;
            let mut ids = HashSet::new();
            let good = rules.into_iter().take(MAX_RULES).filter_map(|rule| {
                let checked = checked(NewRule {
                    tool: rule.tool.clone(),
                    matches: rule.matches.clone(),
                    agent: Some(rule.agent.clone()),
                    made_in: rule.made_in.clone(),
                });
                let new = is_name(&rule.id) && ids.insert(rule.id.clone());
                // Nothing of it is kept that was not checked.
                checked.ok().filter(|_| new).map(|checked| Rule {
                    id: rule.id,
                    on: rule.on,
                    made_at: rule.made_at,
                    followed: true,
                    ..checked
                })
            });
            let good: Vec<Rule> = good.collect();
            let (now, _) = this.store.read(&owner)?;
            let mut now: Vec<Rule> = now.into_iter().filter(|rule| rule.followed).collect();
            let mut next = good.clone();
            for rules in [&mut now, &mut next] {
                rules.sort_by(|one, other| one.id.cmp(&other.id));
            }
            if now == next {
                return Ok(());
            }
            this.store.change(|tx| {
                store::clear_followed(tx, &owner)?;
                good.iter()
                    .try_for_each(|rule| store::add_rule(tx, &owner, Kept::Followed, rule))
            })
        })
        .await
    }

    /// The disk did not answer in time: let no other question wait for it soon.
    pub(crate) fn rest(&self) {
        let until = Instant::now() + REST;
        *self
            .rests_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(until);
    }

    pub(crate) fn rests(&self) -> bool {
        let until = self.rests_until.lock();
        until
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|until| Instant::now() < until)
    }

    /// The answer to `question` that `owner` gave for good. Reads the disk.
    pub(crate) fn answer(&self, owner: &OwnerId, question: &Question<'_>) -> Option<Answer> {
        #[cfg(test)]
        std::thread::sleep(self.hangs);
        let option = question.once()?.to_owned();
        let subject = question.subject(&self.machine)?;
        let (rules, folders) = match self.store.read(owner) {
            Ok(list) => list,
            Err(error) => {
                tracing::warn!(
                    surface = "agent_host",
                    %error,
                    "the approval rules could not be read, so the person is asked"
                );
                return None;
            }
        };
        let by = match subject {
            Subject::Rule(tool, action) => {
                let covers = |rule: &&Rule| {
                    rule.agent == CLAUDE && rule.tool == tool && rule.matches == action
                };
                let all: Vec<&Rule> = rules.iter().filter(covers).collect();
                // One that was turned off here also stops the main Labby's.
                if all.iter().any(|rule| !rule.followed && !rule.on) {
                    return None;
                }
                let rule = all.into_iter().find(|rule| rule.on)?;
                By::Rule {
                    id: rule.id.clone(),
                    label: rule.label(),
                }
            }
            Subject::File(path) => {
                let covers = |folder: &&Folder| {
                    folder.on && self.machine.covers(Path::new(&folder.path), path)
                };
                By::Folder(folders.iter().find(covers)?.path.clone())
            }
        };
        Some(Answer { option, by })
    }

    /// The rule that would answer `question` from now on, for a person to save.
    pub(crate) fn offer(&self, question: &Question<'_>) -> Option<NewRule> {
        let Subject::Rule(tool, matches) = question.subject(&self.machine)? else {
            return None;
        };
        Some(NewRule {
            tool: tool.to_owned(),
            matches,
            agent: Some(CLAUDE.to_owned()),
            made_in: None,
        })
    }
}

#[cfg(test)]
mod tests;
