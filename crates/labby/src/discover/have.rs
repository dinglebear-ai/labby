//! What is in Labby already, to say so on what Discover shows.

use std::collections::{BTreeMap, BTreeSet};

use labby_runtime::gateway_config::UpstreamConfig;

use super::Added;
use super::run::{address_key, package_key};
use crate::chat_library::picks;
use crate::config::skill_sources::GitSkillSourceConfig;
use crate::plugin_servers::{PluginServer, is_made_from};
use crate::skills::git_sources::{self, repository};

/// The upstreams and the skill sources at one moment.
#[derive(Debug, Clone, Default)]
pub(crate) struct Have {
    pub(crate) upstreams: Vec<UpstreamConfig>,
    pub(crate) sources: Vec<GitSkillSourceConfig>,
    /// The skills that each source with a `path` finds there, by its name.
    pub(crate) in_path: BTreeMap<String, BTreeSet<String>>,
}

fn key_of(upstream: &UpstreamConfig) -> Option<String> {
    match (&upstream.command, &upstream.url) {
        (Some(command), _) => {
            let args: Vec<&str> = upstream.args.iter().map(String::as_str).collect();
            package_key(command, &args)
        }
        (None, Some(url)) => address_key(url),
        (None, None) => None,
    }
}

impl Have {
    pub(crate) async fn now() -> Self {
        let upstreams = match labby_gateway::gateway::current_gateway_manager() {
            Some(manager) => manager.current_config().await.upstream,
            None => Vec::new(),
        };
        let sources = git_sources::configured();
        let limited = sources.iter().filter(|it| it.path.is_some());
        let limited: Vec<_> = limited.cloned().collect();
        let in_path = if limited.is_empty() {
            BTreeMap::new()
        } else {
            let read = tokio::task::spawn_blocking(move || {
                let found = limited.into_iter().filter_map(|source| {
                    let files = git_sources::live_files(&source)?;
                    let skills = git_sources::skills_in(&files, source.path.as_deref());
                    let names = skills.into_iter().map(|skill| skill.name).collect();
                    Some((source.name, names))
                });
                found.collect()
            });
            read.await.unwrap_or_default()
        };
        Self {
            upstreams,
            sources,
            in_path,
        }
    }

    /// Whether `source` looks where its skill `name` is.
    pub(crate) fn finds(&self, source: &GitSkillSourceConfig, name: &str) -> bool {
        source.path.is_none()
            || self
                .in_path
                .get(&source.name)
                .is_some_and(|names| names.contains(name))
    }

    /// The upstream that reaches or runs one of `keys`, or that was made from a
    /// plugin's server.
    pub(crate) fn server(
        &self,
        keys: &[String],
        made_from: Option<(&str, &PluginServer)>,
    ) -> Option<Added> {
        let same = |upstream: &&UpstreamConfig| {
            made_from.is_some_and(|(source, server)| is_made_from(upstream, source, server))
                || key_of(upstream).is_some_and(|key| keys.contains(&key))
        };
        self.upstreams.iter().find(same).map(|upstream| Added {
            on: upstream.enabled,
            name: upstream.name.clone(),
        })
    }

    /// The sources that use the folder `dir` of a repository.
    pub(crate) fn sources_of<'a>(
        &'a self,
        url: &str,
        dir: Option<&'a str>,
    ) -> impl Iterator<Item = &'a GitSkillSourceConfig> {
        let wanted = repository(url);
        self.sources.iter().filter(move |source| {
            let root = source.root.as_deref().unwrap_or_default().trim_matches('/');
            repository(&source.url) == wanted
                && (root.is_empty()
                    || dir.is_none_or(|dir| {
                        dir.strip_prefix(root)
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                    }))
        })
    }

    /// The source that keeps all of a repository, as it is at `git_ref`.
    pub(crate) fn whole(&self, url: &str, git_ref: Option<&str>) -> Option<&GitSkillSourceConfig> {
        self.sources_of(url, None)
            .find(|source| source.root.is_none() && source.git_ref.as_deref() == git_ref)
    }

    /// A skill of a repository as its default branch has it, which is what
    /// skills.sh lists. Another branch or a commit can hold another one.
    pub(crate) fn listed_skill(&self, url: &str, name: &str) -> Option<Added> {
        let plain = |source: &&GitSkillSourceConfig| {
            matches!(
                source.git_ref.as_deref(),
                None | Some("main" | "master" | "HEAD")
            )
        };
        let sources = self.sources.iter().filter(plain).cloned().collect();
        let have = Self {
            upstreams: Vec::new(),
            sources,
            in_path: self.in_path.clone(),
        };
        have.skill(url, None, name)
    }

    pub(crate) fn skill(&self, url: &str, dir: Option<&str>, name: &str) -> Option<Added> {
        let uses = |source: &&GitSkillSourceConfig| {
            let only = source.only_skills.as_ref();
            only.is_none_or(|only| only.contains(name)) && self.finds(source, name)
        };
        let source = self.sources_of(url, dir).find(uses)?;
        Some(Added {
            on: !source.disabled_skills.contains(name),
            name: source.name.clone(),
        })
    }

    /// A subagent of a plugin. One that says no name goes by that of its source.
    pub(crate) fn agent(
        &self,
        url: &str,
        dir: &str,
        plugin: Option<&str>,
        name: &str,
    ) -> Option<Added> {
        let given = |source: &&GitSkillSourceConfig| {
            let exposed = source.expose_agents.as_deref().unwrap_or_default();
            picks(exposed, plugin.unwrap_or(&source.name), name)
        };
        let source = self.sources_of(url, Some(dir)).find(given)?;
        Some(Added {
            on: true,
            name: source.name.clone(),
        })
    }

    /// Whether anything of the plugin in `root` of a repository is used.
    pub(crate) fn plugin(&self, url: &str, root: &str, name: Option<&str>) -> Option<Added> {
        let uses = |source: &&GitSkillSourceConfig| {
            let whole = source
                .only_skills
                .as_ref()
                .is_none_or(|only| !only.is_empty());
            let own = source.root.as_deref().unwrap_or_default().trim_matches('/') == root;
            own && whole && name.is_none_or(|name| source.name == name)
        };
        let source = self.sources_of(url, Some(root)).find(uses)?;
        let on = match &source.only_skills {
            Some(only) => only
                .iter()
                .any(|skill| !source.disabled_skills.contains(skill)),
            None => true,
        };
        Some(Added {
            on,
            name: source.name.clone(),
        })
    }
}
