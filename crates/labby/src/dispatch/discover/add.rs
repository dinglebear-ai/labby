//! Turn what Discover found into an upstream or a part of a skill source.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::chat_library::agents_in;
use crate::config::skill_sources::GitSkillSourceConfig;
use crate::discover::repos::{Plugin, Repo};
use crate::discover::run::{Filled, Misfit, Run};
use crate::discover::{Added, Have, Kind, Need, Part, registry};
use crate::dispatch::error::ToolError;
use crate::dispatch::skill_sources::{Picked, pick};
use crate::plugin_layout::confined;
use crate::plugin_servers::{self, upstream_name};
use crate::skills::git_sources::{live_files, repository};

use super::dispatch::{Found, find, is_public, not_found, sdk};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AddParams {
    id: String,
    /// Left out, something new starts off and the rest stays as it is.
    #[serde(default)]
    on: Option<bool>,
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    parts: Option<Vec<String>>,
    #[serde(default)]
    secret_values: BTreeMap<String, String>,
}

/// One thing that is in Labby now.
#[derive(Debug, Serialize)]
struct Done {
    /// The part of a plugin; empty for a whole server or skill.
    part: String,
    kind: Kind,
    #[serde(flatten)]
    added: Added,
}

/// One part that could not be added, while others were.
#[derive(Debug, Serialize)]
struct Failed {
    part: String,
    kind: Kind,
    why: String,
}

#[derive(Debug, Default, Serialize)]
pub(super) struct Outcome {
    added: Vec<Done>,
    failed: Vec<Failed>,
}

type Values = BTreeMap<String, String>;

pub(super) fn new_source(
    name: &str,
    url: &str,
    git_ref: Option<&str>,
    root: &str,
) -> GitSkillSourceConfig {
    GitSkillSourceConfig {
        name: name.to_string(),
        url: url.to_string(),
        git_ref: git_ref.map(str::to_string),
        root: (!root.is_empty()).then(|| root.to_string()),
        path: None,
        interval_secs: None,
        expose_skills: None,
        expose_agents: None,
        disabled_skills: BTreeSet::new(),
        only_skills: Some(BTreeSet::new()),
    }
}

/// `wanted`, or that with a number, so that it is not in `taken`.
fn free_name(wanted: &str, taken: &[&str]) -> String {
    let mut name = wanted.to_string();
    let mut number = 2;
    while taken.contains(&name.as_str()) {
        name = format!("{wanted}-{number}");
        number += 1;
    }
    name
}

/// A name that a skill source may have.
fn source_name(text: &str, have: &Have) -> String {
    let mut name = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c.to_ascii_lowercase());
        } else if !name.is_empty() && !name.ends_with('-') {
            name.push('-');
        }
    }
    name.truncate(56);
    let name = name.trim_end_matches('-');
    let taken: Vec<&str> = have.sources.iter().map(|source| &*source.name).collect();
    free_name(if name.is_empty() { "source" } else { name }, &taken)
}

/// What the repository at `url` is called: its name, with its owner when the
/// name alone says little or is taken.
fn repository_name(url: &str, have: &Have) -> String {
    let whole = repository(url);
    let mut ends = whole.rsplit(['/', ':']);
    let name = ends.next().unwrap_or_default().to_string();
    let owner = ends.next().unwrap_or_default();
    let plain = matches!(
        &*name,
        "skills" | "agent-skills" | "plugins" | "claude-plugins"
    );
    let taken = have.sources.iter().any(|source| source.name == name);
    if (plain || taken) && !owner.is_empty() {
        source_name(&format!("{owner}-{name}"), have)
    } else {
        source_name(&name, have)
    }
}

/// Keep a repository in Stash only to look through. The same one at another
/// `git_ref` holds something else, so it is kept beside it.
pub(super) async fn keep(url: &str, git_ref: Option<&str>) -> Result<(), ToolError> {
    let have = Have::now().await;
    if have.whole(url, git_ref).is_some() {
        return Ok(());
    }
    let source = new_source(&repository_name(url, &have), url, git_ref, "");
    pick(source, Picked::default()).await.map(|_| ())
}

pub(super) async fn add(params: AddParams) -> Result<Outcome, ToolError> {
    let have = Have::now().await;
    let values = &params.secret_values;
    let id = params.id.trim();
    if params.parts.is_some() && !id.starts_with("plugin:") {
        return Err(wrong("parts", "only a plugin has parts"));
    }
    match find(id, &have).await? {
        Found::Server(entry) => {
            let usable = |run: &&Run| match &params.run {
                Some(wanted) => run.id == *wanted,
                None => run.refusal.is_none(),
            };
            let run = entry.runs.iter().find(usable);
            let run = run.ok_or_else(|| wrong("run", "that server has no such way to run"))?;
            only_known(values, run.needs.iter())?;
            let mut spec = serde_json::Map::new();
            spec.insert("name".into(), json!(registry::short_name(&entry.item.name)));
            spec.insert("display_name".into(), json!(short_title(&entry.item.title)));
            let added = match entry.item.added {
                Some(added) => switch_server(added, params.on, values).await?,
                None => add_server(run, spec, params.on.unwrap_or(false), values, &have).await?,
            };
            Ok(Outcome {
                added: vec![Done {
                    part: String::new(),
                    kind: Kind::Server,
                    added,
                }],
                failed: Vec::new(),
            })
        }
        Found::Skill { repo, name, .. } => {
            only_known(values, std::iter::empty())?;
            // It is one skill of a repository, whatever plugins are in there.
            let known = have.listed_skill(&repo.config.url, &name);
            let on = match (params.on, &known) {
                (None, Some(known)) => {
                    return Ok(Outcome {
                        added: vec![Done {
                            part: String::new(),
                            kind: Kind::Skill,
                            added: known.clone(),
                        }],
                        failed: Vec::new(),
                    });
                }
                (on, _) => on.unwrap_or(false),
            };
            let skills = BTreeSet::from([name]);
            let source = source_for(&repo, "", None, known.as_ref(), &skills, &have);
            let picked = Picked {
                skills,
                on,
                ..Picked::default()
            };
            let name = pick(source, picked).await?;
            Ok(Outcome {
                added: vec![Done {
                    part: String::new(),
                    kind: Kind::Skill,
                    added: Added { on, name },
                }],
                failed: Vec::new(),
            })
        }
        Found::Plugin {
            repo, plugin, part, ..
        } => {
            let all = repo.parts(&plugin, &have);
            let wanted: Option<Vec<String>> = match (&part, &params.parts) {
                (Some(part), _) => Some(vec![part.clone()]),
                (None, parts) => parts.clone(),
            };
            if let Some(unknown) = wanted
                .iter()
                .flatten()
                .find(|id| !all.iter().any(|part| part.id == **id))
            {
                return Err(wrong(
                    "parts",
                    format!("the plugin has no part `{unknown}`"),
                ));
            }
            let parts: Vec<Part> = all
                .into_iter()
                .filter(|part| wanted.as_ref().is_none_or(|ids| ids.contains(&part.id)))
                .collect();
            if parts.is_empty() {
                return Err(not_found());
            }
            add_parts(&repo, &plugin, parts, params.on, values, &have).await
        }
    }
}

fn wrong(param: &str, message: impl Into<String>) -> ToolError {
    ToolError::InvalidParam {
        message: message.into(),
        param: param.to_string(),
    }
}

/// Refuse a value that nothing asks for: it is a key that went astray.
fn only_known<'a>(
    values: &Values,
    needs: impl Iterator<Item = &'a Need> + Clone,
) -> Result<(), ToolError> {
    let unknown = values
        .keys()
        .find(|name| !needs.clone().any(|need| need.name == **name));
    match unknown {
        Some(name) => Err(wrong(
            "secret_values",
            format!("nothing here needs a value named `{name}`"),
        )),
        None => Ok(()),
    }
}

fn short_title(title: &str) -> String {
    title.trim().chars().take(60).collect()
}

async fn add_parts(
    repo: &Repo,
    plugin: &Plugin,
    parts: Vec<Part>,
    on: Option<bool>,
    values: &Values,
    have: &Have,
) -> Result<Outcome, ToolError> {
    let runs = parts.iter().filter_map(|part| part.run.as_ref());
    only_known(values, runs.flat_map(|run| &run.needs))?;
    let alone = parts.len() == 1;
    let mut outcome = Outcome::default();
    let (servers, files): (Vec<Part>, Vec<Part>) = parts
        .into_iter()
        .partition(|part| part.kind == Kind::Server);
    let known = files.iter().find_map(|part| part.added.clone());
    let mut new = Vec::new();
    for part in files {
        match &part.added {
            Some(added) if on.is_none() => outcome.added.push(Done {
                added: added.clone(),
                part: part.id,
                kind: part.kind,
            }),
            _ => new.push(part),
        }
    }
    let files = new;
    if !files.is_empty() {
        let of = |kind| files.iter().filter(move |part| part.kind == kind);
        let named = |kind| of(kind).map(|part| part.name.clone()).collect();
        let skills: BTreeSet<String> = named(Kind::Skill);
        let in_stash = have.sources.iter().any(|source| source.name == repo.name);
        let source = if in_stash {
            repo.config.clone()
        } else {
            let shown = repo.shows_alone(plugin, &files).await;
            let (dir, name) = if shown {
                (&*plugin.dir, Some(&*plugin.name))
            } else {
                ("", None)
            };
            source_for(repo, dir, name, known.as_ref(), &skills, have)
        };
        let on = on.unwrap_or(false);
        let picked = Picked {
            skills,
            agents: as_exposed(repo, plugin, &source, named(Kind::Agent)).await,
            on,
        };
        match pick(source, picked).await {
            Ok(name) => outcome.added.extend(files.into_iter().map(|part| Done {
                part: part.id,
                kind: part.kind,
                added: Added {
                    on,
                    name: name.clone(),
                },
            })),
            Err(error) if servers.is_empty() => return Err(error),
            Err(error) => outcome.failed.extend(files.into_iter().map(|part| Failed {
                part: part.id,
                kind: part.kind,
                why: error.user_message().to_string(),
            })),
        }
    }
    for part in servers {
        // Each add changes what names are free.
        let have = Have::now().await;
        match add_plugin_server(repo, plugin, &part, on, values, &have).await {
            Ok(added) => outcome.added.push(Done {
                part: part.id,
                kind: part.kind,
                added,
            }),
            Err(error) if alone => return Err(error),
            Err(error) => outcome.failed.push(Failed {
                part: part.id,
                kind: part.kind,
                why: error.user_message().to_string(),
            }),
        }
    }
    Ok(outcome)
}

/// How `source` exposes the subagents `names` of `plugin`: with the name the
/// plugin goes by there, which a folder of its own or the name of the source can
/// change, or alone when a source with a folder holds no other plugin's.
async fn as_exposed(
    repo: &Repo,
    plugin: &Plugin,
    source: &GitSkillSourceConfig,
    names: BTreeSet<String>,
) -> BTreeSet<String> {
    let whole = |names: BTreeSet<String>| -> BTreeSet<String> {
        let names = names.into_iter();
        names
            .map(|name| format!("{}:{name}", plugin.name))
            .collect()
    };
    if names.is_empty() {
        return names;
    }
    let root = source.root.as_deref().unwrap_or_default();
    let root = root.trim_matches('/').to_string();
    let start = repo.config.root.as_deref().unwrap_or_default();
    let dir = crate::plugin_layout::join(start, &plugin.dir);
    let dir = dir.trim_matches('/').to_string();
    let (checkout, start) = (repo.checkout.clone(), start.trim_matches('/').to_string());
    let source = source.clone();
    let wanted = names.clone();
    let read = tokio::task::spawn_blocking(move || {
        let within = |one: &str, other: &str| {
            let rest = one.strip_prefix(other)?;
            (other.is_empty() || rest.is_empty() || rest.starts_with('/'))
                .then(|| rest.trim_matches('/').to_string())
        };
        // A new source has no files yet; they are in the repository at hand.
        let files = live_files(&source).or_else(|| confined(&checkout, &within(&root, &start)?))?;
        let dir = within(&dir, &root)?;
        let all = agents_in(&files, &source.name);
        let own = all.iter().find(|agent| agent.dir == dir)?.plugin.clone();
        let alone = !root.is_empty() && all.iter().all(|agent| agent.plugin == own);
        let named = wanted
            .into_iter()
            .map(|name| if alone { name } else { format!("{own}:{name}") });
        Some(named.collect())
    });
    let read: Option<BTreeSet<String>> = read.await.ok().flatten();
    read.unwrap_or_else(|| whole(names))
}

/// The source to take the folder `dir` of a repository from: one that has it, or
/// a new one.
fn source_for(
    repo: &Repo,
    dir: &str,
    plugin: Option<&str>,
    known: Option<&Added>,
    skills: &BTreeSet<String>,
    have: &Have,
) -> GitSkillSourceConfig {
    // One that looks only in a folder of its own may never see them.
    let finds =
        |source: &&GitSkillSourceConfig| skills.iter().all(|skill| have.finds(source, skill));
    let added = |source: &&GitSkillSourceConfig| known.is_some_and(|it| it.name == source.name);
    if let Some(source) = have.sources.iter().filter(finds).find(added) {
        return source.clone();
    }
    let url = &repo.config.url;
    let root = repo.config.root.as_deref().unwrap_or_default();
    let root = crate::plugin_layout::join(root, dir);
    let root = root.trim_matches('/');
    let same_ref = |source: &&GitSkillSourceConfig| source.git_ref == repo.config.git_ref;
    if let Some(known) = have
        .sources_of(url, Some(root))
        .filter(finds)
        .find(same_ref)
    {
        return known.clone();
    }
    let name = match plugin {
        Some(plugin) => source_name(plugin, have),
        None => repository_name(url, have),
    };
    new_source(&name, url, repo.config.git_ref.as_deref(), root)
}

async fn add_plugin_server(
    repo: &Repo,
    plugin: &Plugin,
    part: &Part,
    on: Option<bool>,
    values: &Values,
    have: &Have,
) -> Result<Added, ToolError> {
    let server = plugin
        .servers
        .iter()
        .find(|server| server.name == part.name);
    let (Some(server), Some(run)) = (server, &part.run) else {
        return Err(not_found());
    };
    // Values for the other servers of the plugin came along.
    let mut values = values.clone();
    values.retain(|name, _| run.needs.iter().any(|need| need.name == *name));
    if let Some(added) = &part.added {
        return switch_server(added.clone(), on, &values).await;
    }
    // Before its files are copied: nothing is kept for a server that is refused.
    fill(run, &values)?;
    let home = labby_runtime::lab_home();
    let (checkout, source) = (repo.checkout.clone(), repo.name.clone());
    let (plugin, name) = (plugin.name.clone(), server.name.clone());
    let files = server.files.clone();
    tokio::task::spawn_blocking(move || {
        plugin_servers::keep_server(&home, &checkout, &source, &plugin, &name, files.as_deref())
    })
    .await
    .map_err(|_| sdk("internal_error", "copying its files was stopped"))?
    .map_err(|_| sdk("internal_error", "its files could not be copied"))?;
    let mut spec = serde_json::Map::new();
    for key in ["name", "imported_from"] {
        spec.insert(key.into(), server.spec[key].clone());
    }
    add_server(run, spec, on.unwrap_or(false), &values, have).await
}

fn fill(run: &Run, values: &Values) -> Result<Filled, ToolError> {
    if let Some(refusal) = &run.refusal {
        return Err(sdk(
            "not_supported",
            format!("Labby cannot add it: {refusal}"),
        ));
    }
    run.fill(values).map_err(|misfit| match misfit {
        Misfit::Missing(name) => ToolError::MissingParam {
            message: format!("it needs a value for `{name}`"),
            param: format!("secret_values.{name}"),
        },
        Misfit::NotAChoice(name) => wrong(
            "secret_values",
            format!("`{name}` is none of the values it can have"),
        ),
        Misfit::Unknown(name) => wrong(
            "secret_values",
            format!("nothing here needs a value named `{name}`"),
        ),
    })
}

async fn add_server(
    run: &Run,
    mut spec: serde_json::Map<String, Value>,
    on: bool,
    values: &Values,
    have: &Have,
) -> Result<Added, ToolError> {
    let filled = fill(run, values)?;
    // A host that a person typed is theirs to choose, such as one at home. Any
    // other has to lead to a public place, whatever else was filled in.
    let url = filled.spec.get("url").and_then(Value::as_str);
    if let Some(url) = url
        && !run.host_is_typed(values)
        && !is_public(url).await
    {
        return Err(sdk(
            "ssrf_blocked",
            "its address cannot be found, or does not lead to a public place on the web",
        ));
    }
    let wanted = upstream_name(spec["name"].as_str().unwrap_or("server"));
    let taken: Vec<&str> = have.upstreams.iter().map(|known| &*known.name).collect();
    let name = free_name(&wanted, &taken);
    spec.insert("name".into(), json!(name));
    spec.insert("enabled".into(), json!(on));
    spec.extend(filled.spec);
    let mut params = json!({"spec": spec});
    if let Some(bearer) = filled.bearer {
        params["bearer_token_value"] = json!(bearer);
    }
    if !filled.secret_env.is_empty() {
        params["secret_env_values"] = json!(filled.secret_env);
    }
    if !filled.secret_headers.is_empty() {
        params["secret_header_values"] = json!(filled.secret_headers);
    }
    crate::dispatch::gateway::dispatch("gateway.add", params).await?;
    Ok(Added { on, name })
}

/// Turn a server on or off that is in Labby already.
/// Without `on` it stays as it is.
async fn switch_server(
    added: Added,
    on: Option<bool>,
    values: &Values,
) -> Result<Added, ToolError> {
    let on = on.unwrap_or(added.on);
    if !values.is_empty() {
        return Err(ToolError::Conflict {
            message: format!(
                "`{}` is in Labby already; change its keys with gateway.update",
                added.name
            ),
            existing_id: added.name,
        });
    }
    if added.on != on {
        let params = json!({"name": added.name, "patch": {"enabled": on}});
        crate::dispatch::gateway::dispatch("gateway.update", params).await?;
    }
    Ok(Added { on, ..added })
}

#[cfg(test)]
#[path = "add_tests.rs"]
mod tests;
