use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::discover::merge::{Query, merge, rank};
use crate::discover::repos::{self, Listing, MARKETS, Plugin, Repo, State};
use crate::discover::{
    CLAUDE, CODEX, Have, Item, Kind, LeftOut, Part, REGISTRY, Run, SKILLS_SH, STASH, Text, github,
    plain, registry, safety, skills_sh,
};
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{action_schema, help_payload, require_str, to_json};

use super::add;
use super::catalog::ACTIONS;

const DEFAULT_LIMIT: usize = 60;
const MAX_LIMIT: usize = 300;
const MAX_QUERY: usize = 200;
/// Items of each kind on the first page.
const HOME_ITEMS: usize = 12;
/// What people who build things look for, to have popular skills to show:
/// skills.sh has no open list of these.
const TOPICS: [&str; 5] = ["design", "react", "review", "testing", "writing"];
/// Longest a sign-in page is looked for.
const LOOK_FOR_SIGN_IN: std::time::Duration = std::time::Duration::from_secs(6);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SearchParams {
    #[serde(default)]
    query: String,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    kind: Option<Kind>,
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RepoParams {
    url: String,
    #[serde(default, rename = "ref")]
    git_ref: Option<String>,
}

/// How one place answered.
#[derive(Debug, Clone, Serialize)]
struct Answered {
    source: String,
    /// `ready`, `loading` (fetched for the first time; ask again), or `failed`.
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Answered {
    fn new(source: &str, state: &State) -> Self {
        let (state, error) = match state {
            State::Ready => ("ready", None),
            State::Loading => ("loading", None),
            State::Failed(why) => ("failed", Some(why.clone())),
        };
        Self {
            source: source.to_string(),
            state,
            error,
        }
    }
}

#[derive(Debug, Serialize)]
struct Results {
    items: Vec<Item>,
    total: usize,
    sources: Vec<Answered>,
    /// Servers that are not shown because of where they lead.
    left_out: Vec<LeftOut>,
}

#[derive(Debug, Serialize)]
struct Home {
    /// What goes with the servers that are configured.
    for_you: Vec<Item>,
    servers: Vec<Item>,
    skills: Vec<Item>,
    plugins: Vec<Item>,
    sources: Vec<Answered>,
}

#[derive(Debug, Serialize)]
struct Source {
    id: String,
    name: String,
    /// `registry`, `skills`, `marketplace` or `repository`.
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// Whether it is in Stash, so that it can be taken out.
    in_stash: bool,
    #[serde(flatten)]
    holds: Holds,
    #[serde(flatten)]
    answered: Answered,
}

/// What a repository holds.
#[derive(Debug, Clone, Default, Serialize)]
struct Holds {
    plugins: usize,
    servers: usize,
    skills: usize,
    agents: usize,
}

impl Holds {
    fn of(listing: &Listing) -> Self {
        let sum = |count: fn(&Plugin) -> usize| listing.plugins.iter().map(count).sum();
        Self {
            plugins: listing.remote.len()
                + listing
                    .plugins
                    .iter()
                    .filter(|plugin| !plugin.loose)
                    .count(),
            servers: sum(|plugin| plugin.servers.len()),
            skills: sum(|plugin| plugin.skills.len()),
            agents: sum(|plugin| plugin.agents.len()),
        }
    }
}

#[derive(Debug, Serialize)]
struct Sources {
    sources: Vec<Source>,
}

#[derive(Debug, Serialize)]
struct Peek {
    name: String,
    url: String,
    kind: &'static str,
    #[serde(flatten)]
    holds: Holds,
    /// The source that has it already.
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
}

#[derive(Debug, Serialize)]
struct Detail {
    #[serde(flatten)]
    item: Item,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    runs: Vec<Run>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<Text>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    contents: Vec<Part>,
}

pub(super) fn parse<T: serde::de::DeserializeOwned>(params: Value) -> Result<T, ToolError> {
    let params = if params.is_null() {
        Value::Object(serde_json::Map::new())
    } else {
        params
    };
    // An error of serde can quote a value, and a value can be a key.
    serde_json::from_value(params).map_err(|error| ToolError::InvalidParam {
        message: format!(
            "invalid discover params ({:?} error); see the action's schema",
            error.classify()
        ),
        param: "params".to_string(),
    })
}

pub(super) fn sdk(kind: &str, message: impl Into<String>) -> ToolError {
    ToolError::Sdk {
        sdk_kind: kind.to_string(),
        message: message.into(),
    }
}

pub(super) fn not_found() -> ToolError {
    sdk("not_found", "nothing in Discover has that id")
}

fn unreachable_source(why: &str) -> ToolError {
    sdk("upstream_error", format!("could not look there: {why}"))
}

/// One thing, found again by its id.
pub(super) enum Found {
    Server(Box<registry::Entry>),
    /// A skill of a repository that no marketplace names.
    Skill {
        repo: Repo,
        plugin: Box<Plugin>,
        name: String,
    },
    Plugin {
        repo: Repo,
        plugin: Box<Plugin>,
        item: Box<Item>,
        /// The only part it is about, when it is about one.
        part: Option<String>,
    },
}

/// Find the item `id` again, fetching the repository it is in.
pub(super) async fn find(id: &str, have: &Have) -> Result<Found, ToolError> {
    let (kind, rest) = id.split_once(':').ok_or_else(not_found)?;
    match kind {
        "server" => {
            let entry = registry::read(rest)
                .await
                .map_err(|why| unreachable_source(&why))?;
            let mut entry = entry.ok_or_else(not_found)?;
            entry.item.added = have.server(&entry.item.keys, None);
            Ok(Found::Server(Box::new(entry)))
        }
        "skill" => {
            let (repo, name) = rest.rsplit_once('/').ok_or_else(not_found)?;
            let url = format!("https://github.com/{repo}.git");
            if github(&url).as_deref() != Some(repo) || !skills_sh::is_skill_name(name) {
                return Err(not_found());
            }
            let repo = repos::look(SKILLS_SH, &url, None, "")
                .await
                .map_err(|why| unreachable_source(&why))?;
            let listing = repo.listing().await;
            let holds = |plugin: &&Plugin| plugin.skills.iter().any(|skill| skill.name == name);
            let plugin = listing.plugins.iter().find(holds).ok_or_else(not_found)?;
            Ok(Found::Skill {
                plugin: Box::new(plugin.clone()),
                repo,
                name: name.to_string(),
            })
        }
        "plugin" => {
            let (source, rest) = rest.split_once('/').ok_or_else(not_found)?;
            let (name, part) = match rest.split_once('#') {
                Some((name, part)) => (name, Some(part.to_string())),
                None => (rest, None),
            };
            let repo = repos::place(source).await.ok_or_else(not_found)?;
            let repo = repo.map_err(|state| match state {
                State::Failed(why) => unreachable_source(&why),
                _ => sdk("unavailable", "Labby is still fetching it; try again soon"),
            })?;
            let listing = repo.listing().await;
            let local = listing.plugins.iter().find(|plugin| plugin.name == name);
            let (repo, plugin) = match local {
                Some(plugin) => (repo, plugin.clone()),
                None => {
                    let listed = listing.remote.iter().find(|plugin| plugin.name == name);
                    let listed = listed.ok_or_else(not_found)?;
                    let repo = repos::look_remote(source, listed)
                        .await
                        .map_err(|why| unreachable_source(&why))?;
                    let inside = repo.listing().await;
                    let main = repos::main_plugin(&inside).cloned();
                    let main = main.ok_or_else(|| {
                        sdk(
                            "not_found",
                            "its repository holds nothing that Labby can use",
                        )
                    })?;
                    (repo, main)
                }
            };
            let wanted = format!("plugin:{source}/{name}");
            let items = match listing.remote.iter().find(|known| known.name == name) {
                Some(listed) if local.is_none() => repo.plugin_items(&plugin, Some(listed), have),
                _ => repo.plugin_items(&plugin, None, have),
            };
            let item = match &part {
                // The whole plugin says who made it, whatever it is shown as.
                Some(part) => items
                    .iter()
                    .find(|item| item.id == format!("{wanted}#{part}"))
                    .or_else(|| items.first()),
                None => items.first(),
            };
            let item = item.cloned().ok_or_else(not_found)?;
            Ok(Found::Plugin {
                repo,
                plugin: Box::new(plugin),
                item: Box::new(item),
                part,
            })
        }
        _ => Err(not_found()),
    }
}

/// Note which of `runs` has a sign-in page.
async fn look_for_sign_in(runs: &mut [Run]) {
    if crate::discover::web::offline() {
        return;
    }
    let Some(manager) = labby_gateway::gateway::current_gateway_manager() else {
        return;
    };
    let looks = runs.iter_mut().map(|run| {
        let manager = &manager;
        async move {
            let Some(url) = run.url.as_deref().filter(|url| !url.contains("${")) else {
                return;
            };
            if !is_public(url).await {
                return;
            }
            let look = labby_gateway::gateway::oauth::probe(manager, url);
            run.sign_in = match tokio::time::timeout(LOOK_FOR_SIGN_IN, look).await {
                Ok(Ok(found)) => Some(found.oauth_discovered),
                // There is a page, but this Labby isn't set up to use it. Who
                // tries to sign in is told what is missing.
                Ok(Err(error)) if error.kind() == "not_configured" => Some(true),
                _ => None,
            };
        }
    });
    futures::future::join_all(looks).await;
}

/// Whether the name in `url` leads to a public address right now.
pub(super) async fn is_public(url: &str) -> bool {
    let Ok(mut bare) = url::Url::parse(url) else {
        return false;
    };
    // The guard takes an address without these, and they lead nowhere else.
    bare.set_query(None);
    bare.set_fragment(None);
    safety::refusal(url).is_none()
        && labby_gateway::security::ssrf::validate_external_https_url(bare.as_str())
            .await
            .is_ok()
}

async fn read(id: &str) -> Result<Detail, ToolError> {
    let have = Have::now().await;
    let mut detail = match find(id, &have).await? {
        Found::Server(entry) => Detail {
            item: entry.item,
            runs: entry.runs,
            text: None,
            contents: Vec::new(),
        },
        Found::Skill { repo, plugin, name } => {
            let part = format!("skill/{name}");
            let parts = repo.parts(&plugin, &have);
            let part = parts.into_iter().find(|known| known.id == part);
            let part = part.ok_or_else(not_found)?;
            let mut item = Item::new(id.to_string(), Kind::Skill, &name, SKILLS_SH, &name);
            item.link = github(&repo.config.url).map(|repo| format!("https://github.com/{repo}"));
            let owner = id
                .strip_prefix("skill:")
                .and_then(|rest| rest.split('/').next());
            item.by = owner.map(str::to_string);
            item.description = part.description;
            item.added = have.listed_skill(&repo.config.url, &name);
            Detail {
                item,
                runs: Vec::new(),
                text: text(&plugin, &name).await,
                contents: Vec::new(),
            }
        }
        Found::Plugin {
            repo,
            plugin,
            item,
            part,
        } => {
            let mut item = *item;
            let parts = repo.parts(&plugin, &have);
            let only = match &part {
                Some(part) => Some(
                    parts
                        .iter()
                        .find(|known| known.id == *part)
                        .ok_or_else(not_found)?,
                ),
                None if item.kind != Kind::Plugin => parts.first(),
                None => None,
            };
            let Some(only) = only.cloned() else {
                return to_signed(Detail {
                    item,
                    runs: Vec::new(),
                    text: None,
                    contents: parts,
                })
                .await;
            };
            if part.is_some() {
                id.clone_into(&mut item.id);
                item.kind = only.kind;
                item.title.clone_from(&only.name);
                item.name.clone_from(&only.name);
                item.parts = None;
                item.added.clone_from(&only.added);
                item.description = only.description.clone().or(item.description);
            }
            let text = match only.kind {
                Kind::Skill => text(&plugin, &only.name).await,
                _ => None,
            };
            Detail {
                item,
                runs: only.run.into_iter().collect(),
                text,
                contents: Vec::new(),
            }
        }
    };
    look_for_sign_in(&mut detail.runs).await;
    Ok(detail)
}

async fn to_signed(mut detail: Detail) -> Result<Detail, ToolError> {
    let servers = detail
        .contents
        .iter_mut()
        .filter_map(|part| part.run.as_mut());
    let looks = servers.map(|run| async move { look_for_sign_in(std::slice::from_mut(run)).await });
    futures::future::join_all(looks).await;
    Ok(detail)
}

async fn text(plugin: &Plugin, name: &str) -> Option<Text> {
    let skill = plugin
        .skills
        .iter()
        .find(|skill| skill.name == name)?
        .clone();
    tokio::task::spawn_blocking(move || repos::text_of(&skill))
        .await
        .ok()?
}

/// Everything found in the places that are repositories.
async fn in_repos(only: Option<&str>, have: &Have) -> (Vec<Item>, Vec<Answered>) {
    let markets = MARKETS
        .iter()
        .filter(|market| only.is_none_or(|only| only == market.id));
    let markets = markets.map(|market| async move { (market.id, repos::market(market).await) });
    let (mut items, mut answered) = (Vec::new(), Vec::new());
    for (id, repo) in futures::future::join_all(markets).await {
        match repo {
            Ok(repo) => {
                items.extend(repo.items(have).await);
                answered.push(Answered::new(id, &State::Ready));
            }
            Err(state) => answered.push(Answered::new(id, &state)),
        }
    }
    for repo in repos::in_stash() {
        if only.is_none_or(|only| only == repo.source) {
            items.extend(repo.items(have).await);
            answered.push(Answered::new(&repo.source, &State::Ready));
        }
    }
    if let Some(only) = only.filter(|only| only.starts_with(STASH) && answered.is_empty()) {
        answered.push(Answered::new(only, &State::Loading));
    }
    (items, answered)
}

fn state_of<T>(answer: &Result<T, String>) -> State {
    match answer {
        Ok(_) => State::Ready,
        Err(why) => State::Failed(why.clone()),
    }
}

async fn search(params: SearchParams) -> Result<Results, ToolError> {
    let text = params.query.trim();
    if text.chars().count() > MAX_QUERY {
        return Err(ToolError::InvalidParam {
            message: format!("`query` is longer than {MAX_QUERY} characters"),
            param: "query".to_string(),
        });
    }
    let only = params.source.as_deref().map(str::trim);
    if let Some(only) = only
        && ![REGISTRY, SKILLS_SH, CLAUDE, CODEX].contains(&only)
        && !only.starts_with(STASH)
    {
        return Err(ToolError::InvalidParam {
            message: "`source` is not a place that `discover.sources` lists".to_string(),
            param: "source".to_string(),
        });
    }
    let query = Query::new(text);
    let wants = |source: &str, kind: Kind| {
        !query.is_empty()
            && only.is_none_or(|only| only == source)
            && params.kind.is_none_or(|wanted| wanted == kind)
    };
    let have = Have::now().await;
    let servers = async {
        if wants(REGISTRY, Kind::Server) {
            Some(registry::search(text).await)
        } else {
            None
        }
    };
    let skills = async {
        if wants(SKILLS_SH, Kind::Skill) {
            Some(skills_sh::search(text, 100).await)
        } else {
            None
        }
    };
    let repos = async {
        match only {
            Some(REGISTRY | SKILLS_SH) => (Vec::new(), Vec::new()),
            _ => in_repos(only, &have).await,
        }
    };
    let (servers, skills, (repos, rest)) = futures::join!(servers, skills, repos);
    let (mut items, mut sources, mut left_out) = (Vec::new(), Vec::new(), Vec::new());
    if let Some(answer) = servers {
        sources.push(Answered::new(REGISTRY, &state_of(&answer)));
        if let Ok((entries, left)) = answer {
            left_out = left;
            items.extend(entries.into_iter().map(|entry| {
                let mut item = entry.item;
                item.added = have.server(&item.keys, None);
                item
            }));
        }
    }
    if let Some(answer) = skills {
        sources.push(Answered::new(SKILLS_SH, &state_of(&answer)));
        items.extend(with_added(answer.unwrap_or_default(), &have));
    }
    sources.extend(rest);
    items.extend(repos);
    let browsing = only.is_some_and(|only| only.starts_with(STASH));
    items.retain(|item| match params.kind {
        Some(kind) => item.kind == kind,
        // Subagents are parts of a plugin but for a repository's own.
        None => browsing || item.kind != Kind::Agent,
    });
    let mut items = merge(items);
    if !query.is_empty() {
        items = rank(items, &query);
    }
    let total = items.len();
    items.truncate(params.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT));
    Ok(Results {
        items,
        total,
        sources,
        left_out,
    })
}

/// Note which skills of skills.sh are in Stash.
fn with_added(mut items: Vec<Item>, have: &Have) -> Vec<Item> {
    for item in &mut items {
        if let Some(link) = &item.link {
            item.added = have.listed_skill(link, &item.title);
        }
    }
    items
}

async fn home() -> Home {
    let have = Have::now().await;
    // The services someone uses, by the names they gave them.
    let used: BTreeSet<String> = have
        .upstreams
        .iter()
        .flat_map(|upstream| upstream.name.split(|c: char| !c.is_ascii_alphanumeric()))
        .filter(|word| word.len() > 3 && !matches!(*word, "server" | "labby" | "local"))
        .map(str::to_ascii_lowercase)
        .collect();
    let topics = TOPICS.map(|topic| skills_sh::search(topic, 20));
    let ours: Vec<_> = used.iter().take(12).collect();
    let ours = ours.into_iter().map(|name| skills_sh::search(name, 5));
    let (popular, ours, (repos, mut sources)) = futures::join!(
        futures::future::join_all(topics),
        futures::future::join_all(ours),
        in_repos(None, &have)
    );
    if let Some(first) = popular.first() {
        sources.insert(0, Answered::new(SKILLS_SH, &state_of(first)));
    }
    let popular = popular.into_iter().flatten().flatten().collect();
    let ours: Vec<Item> = ours.into_iter().flatten().flatten().collect();
    // A repository of one's own is browsed on its own page.
    let public = repos.into_iter().filter(|item| {
        item.found_in
            .iter()
            .any(|place| !place.source.starts_with(STASH))
    });
    let skills = with_added([ours, popular].concat(), &have);
    let mut items = merge(skills.into_iter().chain(public));
    items.sort_by_key(|item| std::cmp::Reverse(item.installs.unwrap_or_default()));
    let goes_with = |item: &Item| {
        let named = item.title.to_ascii_lowercase();
        let mut named = named.split(|c: char| !c.is_ascii_alphanumeric());
        // Anyone can publish a skill for a service; hardly used ones stay out.
        let known = item.kind != Kind::Skill || item.installs.unwrap_or_default() >= 1000;
        known && named.any(|word| used.contains(word))
    };
    let fresh = |item: &&Item| item.added.is_none();
    let mut for_you: Vec<Item> = Vec::new();
    // One of each service, so that no service fills the row.
    let mut shown = BTreeSet::new();
    let mut fitting: Vec<&Item> = items
        .iter()
        .filter(fresh)
        .filter(|it| goes_with(it))
        .collect();
    fitting.sort_by_key(|item| !item.official);
    for item in fitting {
        let title = item.title.to_ascii_lowercase();
        let service = used.iter().find(|name| title.contains(name.as_str()));
        if for_you.len() < 6 && shown.insert(service.cloned().unwrap_or(title)) {
            for_you.push(item.clone());
        }
    }
    let of = |kind: Kind| -> Vec<Item> {
        let rest = items.iter().filter(|item| item.kind == kind);
        let rest = rest.filter(|item| !for_you.iter().any(|known| known.id == item.id));
        // What both marketplaces have is what most people use.
        let mut rest: Vec<&Item> = rest.collect();
        if kind != Kind::Skill {
            // The owners of the marketplaces put their examples there as well.
            let house = |item: &Item| {
                let by = item.by.as_deref().map(plain).unwrap_or_default();
                ["anthropic", "openai"]
                    .iter()
                    .any(|owner| by.starts_with(owner))
            };
            rest.sort_by_key(|item| (house(item), std::cmp::Reverse(item.found_in.len())));
        }
        rest.into_iter().take(HOME_ITEMS).cloned().collect()
    };
    Home {
        servers: of(Kind::Server),
        skills: of(Kind::Skill),
        plugins: of(Kind::Plugin),
        for_you,
        sources,
    }
}

async fn sources() -> Sources {
    let place = |id: &str, name: &str, kind, url: &str| Source {
        id: id.to_string(),
        name: name.to_string(),
        kind,
        url: Some(url.to_string()),
        in_stash: false,
        holds: Holds::default(),
        answered: Answered::new(id, &State::Ready),
    };
    let mut sources = vec![
        place(
            REGISTRY,
            "MCP Registry",
            "registry",
            "https://registry.modelcontextprotocol.io",
        ),
        place(SKILLS_SH, "skills.sh", "skills", "https://skills.sh"),
    ];
    let markets = MARKETS.iter().map(|market| async move {
        let (holds, state) = match repos::market(market).await {
            Ok(repo) => (Holds::of(&*repo.listing().await), State::Ready),
            Err(state) => (Holds::default(), state),
        };
        (market, holds, state)
    });
    for (market, holds, state) in futures::future::join_all(markets).await {
        let url = market.url.trim_end_matches(".git");
        let mut source = place(market.id, market.name, "marketplace", url);
        source.holds = holds;
        source.answered = Answered::new(market.id, &state);
        sources.push(source);
    }
    let ready: BTreeMap<String, Repo> = repos::in_stash()
        .into_iter()
        .map(|repo| (repo.name.clone(), repo))
        .collect();
    for config in crate::skills::git_sources::configured() {
        if config.root.is_some() {
            continue;
        }
        let id = format!("{STASH}{}", config.name);
        let url = crate::skills::git_sources::redact(&config.url);
        let mut source = place(&id, &config.name, "repository", &url);
        source.in_stash = true;
        match ready.get(&config.name) {
            Some(repo) => {
                let listing = repo.listing().await;
                source.holds = Holds::of(&listing);
                source.kind = kind_of(&listing);
            }
            None => source.answered = Answered::new(&id, &State::Loading),
        }
        sources.push(source);
    }
    Sources { sources }
}

fn kind_of(listing: &Listing) -> &'static str {
    if listing.market {
        "marketplace"
    } else {
        "repository"
    }
}

/// The address of a repository as someone types it.
fn address(text: &str) -> String {
    let text = text.trim().trim_end_matches('/');
    let short = format!("https://github.com/{text}");
    if !text.contains(':') && text.matches('/').count() == 1 && github(&short).is_some() {
        return format!("{short}.git");
    }
    match github(text) {
        // A page inside the repository leads to the repository.
        Some(repo) if text.starts_with("https://") => format!("https://github.com/{repo}.git"),
        _ => text.to_string(),
    }
}

fn check(url: &str, git_ref: Option<&str>) -> Result<(), ToolError> {
    let wrong = || ToolError::InvalidParam {
        message: "that is not the address of a git repository".to_string(),
        param: "url".to_string(),
    };
    // A folder on this machine can be a source, but only from the configuration.
    let remote = url.starts_with("https://")
        || url.starts_with("ssh://")
        || url.starts_with("git@") && url.contains(':');
    if !remote {
        return Err(wrong());
    }
    let mut source = add::new_source("check", url, git_ref, "");
    source.only_skills = None;
    crate::config::skill_sources::SkillsPreferences {
        sources: vec![source],
    }
    .validate()
    .map_err(|_| wrong())
}

async fn peek(params: RepoParams) -> Result<Peek, ToolError> {
    let url = address(&params.url);
    let git_ref = params.git_ref.as_deref().map(str::trim);
    let git_ref = git_ref.filter(|git_ref| !git_ref.is_empty());
    check(&url, git_ref)?;
    let repo = repos::look("peek", &url, git_ref, "")
        .await
        .map_err(|why| sdk("upstream_error", format!("could not open it: {why}")))?;
    let listing = repo.listing().await;
    let have = Have::now().await;
    let public = MARKETS
        .iter()
        .find(|market| git_ref.is_none() && github(market.url) == github(&url));
    let source = public.map(|market| market.id.to_string()).or_else(|| {
        have.whole(&url, git_ref)
            .map(|source| format!("{STASH}{}", source.name))
    });
    let end = url.rsplit(['/', ':']).next().unwrap_or(&url);
    Ok(Peek {
        name: end.trim_end_matches(".git").to_string(),
        url: crate::skills::git_sources::redact(&url),
        kind: kind_of(&listing),
        holds: Holds::of(&listing),
        source,
    })
}

async fn add_source(params: RepoParams) -> Result<Sources, ToolError> {
    let url = address(&params.url);
    let git_ref = params.git_ref.as_deref().map(str::trim);
    let git_ref = git_ref.filter(|git_ref| !git_ref.is_empty());
    check(&url, git_ref)?;
    add::keep(&url, git_ref).await?;
    Ok(sources().await)
}

/// [`dispatch`] for MCP callers, which are agents: a skill in Stash that is
/// turned off does not exist for them, so they can neither read it here nor turn
/// it back on.
pub async fn dispatch_for_agent(action: &str, mut params: Value) -> Result<Value, ToolError> {
    if matches!(action, "discover.read" | "discover.add") {
        // The action takes the id as it is checked here.
        let id = require_str(&params, "id")?.trim().to_string();
        params["id"] = id.as_str().into();
        let id = id.as_str();
        let have = Have::now().await;
        let found = find(id, &have).await?;
        let parts: Vec<Part> = match &found {
            Found::Server(_) => Vec::new(),
            Found::Skill { repo, plugin, name } => {
                let mut parts = repo.parts(plugin, &have);
                parts.retain(|part| part.kind == Kind::Skill && part.name == *name);
                parts
            }
            Found::Plugin {
                repo, plugin, part, ..
            } => {
                let mut parts = repo.parts(plugin, &have);
                parts.retain(|known| part.as_ref().is_none_or(|part| known.id == *part));
                if part.is_some() && parts.is_empty() {
                    return Err(not_found());
                }
                parts
            }
        };
        let off = |part: &Part| {
            part.kind == Kind::Skill && part.added.as_ref().is_some_and(|added| !added.on)
        };
        if parts.iter().any(off) {
            return Err(sdk(
                "not_found",
                "it has a skill that is turned off in Stash; an operator can turn it on",
            ));
        }
    }
    let mut result = dispatch(action, params).await?;
    hide_what_is_off(&mut result);
    Ok(result)
}

/// Drop the skills that are turned off from lists of items.
fn hide_what_is_off(result: &mut Value) {
    for key in ["items", "for_you", "skills"] {
        if let Some(items) = result.get_mut(key).and_then(Value::as_array_mut) {
            items.retain(|item| {
                item["kind"] != "skill" || item.pointer("/added/on") != Some(&Value::Bool(false))
            });
        }
    }
}

pub async fn dispatch(action: &str, params: Value) -> Result<Value, ToolError> {
    match action {
        "help" => Ok(help_payload("discover", ACTIONS)),
        "schema" => {
            let action = require_str(&params, "action")?;
            action_schema(ACTIONS, action)
        }
        "discover.home" => to_json(home().await),
        "discover.sources" => to_json(sources().await),
        "discover.search" => to_json(search(parse(params)?).await?),
        "discover.read" => to_json(read(require_str(&params, "id")?.trim()).await?),
        "discover.add" => to_json(add::add(parse(params)?).await?),
        "discover.peek" => to_json(peek(parse(params)?).await?),
        "discover.add_source" => to_json(add_source(parse(params)?).await?),
        unknown => Err(ToolError::UnknownAction {
            message: format!("unknown action `{unknown}` for service `discover`"),
            valid: ACTIONS
                .iter()
                .map(|action| action.name.to_string())
                .collect(),
            hint: None,
        }),
    }
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;
