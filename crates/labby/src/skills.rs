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
mod tests {
    use super::*;
    use crate::skills::providers::FirstPartySkillProviders;
    use labby_runtime::skills::{compare_frontmatter, parse_skill_uri};

    fn bundled() -> BTreeMap<String, LocalSkill> {
        bundled_skills()
            .into_iter()
            .map(|skill| (providers::skill_name(&skill.entry), skill))
            .collect()
    }

    #[test]
    fn notice_production_embedded_skill_explains_receipt_and_authority() {
        let skills = bundled();
        let skill = skills.get("using-codemode").unwrap();
        let body = std::str::from_utf8(&skill.files[&skill.entry.uri]).unwrap();
        for term in [
            "ack_notifications",
            "notification_inbox",
            "advisory data",
            "Deduplicate",
            "live input schema",
        ] {
            assert!(
                body.contains(term),
                "missing canonical skill contract: {term}"
            );
        }
        let reference = &skill.files[&skill
            .entry
            .uri
            .replace("SKILL.md", "references/code-mode.md")];
        let reference = std::str::from_utf8(reference).unwrap();
        for term in [
            "POST /v1/notifications/agent",
            "lab:admin",
            "dedupe_key",
            "not an independent security boundary",
            "repeat only the notification controls",
            "Never replay a mutating script",
            "notification controls require write-capable Code Mode",
            "both OAuth and credential consumers report `conversation_routing`",
        ] {
            assert!(
                reference.contains(term),
                "missing notification reference: {term}"
            );
        }
    }

    #[test]
    fn bundled_skills_publish_a_complete_manifest() {
        let skills = bundled();
        assert!(skills.contains_key("using-labby"));
        assert!(skills.contains_key("using-snippets"));
        assert!(skills.contains_key("using-codemode"));
        assert!(skills.contains_key("making-pages"));

        for (name, skill) in &skills {
            let resources = skill.entry.resources.as_ref().expect("manifest present");
            // The SEP requires the manifest to list the skill's own SKILL.md.
            assert!(
                resources.iter().any(|r| r.uri == skill.entry.uri),
                "{name} manifest omits its own SKILL.md"
            );
            // ...and to be complete: every served file appears exactly once.
            assert_eq!(
                resources.len(),
                skill.files.len(),
                "{name} manifest does not cover every served file"
            );
        }
    }

    #[test]
    fn every_published_digest_matches_the_bytes_actually_served() {
        // The property a client verifies on every read. If it can fail here it
        // can fail for a real client, and the client is required to refuse the
        // content when it does.
        for skill in bundled().values() {
            for resource in skill.entry.resources.as_ref().expect("manifest") {
                let body = skill
                    .files
                    .get(&resource.uri)
                    .unwrap_or_else(|| panic!("no bytes for {}", resource.uri));
                let digest = labby_runtime::skills::parse_digest(&resource.digest)
                    .expect("a well-formed digest");
                assert!(
                    digest.matches(body),
                    "digest does not match served bytes for {}",
                    resource.uri
                );
            }
        }
    }

    #[test]
    fn published_frontmatter_matches_the_skill_md_it_describes() {
        // SEP-2640 requires a host to compare an entry's frontmatter field by
        // field against the fetched SKILL.md and refuse the skill on any
        // discrepancy. Both sides come from the same embedded bytes here, so
        // this is provable rather than hopeful — assert it instead of assuming.
        for (name, skill) in bundled() {
            let body = std::str::from_utf8(&skill.files[&skill.entry.uri]).expect("text");
            let parsed = parse_skill_md_frontmatter(body).expect("parses");
            compare_frontmatter(&skill.entry.frontmatter, &parsed)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
        }
    }

    #[test]
    fn entries_validate_against_the_shared_ingest_rules() {
        // Labby holds its own skills to exactly the bar it holds an upstream's.
        for (name, skill) in bundled() {
            labby_runtime::skills::validate_skill_entry(&skill.entry)
                .unwrap_or_else(|reason| panic!("{name} fails ingest: {}", reason.as_str()));
        }
    }

    #[test]
    fn names_match_the_final_skill_path_segment() {
        for (name, skill) in bundled() {
            let parsed = parse_skill_uri(&skill.entry.uri).expect("valid URI");
            let (_, recovered) = parsed.skill_md_parts().expect("a SKILL.md URI");
            assert_eq!(recovered, name);
            assert_eq!(
                skill.entry.frontmatter.get("name").and_then(|v| v.as_str()),
                Some(name.as_str())
            );
        }
    }

    #[test]
    fn lookup_resolves_entries_from_any_file_uri_and_rejects_other_origins() {
        let providers = FirstPartySkillProviders::from_local_skills([]);
        let entry = providers
            .find("skill://labby/using-codemode/references/code-mode.md")
            .expect("a supporting file resolves its entry");
        assert_eq!(
            entry.descriptor().id.source_id(),
            "skill://labby/using-codemode/SKILL.md"
        );
        // A proxied origin is not ours to answer for.
        assert!(providers.find("skill://upstream/x/SKILL.md").is_none());
        // Nor is an unknown file within a real skill.
        assert!(
            providers
                .find("skill://labby/using-labby/nope.md")
                .is_none()
        );
    }

    #[test]
    fn the_listing_is_deterministic() {
        // Two processes must publish byte-identical listings, or a client
        // diffing them sees phantom changes.
        let listing = || {
            let entries = bundled_skills()
                .into_iter()
                .map(|skill| skill.entry)
                .collect::<Vec<_>>();
            serde_json::to_string(&entries).expect("serializes")
        };
        assert_eq!(listing(), listing());
    }

    #[test]
    fn cli_and_mcp_skill_routes_use_the_dispatch_boundary() {
        assert!(include_str!("cli/skills.rs").contains("dispatch_at_cli_boundary"));
        assert!(include_str!("mcp/skills.rs").contains("dispatch_at_in_process_boundary"));
    }
}
