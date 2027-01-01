//! Canonical first-party Agent Skills registry.
//!
//! Bundled and operator-provided skills live here independently of any product
//! surface. Native MCP, compatibility tools, CLI, and API adapters must all
//! resolve these same entries and bytes rather than maintaining parallel skill
//! registries.
//!
//! Skills remain data: this module never interpolates skill content into tool
//! descriptions, prompts, or action catalogs.

pub(crate) mod admission;
pub(crate) mod aggregate;
#[cfg(all(feature = "skills", feature = "gateway"))]
pub(crate) mod code_mode;
#[cfg(feature = "skills")]
pub(crate) mod directory;
#[cfg(feature = "skills")]
pub(crate) mod discovery;
pub(crate) mod facade;
#[cfg(feature = "skills")]
pub(crate) mod git_sources;
pub(crate) mod local;
pub(crate) mod providers;
pub(crate) mod registry;
pub(crate) mod search;
#[cfg(feature = "skills")]
pub(crate) mod watch;

use std::collections::BTreeMap;

use labby_runtime::skills::wire::{SkillEntry, SkillResource};
use labby_runtime::skills::{SKILL_MD_FILE, first_party_skill_uri, parse_skill_md_frontmatter};

use self::local::LocalSkill;

/// Every embedded first-party file, as `(skill name, path within the skill,
/// contents)`.
///
/// The paths mirror `plugins/labby/.apm/skills/<name>/<path>` exactly, which is what
/// makes the URIs Labby publishes match the layout an operator sees on disk.
const EMBEDDED_FILES: &[(&str, &str, &str)] = &[
    (
        "using-labby",
        "SKILL.md",
        include_str!("../../../plugins/labby/.apm/skills/using-labby/SKILL.md"),
    ),
    (
        "using-codemode",
        "SKILL.md",
        include_str!("../../../plugins/labby/.apm/skills/using-codemode/SKILL.md"),
    ),
    (
        "using-codemode",
        "references/code-mode.md",
        include_str!("../../../plugins/labby/.apm/skills/using-codemode/references/code-mode.md"),
    ),
    (
        "using-codemode",
        "agents/openai.yaml",
        include_str!("../../../plugins/labby/.apm/skills/using-codemode/agents/openai.yaml"),
    ),
    (
        "using-labby",
        "references/microsandbox-upstream.md",
        include_str!(
            "../../../plugins/labby/.apm/skills/using-labby/references/microsandbox-upstream.md"
        ),
    ),
    (
        "using-labby",
        "references/service-catalog.md",
        include_str!(
            "../../../plugins/labby/.apm/skills/using-labby/references/service-catalog.md"
        ),
    ),
    (
        "using-labby",
        "references/operator-cli.md",
        include_str!("../../../plugins/labby/.apm/skills/using-labby/references/operator-cli.md"),
    ),
    (
        "using-labby",
        "references/gateway-operations.md",
        include_str!(
            "../../../plugins/labby/.apm/skills/using-labby/references/gateway-operations.md"
        ),
    ),
    (
        "using-labby",
        "references/config-reference.md",
        include_str!(
            "../../../plugins/labby/.apm/skills/using-labby/references/config-reference.md"
        ),
    ),
    (
        "using-labby",
        "agents/openai.yaml",
        include_str!("../../../plugins/labby/.apm/skills/using-labby/agents/openai.yaml"),
    ),
    (
        "using-snippets",
        "SKILL.md",
        include_str!("../../../plugins/labby/.apm/skills/using-snippets/SKILL.md"),
    ),
    (
        "using-snippets",
        "references/authoring.md",
        include_str!("../../../plugins/labby/.apm/skills/using-snippets/references/authoring.md"),
    ),
    (
        "using-snippets",
        "README.md",
        include_str!("../../../plugins/labby/.apm/skills/using-snippets/README.md"),
    ),
    (
        "using-snippets",
        "CHANGELOG.md",
        include_str!("../../../plugins/labby/.apm/skills/using-snippets/CHANGELOG.md"),
    ),
    (
        "using-snippets",
        "agents/openai.yaml",
        include_str!("../../../plugins/labby/.apm/skills/using-snippets/agents/openai.yaml"),
    ),
    (
        "saving-files",
        "SKILL.md",
        include_str!("../../../plugins/labby/.apm/skills/saving-files/SKILL.md"),
    ),
    (
        "saving-files",
        "agents/openai.yaml",
        include_str!("../../../plugins/labby/.apm/skills/saving-files/agents/openai.yaml"),
    ),
    (
        "making-pages",
        "SKILL.md",
        include_str!("../../../plugins/labby/.apm/skills/making-pages/SKILL.md"),
    ),
    (
        "making-pages",
        "agents/openai.yaml",
        include_str!("../../../plugins/labby/.apm/skills/making-pages/agents/openai.yaml"),
    ),
    (
        "making-pages",
        "references/boot.a2ui.json",
        include_str!("../../../plugins/labby/.apm/skills/making-pages/references/boot.a2ui.json"),
    ),
    (
        "making-pages",
        "references/catalog.json",
        include_str!("../../../plugins/labby/.apm/skills/making-pages/references/catalog.json"),
    ),
    (
        "making-pages",
        "references/logos-license.txt",
        include_str!(
            "../../../plugins/labby/.apm/skills/making-pages/references/logos-license.txt"
        ),
    ),
    (
        "making-pages",
        "references/logos.json",
        include_str!("../../../plugins/labby/.apm/skills/making-pages/references/logos.json"),
    ),
    (
        "making-pages",
        "scripts/draw-page.mjs",
        include_str!("../../../plugins/labby/.apm/skills/making-pages/scripts/draw-page.mjs"),
    ),
    (
        "making-pages",
        "scripts/package.json",
        include_str!("../../../plugins/labby/.apm/skills/making-pages/scripts/package.json"),
    ),
    (
        "making-pages",
        "scripts/package-lock.json",
        include_str!("../../../plugins/labby/.apm/skills/making-pages/scripts/package-lock.json"),
    ),
];

/// Whether `uri` is the `SKILL.md` of a skill embedded in this binary.
///
/// Operator skills under `$LABBY_HOME/skills` share the `labby` origin but are
/// not bundled, so they do not match.
pub(crate) fn is_bundled_skill_uri(uri: &str) -> bool {
    EMBEDDED_FILES
        .iter()
        .any(|(skill, path, _)| *path == SKILL_MD_FILE && uri == first_party_skill_uri(skill, path))
}

/// Every bundled skill, with digests computed from the embedded bytes.
///
/// A skill whose `SKILL.md` frontmatter cannot be parsed is skipped rather than
/// panicking: a malformed bundled asset should degrade Labby's own skill
/// listing, not prevent the server from starting.
fn bundled_skills() -> Vec<LocalSkill> {
    let mut by_skill: BTreeMap<&str, BTreeMap<String, String>> = BTreeMap::new();
    for (skill, path, contents) in EMBEDDED_FILES {
        by_skill
            .entry(skill)
            .or_default()
            .insert(first_party_skill_uri(skill, path), (*contents).to_string());
    }

    let mut built = Vec::with_capacity(by_skill.len());
    for (skill, files) in by_skill {
        let uri = first_party_skill_uri(skill, SKILL_MD_FILE);
        let Some(skill_md) = files.get(&uri) else {
            tracing::warn!(skill = %skill, "bundled skill has no SKILL.md — skipping");
            continue;
        };
        let frontmatter = match parse_skill_md_frontmatter(skill_md) {
            Ok(frontmatter) => frontmatter,
            Err(error) => {
                tracing::warn!(
                    skill = %skill,
                    error = %error,
                    "bundled skill has unparseable frontmatter — skipping"
                );
                continue;
            }
        };
        // In URI order, so two processes publish byte-identical listings.
        let resources = files
            .iter()
            .map(|(uri, body)| SkillResource::from_bytes(uri.clone(), body.as_bytes()))
            .collect();
        built.push(LocalSkill {
            entry: SkillEntry {
                uri,
                frontmatter,
                resources: Some(resources),
                meta: None,
            },
            files: std::sync::Arc::new(
                files
                    .into_iter()
                    .map(|(uri, body)| (uri, body.into_bytes()))
                    .collect(),
            ),
            unlisted: false,
        });
    }
    built
}

/// True when `uri` is in the `skill://` namespace at all.
pub(crate) fn is_skill_uri(uri: &str) -> bool {
    uri.starts_with(labby_runtime::skills::SKILL_URI_SCHEME)
}

#[cfg(test)]
mod tests;
