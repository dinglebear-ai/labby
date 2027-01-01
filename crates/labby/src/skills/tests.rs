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
    assert!(
        skills["using-codemode"]
            .files
            .keys()
            .any(|uri| uri.ends_with("/references/files.md"))
    );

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
    assert!(include_str!("../cli/skills.rs").contains("dispatch_at_cli_boundary"));
    assert!(include_str!("../mcp/skills.rs").contains("dispatch_at_in_process_boundary"));
}
