//! Repositories that hold plugins, skills and servers: the public marketplaces,
//! the ones in Stash, and the ones that a marketplace sends to.
//!
//! What is not in Stash is fetched into `$LABBY_HOME/discover`, apart from the
//! skill sources, so nothing of it is ever served. Repositories that only one
//! plugin needed are dropped again when there are too many.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::chat_library::{agents_in, plugin_name};
use crate::config::skill_sources::GitSkillSourceConfig;
use crate::plugin_layout::{
    self, LocalPlugin, RemotePlugin, all_plugins, confined, remote_plugins,
};
use crate::plugin_servers::{self, Goes as PluginGoes, PluginServer};
use crate::skills::git_sources::{self, CheckoutSkill, Reach};

use super::run::{Arg, Goes, Need, Run};
use super::{
    CLAUDE, CODEX, Counts, Have, Item, Kind, Part, STASH, Text, github, plain, safety, skills_sh,
    web,
};

/// Folder under `$LABBY_HOME` for what is fetched only to look at.
const DIR: &str = crate::durable_state::DISCOVER;
/// How old a public marketplace may be before it is fetched again.
const FRESH: Duration = Duration::from_hours(1);
/// Most repositories kept because one plugin is in them.
const MAX_KEPT: usize = 40;
/// Longest a search waits for a marketplace that was never fetched.
const PATIENCE: Duration = Duration::from_secs(8);

/// A public marketplace.
pub(crate) struct Market {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
    pub(crate) url: &'static str,
    /// Its name as the source of a server; no skill source can have a name with
    /// a dot, so the two never mix.
    pub(crate) cache: &'static str,
}

pub(crate) const MARKETS: [Market; 2] = [
    Market {
        id: CLAUDE,
        name: "Claude",
        url: "https://github.com/anthropics/claude-plugins-official.git",
        cache: "market.claude",
    },
    Market {
        id: CODEX,
        name: "Codex",
        url: "https://github.com/openai/plugins.git",
        cache: "market.codex",
    },
];

/// A checkout and where it is from.
#[derive(Debug, Clone)]
pub(crate) struct Repo {
    /// The place it is, as in [`super::Place`].
    pub(crate) source: String,
    /// The source that servers of its plugins name themselves by.
    pub(crate) name: String,
    /// What to fetch it with again, for a skill source of its own.
    pub(crate) config: GitSkillSourceConfig,
    pub(crate) checkout: PathBuf,
}

/// A plugin whose files are here.
#[derive(Debug, Clone)]
pub(crate) struct Plugin {
    pub(crate) name: String,
    /// Its folder in the checkout, empty for the top level.
    pub(crate) dir: String,
    pub(crate) description: Option<String>,
    pub(crate) by: Option<String>,
    pub(crate) homepage: Option<String>,
    /// Whether it is only the repository, which nothing calls a plugin.
    pub(crate) loose: bool,
    pub(crate) skills: Vec<Skill>,
    pub(crate) servers: Vec<PluginServer>,
    /// Names and descriptions.
    pub(crate) agents: Vec<(String, String)>,
    pub(crate) others: usize,
}

#[derive(Debug, Clone)]
pub(crate) struct Skill {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) dir: PathBuf,
}

/// All that a repository holds or lists.
#[derive(Debug, Clone, Default)]
pub(crate) struct Listing {
    pub(crate) plugins: Vec<Plugin>,
    pub(crate) remote: Vec<RemotePlugin>,
    /// Whether it has a marketplace.
    pub(crate) market: bool,
}

fn blank(name: &str, url: &str) -> GitSkillSourceConfig {
    GitSkillSourceConfig {
        name: name.to_string(),
        url: url.to_string(),
        git_ref: None,
        root: None,
        path: None,
        interval_secs: None,
        expose_skills: None,
        expose_agents: None,
        disabled_skills: Default::default(),
        only_skills: Some(Default::default()),
    }
}

fn home() -> PathBuf {
    labby_runtime::lab_home().join(DIR)
}

/// One fetch of a repository at a time, and when it was last tried.
#[derive(Default)]
struct Tries {
    gate: Arc<tokio::sync::Mutex<()>>,
    last: Option<(Instant, Result<(), String>)>,
}

static TRIES: LazyLock<Mutex<BTreeMap<String, Tries>>> = LazyLock::new(Mutex::default);

fn tries<T>(name: &str, with: impl FnOnce(&mut Tries) -> T) -> T {
    let mut tries = TRIES.lock().unwrap_or_else(PoisonError::into_inner);
    with(tries.entry(name.to_string()).or_default())
}

/// Fetch `config` unless that was done a moment ago. Runs on when the caller
/// stops waiting, so the next one finds it done.
async fn fetch(config: GitSkillSourceConfig, reach: Reach) -> Result<PathBuf, String> {
    if web::offline() {
        return Err(web::TURNED_OFF.to_string());
    }
    let task = tokio::spawn(async move {
        let gate = tries(&config.name, |tries| Arc::clone(&tries.gate));
        let _held = gate.lock().await;
        let recent = tries(&config.name, |tries| {
            tries.last.clone().filter(|(at, outcome)| {
                let fresh = if outcome.is_ok() {
                    FRESH
                } else {
                    Duration::from_secs(20)
                };
                at.elapsed() < fresh
            })
        });
        match (recent, git_sources::fetched_apart(&home(), &config)) {
            (Some((_, Ok(()))), Some(checkout)) => return Ok(checkout),
            (Some((_, Err(why))), _) => return Err(why),
            _ => {}
        }
        let fetched = git_sources::fetch_apart(&home(), &config, &reach).await;
        let outcome = fetched.as_ref().map(|_| ()).map_err(Clone::clone);
        tries(&config.name, |tries| {
            tries.last = Some((Instant::now(), outcome))
        });
        fetched
    });
    task.await
        .unwrap_or_else(|_| Err("the fetch was stopped".to_string()))
}

/// Where a public marketplace stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum State {
    Ready,
    /// Being fetched for the first time.
    Loading,
    Failed(String),
}

/// A public marketplace, fetched if that is due. One that is here is used as it
/// is while a newer one is fetched.
pub(crate) async fn market(market: &Market) -> Result<Repo, State> {
    let config = blank(market.cache, market.url);
    let repo = |checkout| Repo {
        source: market.id.to_string(),
        name: market.cache.to_string(),
        config: config.clone(),
        checkout,
    };
    if let Some(checkout) = git_sources::fetched_apart(&home(), &config) {
        let due = tries(market.cache, |tries| {
            tries
                .last
                .as_ref()
                .is_none_or(|(at, _)| at.elapsed() >= FRESH)
        });
        if due {
            drop(tokio::spawn(fetch(config.clone(), Reach::Any)));
        }
        return Ok(repo(checkout));
    }
    match tokio::time::timeout(PATIENCE, fetch(config.clone(), Reach::Any)).await {
        Ok(Ok(checkout)) => Ok(repo(checkout)),
        Ok(Err(why)) => Err(State::Failed(why)),
        Err(_) => Err(State::Loading),
    }
}

/// The repositories in Stash, without the ones that are one plugin of another.
pub(crate) fn in_stash() -> Vec<Repo> {
    let configured = git_sources::configured().into_iter();
    let whole = configured.filter(|config| config.root.is_none());
    whole.filter_map(of_stash).collect()
}

fn of_stash(config: GitSkillSourceConfig) -> Option<Repo> {
    Some(Repo {
        source: format!("{STASH}{}", config.name),
        name: config.name.clone(),
        checkout: git_sources::live_files(&config)?,
        config,
    })
}

/// The repository of a place: a public marketplace or one in Stash.
pub(crate) async fn place(source: &str) -> Option<Result<Repo, State>> {
    if let Some(known) = MARKETS.iter().find(|market| market.id == source) {
        return Some(market(known).await);
    }
    let name = source.strip_prefix(STASH)?;
    let mut configured = git_sources::configured().into_iter();
    let config = configured.find(|config| config.name == name)?;
    Some(of_stash(config).ok_or(State::Loading))
}

/// The name a repository is kept under when nothing else names it.
fn kept_name(config: &GitSkillSourceConfig) -> String {
    use sha2::Digest as _;
    let whole = format!(
        "{}\n{}",
        git_sources::repository(&config.url),
        config.git_ref.as_deref().unwrap_or_default()
    );
    let digest = hex::encode(sha2::Sha256::digest(whole.as_bytes()));
    format!("repo.{}", &digest[..24])
}

fn kept(url: &str, git_ref: Option<&str>, root: &str) -> GitSkillSourceConfig {
    let mut config = blank("", url);
    config.git_ref = git_ref.map(str::to_string);
    config.root = (!root.is_empty()).then(|| root.to_string());
    config.name = kept_name(&config);
    config
}

/// Any repository, to look inside before it is added.
pub(crate) async fn look(
    source: &str,
    url: &str,
    git_ref: Option<&str>,
    root: &str,
) -> Result<Repo, String> {
    look_within(source, kept(url, git_ref, root), Reach::Any).await
}

async fn look_within(
    source: &str,
    config: GitSkillSourceConfig,
    reach: Reach,
) -> Result<Repo, String> {
    let checkout = fetch(config.clone(), reach).await?;
    drop(tokio::task::spawn_blocking(|| drop_old(&home())));
    Ok(Repo {
        source: source.to_string(),
        name: config.name.clone(),
        config,
        checkout,
    })
}

/// The repository that a marketplace sends to for `plugin`.
pub(crate) async fn look_remote(source: &str, plugin: &RemotePlugin) -> Result<Repo, String> {
    // A stranger's list names it, so it may not lead into a private network.
    if let Some(refusal) = safety::refusal(&plugin.url) {
        return Err(refusal.to_string());
    }
    let found = labby_gateway::security::ssrf::resolve_external_https_url(&plugin.url)
        .await
        .map_err(|_| "its address is not a public one".to_string())?;
    let config = kept(&plugin.url, plugin.git_ref.as_deref(), &plugin.root);
    // GitHub sends a renamed repository on, and only to itself.
    let reach = if github(&plugin.url).is_some() {
        Reach::Any
    } else {
        Reach::only(&plugin.url, &found)
    };
    look_within(source, config, reach).await
}

/// What [`look_remote`] fetched before, without fetching.
fn looked_at(source: &str, plugin: &RemotePlugin) -> Option<Repo> {
    let config = kept(&plugin.url, plugin.git_ref.as_deref(), &plugin.root);
    Some(Repo {
        source: source.to_string(),
        name: config.name.clone(),
        checkout: git_sources::fetched_apart(&home(), &config)?,
        config,
    })
}

/// Drop the repositories that were looked at the longest time ago.
fn drop_old(home: &Path) {
    let parent = git_sources::apart_dir(home, "x");
    let Some(Ok(entries)) = parent.parent().map(std::fs::read_dir) else {
        return;
    };
    let mut kept: Vec<(SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("repo."))
        .filter_map(|entry| {
            let at = std::fs::metadata(entry.path().join("current")).ok()?;
            Some((at.modified().ok()?, entry.path()))
        })
        .collect();
    kept.sort();
    let extra = kept.len().saturating_sub(MAX_KEPT);
    for (_, dir) in kept.into_iter().take(extra) {
        let _gone = std::fs::remove_dir_all(dir);
    }
}

impl Repo {
    /// Read what it holds. A checkout never changes, so this is remembered.
    pub(crate) async fn listing(&self) -> Arc<Listing> {
        /// The checkout, the name and the folder that is looked in.
        type Key = (PathBuf, String, Option<String>);
        static KNOWN: LazyLock<Mutex<HashMap<Key, Arc<Listing>>>> = LazyLock::new(Mutex::default);
        let key = (
            self.checkout.clone(),
            self.name.clone(),
            self.config.path.clone(),
        );
        let known = || KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(listing) = known().get(&key) {
            return Arc::clone(listing);
        }
        let (checkout, name, path) = key.clone();
        let read = tokio::task::spawn_blocking(move || {
            read_listing(
                &labby_runtime::lab_home(),
                &checkout,
                &name,
                path.as_deref(),
            )
        });
        let listing = Arc::new(read.await.unwrap_or_default());
        let mut known = known();
        known.retain(|(checkout, ..), _| checkout.is_dir());
        known.insert(key, Arc::clone(&listing));
        listing
    }

    fn github(&self) -> Option<String> {
        github(&self.config.url)
    }

    /// Everything in it that could be added, each as an item of its own.
    pub(crate) async fn items(&self, have: &Have) -> Vec<Item> {
        let listing = self.listing().await;
        let mut items = Vec::new();
        for plugin in &listing.plugins {
            items.extend(self.plugin_items(plugin, None, have));
        }
        for plugin in &listing.remote {
            match looked_at(&self.source, plugin) {
                Some(repo) => {
                    let inside = repo.listing().await;
                    match main_plugin(&inside) {
                        Some(main) => items.extend(repo.plugin_items(main, Some(plugin), have)),
                        None => items.push(self.remote_item(plugin, have)),
                    }
                }
                None => items.push(self.remote_item(plugin, have)),
            }
        }
        items
    }

    /// A plugin nobody has looked inside yet.
    fn remote_item(&self, plugin: &RemotePlugin, have: &Have) -> Item {
        let id = format!("plugin:{}/{}", self.source, plugin.name);
        let mut item = Item::new(id, Kind::Plugin, &plugin.name, &self.source, &plugin.name);
        let repo = github(&plugin.url);
        let owner = repo.as_deref().and_then(|repo| repo.split('/').next());
        item.by = plugin.about.by.clone().or(owner.map(str::to_string));
        item.title = title_of(&plugin.name, item.by.as_deref());
        item.description = plugin.description.clone();
        item.official = self.is_public();
        item.link = plugin
            .about
            .homepage
            .clone()
            .or(Some(web_address(&plugin.url)));
        item.keys = plugin_keys(&plugin.name, item.by.as_deref(), owner);
        item.added = have.plugin(&plugin.url, &plugin.root, None);
        item
    }

    fn is_public(&self) -> bool {
        MARKETS.iter().any(|market| market.id == self.source)
    }

    /// A plugin as one item, or what it holds when it is no more than that.
    pub(crate) fn plugin_items(
        &self,
        plugin: &Plugin,
        listed: Option<&RemotePlugin>,
        have: &Have,
    ) -> Vec<Item> {
        let parts = self.parts(plugin, have);
        let usable: Vec<&Part> = parts.iter().collect();
        if usable.is_empty() && plugin.others == 0 {
            return Vec::new();
        }
        // The list that names it knows it by this name.
        let name = listed.map_or(plugin.name.as_str(), |listed| listed.name.as_str());
        let id = format!("plugin:{}/{name}", self.source);
        if plugin.loose {
            let each = usable.iter().map(|part| {
                let mut item = self.part_item(plugin, listed, part);
                item.id = format!("{id}#{}", part.id);
                item
            });
            return each.collect();
        }
        if let [only] = usable.as_slice()
            && plugin.others == 0
            && only.kind != Kind::Agent
        {
            let mut item = self.part_item(plugin, listed, only);
            item.found_in[0].name = name.to_string();
            item.id = id;
            return vec![item];
        }
        let mut item = Item::new(id, Kind::Plugin, name, &self.source, name);
        self.say(&mut item, plugin, listed);
        item.title = title_of(name, item.by.as_deref());
        let count = |kind| usable.iter().filter(|part| part.kind == kind).count();
        item.parts = Some(Counts {
            servers: count(Kind::Server),
            skills: count(Kind::Skill),
            agents: count(Kind::Agent),
            others: plugin.others,
        });
        let added: Vec<_> = usable
            .iter()
            .filter_map(|part| part.added.clone())
            .collect();
        item.added = added.first().cloned().map(|mut first| {
            first.on = added.iter().any(|added| added.on);
            first
        });
        let owner = self.owner();
        item.keys = plugin_keys(name, item.by.as_deref(), owner.as_deref());
        vec![item]
    }

    fn owner(&self) -> Option<String> {
        let repo = self.github()?;
        repo.split('/').next().map(str::to_string)
    }

    /// Who made it, what it is and where it lives.
    fn say(&self, item: &mut Item, plugin: &Plugin, listed: Option<&RemotePlugin>) {
        let about = listed.map(|listed| &listed.about);
        let by = about.and_then(|about| about.by.clone());
        item.by = by.or_else(|| plugin.by.clone()).or_else(|| self.owner());
        let said = about.and_then(|about| about.description.clone());
        item.description = said.or_else(|| plugin.description.clone());
        item.official = self.is_public();
        let homepage = about.and_then(|about| about.homepage.clone());
        let homepage = homepage.or_else(|| plugin.homepage.clone());
        item.link = homepage.or_else(|| Some(web_address(&self.config.url)));
    }

    fn part_item(&self, plugin: &Plugin, listed: Option<&RemotePlugin>, part: &Part) -> Item {
        let mut item = Item::new(
            String::new(),
            part.kind,
            &part.name,
            &self.source,
            &part.name,
        );
        self.say(&mut item, plugin, listed);
        if part.description.is_some() {
            item.description.clone_from(&part.description);
        }
        if part.kind == Kind::Server {
            item.title = title_of(&part.name, item.by.as_deref());
        }
        item.added.clone_from(&part.added);
        match (&part.run, part.kind) {
            (Some(run), _) => item.keys.extend(run.key()),
            (None, Kind::Skill) => {
                let owner = self.owner();
                let owner = owner.as_deref().unwrap_or(&self.name);
                item.keys.push(skills_sh::key(owner, &part.name));
            }
            _ => {}
        }
        item
    }

    /// Whether the folder of a plugin shows `files` by itself. A marketplace can
    /// say where they are, and then only the whole repository does.
    pub(crate) async fn shows_alone(&self, plugin: &Plugin, files: &[Part]) -> bool {
        if plugin.dir.is_empty() {
            return true;
        }
        let Some(folder) = confined(&self.checkout, &plugin.dir) else {
            return false;
        };
        let named = |kind: Kind| {
            let parts = files.iter().filter(move |part| part.kind == kind);
            parts.map(|part| part.name.clone()).collect::<Vec<_>>()
        };
        let (skills, agents) = (named(Kind::Skill), named(Kind::Agent));
        let skills = plugin.skills.iter().filter(|it| skills.contains(&it.name));
        let skills: Vec<PathBuf> = skills.map(|skill| skill.dir.clone()).collect();
        let name = self.name.clone();
        let read = tokio::task::spawn_blocking(move || {
            let real = |dir: &PathBuf| std::fs::canonicalize(dir).ok();
            let shown = git_sources::skills_in(&folder, None);
            let shown: Vec<_> = shown.iter().map(|skill| real(&skill.dir)).collect();
            let known = agents_in(&folder, &name);
            skills.iter().all(|dir| shown.contains(&real(dir)))
                && agents
                    .iter()
                    .all(|name| known.iter().any(|agent| agent.name == *name))
        });
        read.await.unwrap_or(false)
    }

    /// The parts of a plugin that Labby can use, with what is in it already.
    pub(crate) fn parts(&self, plugin: &Plugin, have: &Have) -> Vec<Part> {
        let servers = plugin.servers.iter().map(|server| {
            let run = run_of(server);
            Part {
                id: format!("server/{}", server.name),
                kind: Kind::Server,
                name: server.name.clone(),
                description: None,
                added: have.server(run.key().as_slice(), Some((&self.name, server))),
                run: Some(run),
            }
        });
        let root = self.config.root.as_deref().unwrap_or_default();
        let dir = plugin_layout::join(root, &plugin.dir);
        let dir = dir.trim_end_matches('/');
        let skills = plugin.skills.iter().map(|skill| Part {
            id: format!("skill/{}", skill.name),
            kind: Kind::Skill,
            name: skill.name.clone(),
            description: skill.description.clone(),
            run: None,
            added: have.skill(&self.config.url, Some(dir), &skill.name),
        });
        let called = Some(&*plugin.name).filter(|name| *name != self.name);
        let agents = plugin.agents.iter().map(|(name, description)| Part {
            id: format!("agent/{name}"),
            kind: Kind::Agent,
            name: name.clone(),
            description: Some(description.clone()).filter(|text| !text.is_empty()),
            run: None,
            added: have.agent(&self.config.url, dir, called, name),
        });
        servers.chain(skills).chain(agents).collect()
    }
}

/// The plugin a repository is, when a marketplace sends to it for one.
pub(crate) fn main_plugin(listing: &Listing) -> Option<&Plugin> {
    let top = listing.plugins.iter().find(|plugin| plugin.dir.is_empty());
    top.or_else(|| listing.plugins.first())
}

/// How a name made for a command line is written for people: as its maker writes
/// the same name, or else with capitals.
fn title_of(name: &str, by: Option<&str>) -> String {
    if let Some(by) = by.filter(|by| plain(by) == plain(name)) {
        let typed = by.chars().any(char::is_uppercase);
        return if typed {
            by.to_string()
        } else {
            super::registry::capitals(by)
        };
    }
    super::registry::capitals(name)
}

/// A page to open for a repository.
fn web_address(url: &str) -> String {
    match github(url) {
        Some(repo) => format!("https://github.com/{repo}"),
        None => git_sources::redact(url),
    }
}

/// A plugin of one name from one maker is the same plugin. A maker is known by
/// name or by the account its repository is under, where every sign counts.
pub(super) fn plugin_keys(name: &str, by: Option<&str>, owner: Option<&str>) -> Vec<String> {
    let name = name.to_ascii_lowercase();
    let makers = [by, owner].into_iter().flatten();
    let makers = makers.map(|maker| maker.trim().to_lowercase());
    let mut keys: Vec<_> = makers
        .filter(|maker| !maker.is_empty())
        .map(|maker| format!("plugin:{name}:{maker}"))
        .collect();
    keys.dedup();
    keys
}

pub(crate) fn text_of(skill: &Skill) -> Option<Text> {
    Some(Text {
        skill_md: git_sources::read_skill_md(&skill.dir)?,
        files: git_sources::skill_files(&skill.dir),
    })
}

/// What a plugin's server needs, in the same form as a registry's.
pub(crate) fn run_of(server: &PluginServer) -> Run {
    let text = |key: &str| server.spec[key].as_str().map(str::to_string);
    let pairs = |key: &str| -> BTreeMap<String, String> {
        let map = server.spec[key].as_object();
        map.into_iter()
            .flatten()
            .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_string())))
            .collect()
    };
    let args = server.spec["args"].as_array().into_iter().flatten();
    let args = args.filter_map(|arg| arg.as_str()).map(|arg| Arg {
        words: vec![arg.to_string()],
        optional: false,
    });
    // A header that the plugin fills from the environment is asked for instead.
    let asked = pairs("headers_env");
    let needs = server.asks.iter().map(|ask| {
        // One variable can fill several headers.
        let headers = asked.iter().filter(|(_, variable)| **variable == ask.name);
        let places: Vec<_> = headers.map(|(header, _)| (header.clone(), None)).collect();
        let goes = match ask.goes_to {
            PluginGoes::Text => Goes::Text,
            PluginGoes::BearerToken => Goes::Bearer,
            PluginGoes::LabbyEnv if !places.is_empty() => Goes::Headers(places),
            PluginGoes::SecretEnv | PluginGoes::LabbyEnv => Goes::Env(ask.name.clone()),
        };
        Need {
            name: ask.name.clone(),
            description: None,
            required: true,
            secret: goes != Goes::Text,
            default: None,
            example: None,
            choices: Vec::new(),
            goes,
            also: Vec::new(),
        }
    });
    // A secret in an argument or an address would be kept where it can be read.
    let open = server.asks.iter().find(|ask| {
        ask.goes_to == PluginGoes::Text && labby_runtime::redact::is_sensitive_key(&ask.name)
    });
    let open = open.map(|ask| {
        format!(
            "it wants the secret `{}` in its command or address, where it can be read",
            ask.name
        )
    });
    let mut run = Run {
        id: format!("server/{}", server.name),
        local: server.spec["command"].is_string(),
        needs: needs.collect(),
        refusal: server.refusal.clone().or(open),
        url: text("url"),
        command: text("command"),
        args: args.collect(),
        env: pairs("env"),
        headers: pairs("headers"),
        ..Run::default()
    };
    run.refuse_steering();
    run.told()
}

/// How many commands and hooks a plugin has.
fn others(checkout: &Path, dir: &str) -> usize {
    let commands = confined(checkout, &plugin_layout::join(dir, "commands"));
    let commands = commands.and_then(|folder| std::fs::read_dir(folder).ok());
    let commands = commands.into_iter().flatten().flatten();
    let commands = commands.filter(|file| file.path().extension().is_some_and(|end| end == "md"));
    let hooks = confined(checkout, &plugin_layout::join(dir, "hooks"));
    commands.count() + usize::from(hooks.is_some_and(|hooks| hooks.join("hooks.json").is_file()))
}

/// Read a checkout. Blocking.
pub(super) fn read_listing(
    home: &Path,
    checkout: &Path,
    source: &str,
    path: Option<&str>,
) -> Listing {
    let declared = plugin_layout::local_plugins(checkout);
    let remote = remote_plugins(checkout);
    let market = [".claude-plugin", ".agents/plugins"].iter().any(|folder| {
        confined(checkout, folder).is_some_and(|dir| dir.join("marketplace.json").is_file())
    });
    let mut plugins: Vec<(LocalPlugin, Vec<CheckoutSkill>)> = all_plugins(checkout)
        .into_iter()
        .map(|plugin| (plugin, Vec::new()))
        .collect();
    for skill in git_sources::skills_in(checkout, path) {
        if let Some(at) = owner_of(&plugins, &skill)
            && !plugins[at].1.iter().any(|known| known.name == skill.name)
        {
            plugins[at].1.push(skill);
        }
    }
    let servers = plugin_servers::servers(home, checkout, source);
    let agents = agents_in(checkout, source);
    let mut listing = Listing {
        remote,
        market,
        ..Listing::default()
    };
    for (plugin, skills) in plugins {
        let name = plugin_name(&plugin, source);
        let known = |known: &Plugin| known.name == name;
        let first = !listing.plugins.iter().any(known);
        let skills = skills.into_iter().map(|skill| Skill {
            description: git_sources::read_skill_md(&skill.dir)
                .as_deref()
                .and_then(git_sources::description_of),
            name: skill.name,
            dir: skill.dir,
        });
        let own = agents
            .iter()
            .filter(|agent| agent.plugin == name && agent.dir == plugin.dir);
        let found = Plugin {
            loose: plugin.dir.is_empty() && !declared.iter().any(|known| known.dir.is_empty()),
            skills: skills.collect(),
            // Two folders can be one plugin; its servers are told once.
            servers: if first {
                let own = servers.iter().filter(|server| server.plugin == name);
                own.cloned().collect()
            } else {
                Vec::new()
            },
            agents: own
                .map(|agent| (agent.name.clone(), agent.description.clone()))
                .collect(),
            others: others(checkout, &plugin.dir),
            description: plugin.about.description,
            by: plugin.about.by,
            homepage: plugin.about.homepage,
            dir: plugin.dir,
            name,
        };
        let holds = !found.skills.is_empty()
            || !found.servers.is_empty()
            || !found.agents.is_empty()
            || (found.others > 0 && !found.loose);
        if holds {
            listing.plugins.push(found);
        }
    }
    listing
}

/// The plugin that a skill is part of: one that names it, or else the deepest
/// one whose folder it is in.
fn owner_of(plugins: &[(LocalPlugin, Vec<CheckoutSkill>)], skill: &CheckoutSkill) -> Option<usize> {
    let folder = skill.folder.trim_matches('.').trim_matches('/');
    let folder = if skill.folder.starts_with('.') && skill.folder != "." {
        skill.folder.as_str()
    } else {
        folder
    };
    let path = plugin_layout::join(folder, &skill.name);
    let under = |dir: &str| {
        dir.is_empty()
            || path
                .strip_prefix(dir)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let names = |plugin: &LocalPlugin| {
        let named = plugin.skills.iter();
        named
            .filter(|named| !named.is_empty())
            .any(|named| under(named))
    };
    if let Some(at) = plugins.iter().position(|(plugin, _)| names(plugin)) {
        return Some(at);
    }
    // One that names its skills at the top level has no others. What nothing
    // names there belongs to the repository, which is the last of the list.
    let holding = plugins.iter().enumerate().filter(|(_, (plugin, _))| {
        under(&plugin.dir) && !(plugin.dir.is_empty() && !plugin.skills.is_empty())
    });
    holding
        .max_by(|(a, (one, _)), (b, (two, _))| {
            // The deepest, and of two that are the same folder the first.
            one.dir.len().cmp(&two.dir.len()).then(b.cmp(a))
        })
        .map(|(at, _)| at)
}
