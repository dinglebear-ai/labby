//! Find the folders of a git checkout that hold skills.
//!
//! A source with a configured `path` serves that one folder. Without one, every
//! place that skill repositories and plugin marketplaces commonly use is
//! checked, in this fixed order:
//!
//! 1. `skills/`, or the top-level folders when there is no `skills/`
//! 2. groups inside `skills/`: `.curated`, `.system`, `.experimental`, then
//!    `skills/<group>/` by name
//! 3. local plugins listed in `.claude-plugin/marketplace.json`,
//!    `.agents/plugins/marketplace.json`, and `.claude-plugin/plugin.json`
//! 4. `plugin/skills/`
//! 5. `dist/plugins/*/skills/`, `plugins/*/skills/`, `plugins/*/.apm/skills/`
//! 6. `.agents/skills/`, `.claude/skills/`, then any other `.<tool>/skills/`
//! 7. `<tool>-plugin/skills/`
//!
//! Every folder that holds a skill is returned, never only the first: the
//! loader serves each skill name once, from the earliest folder with a valid
//! copy. The result depends only on the files of the checkout, so it does not
//! change between fetches of one commit.
//!
//! Folders found besides the ones in step 1 are marked `extra` when step 1
//! found a skill. They are admitted after every source's main folders and left
//! out one by one when they do not fit, so they never cost a source the skills
//! in its `skills/` folder.
//!
//! A repository controls its own tree and manifests. Every folder goes through
//! [`confined`], which refuses symlinks and anything outside the checkout.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::plugin_layout::{all_plugins, child_dirs, confined, join, local_plugins};

use super::local::{SkillRoot, is_checkout_skill};

/// The folder name reported for the top level of a repository.
pub(super) const ROOT_FOLDER: &str = ".";
/// Most folders scanned for one source.
const MAX_FOLDERS: usize = 256;

/// Names of skill folders directly under `root`, sorted.
pub(super) fn skill_dirs(root: &Path) -> Vec<String> {
    let mut names = child_dirs(root);
    names.retain(|name| is_checkout_skill(name, &root.join(name)));
    names
}

/// The folders to scan for the skills of `source`, in order of preference.
/// `None` when the configured `path` is not a real folder of the checkout.
/// Otherwise there is at least one folder, which may hold no skill.
pub(super) fn skill_folders(
    checkout: &Path,
    source: &str,
    path: Option<&str>,
) -> Option<Vec<SkillRoot>> {
    if let Some(path) = path {
        let folder = path.trim_matches('/');
        let dir = confined(checkout, folder)?;
        return Some(vec![SkillRoot::checkout(dir, source, label(folder))]);
    }
    let mut finder = Finder {
        checkout,
        source,
        found: Vec::new(),
        full: false,
    };
    // Repositories commonly keep skills under `skills/`.
    let main = if confined(checkout, "skills").is_some() {
        "skills"
    } else {
        ""
    };
    finder.container(main);
    let has_main = !finder.found.is_empty();
    finder.skill_groups();
    finder.manifests();
    finder.plugin_folders();
    finder.tool_folders();
    // Commands come last so a native skill of the same name wins.
    for plugin in all_plugins(checkout) {
        let folder = join(&plugin.dir, "commands");
        if finder.known(&folder).is_none()
            && let Some(path) = confined(checkout, &folder)
        {
            finder.push(&folder, path, None);
            if let Some(root) = finder.known(&folder) {
                root.commands = true;
            }
        }
    }
    let Finder {
        mut found, full, ..
    } = finder;
    if full {
        tracing::warn!(
            subsystem = "skills",
            action = "skills.git_sync",
            source = %source,
            limit = MAX_FOLDERS,
            "a git skill source has more skill folders than are scanned; set its path to choose one"
        );
    }
    if has_main {
        for folder in found.iter_mut().skip(1) {
            folder.extra = true;
        }
    }
    if found.is_empty() {
        let dir = confined(checkout, main)?;
        found.push(SkillRoot::checkout(dir, source, label(main)));
    }
    Some(found)
}

/// The name reported for a folder of the repository.
fn label(folder: &str) -> &str {
    if folder.is_empty() {
        ROOT_FOLDER
    } else {
        folder
    }
}

/// Collects skill folders in the order they are offered, each one once.
struct Finder<'a> {
    checkout: &'a Path,
    source: &'a str,
    found: Vec<SkillRoot>,
    /// Whether a folder was left out because of [`MAX_FOLDERS`].
    full: bool,
}

impl Finder<'_> {
    fn known(&mut self, folder: &str) -> Option<&mut SkillRoot> {
        self.found
            .iter_mut()
            .find(|root| root.folder == label(folder))
    }

    fn push(&mut self, folder: &str, path: PathBuf, only: Option<BTreeSet<String>>) {
        if self.found.len() >= MAX_FOLDERS {
            self.full = true;
            return;
        }
        self.found.push(SkillRoot {
            only,
            ..SkillRoot::checkout(path, self.source, label(folder))
        });
    }

    /// Offer a folder that holds one folder per skill.
    fn container(&mut self, folder: &str) {
        if let Some(known) = self.known(folder) {
            // A manifest may have named single skills of it before.
            known.only = None;
            return;
        }
        if let Some(path) = confined(self.checkout, folder)
            && !skill_dirs(&path).is_empty()
        {
            self.push(folder, path, None);
        }
    }

    /// Offer a path from a manifest: one skill, or a folder that holds skills.
    fn declared(&mut self, folder: &str) {
        let (parent, name) = folder.rsplit_once('/').unwrap_or(("", folder));
        if confined(self.checkout, folder).is_some_and(|path| is_checkout_skill(name, &path)) {
            let only = BTreeSet::from([name.to_string()]);
            if let Some(known) = self.known(parent) {
                if let Some(names) = &mut known.only {
                    names.extend(only);
                }
            } else if let Some(path) = confined(self.checkout, parent) {
                self.push(parent, path, Some(only));
            }
        } else {
            self.container(folder);
        }
    }

    fn children(&self, folder: &str) -> Vec<String> {
        confined(self.checkout, folder).map_or_else(Vec::new, |path| child_dirs(&path))
    }

    /// Folders in `skills/` that are not skills but hold some.
    fn skill_groups(&mut self) {
        for group in [".curated", ".system", ".experimental"] {
            self.container(&format!("skills/{group}"));
        }
        for group in self.children("skills") {
            let folder = format!("skills/{group}");
            let is_skill = confined(self.checkout, &folder)
                .is_some_and(|path| is_checkout_skill(&group, &path));
            if !group.starts_with('.') && !is_skill {
                self.container(&folder);
            }
        }
    }

    /// Skills of the plugins this repository lists and holds itself.
    fn manifests(&mut self) {
        for plugin in local_plugins(self.checkout) {
            self.container(&join(&plugin.dir, "skills"));
            for path in &plugin.skills {
                self.declared(path);
            }
        }
    }

    /// Plugin layouts that no manifest lists.
    fn plugin_folders(&mut self) {
        self.container("plugin/skills");
        for (plugins, skills) in [
            ("dist/plugins", "skills"),
            ("plugins", "skills"),
            ("plugins", ".apm/skills"),
        ] {
            for plugin in self.children(plugins) {
                self.container(&format!("{plugins}/{plugin}/{skills}"));
            }
        }
    }

    /// Folders that one agent or tool reads.
    fn tool_folders(&mut self) {
        self.container(".agents/skills");
        self.container(".claude/skills");
        let top = self.children("");
        for tool in top.iter().filter(|name| name.starts_with('.')) {
            self.container(&format!("{tool}/skills"));
        }
        for tool in top.iter().filter(|name| name.ends_with("-plugin")) {
            self.container(&format!("{tool}/skills"));
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
