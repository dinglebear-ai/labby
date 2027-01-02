use labby_primitives::action::{ActionSpec, ParamSpec};

const ORIGIN_PARAM: ParamSpec = ParamSpec::optional(
    "origin",
    "string",
    "Optional visible origin label to restrict results",
);

const URI_PARAM: ParamSpec =
    ParamSpec::required("uri", "string", "Address of a skill or of one of its files");

pub(crate) const ACTIONS: &[ActionSpec] = &[
    ActionSpec::new("help", "Show this action catalog", "Catalog"),
    ActionSpec::new(
        "schema",
        "Return the parameter schema for a named action",
        "Schema",
    )
    .params(&[ParamSpec::required(
        "action",
        "string",
        "Action name to describe",
    )]),
    ActionSpec::new(
        "skills.list",
        "List compact metadata for caller-visible Agent Skills",
        "SkillListResponse",
    )
    .params(&[
        ORIGIN_PARAM,
        ParamSpec::optional(
            "limit",
            "integer",
            "Maximum results, default 100 and maximum 500",
        ),
    ]),
    ActionSpec::new(
        "skills.search",
        "Search caller-visible Agent Skills by metadata without loading bodies",
        "SkillSearchResponse",
    )
    .params(&[
        ParamSpec::required("query", "string", "Non-empty metadata search query"),
        ORIGIN_PARAM,
        ParamSpec::optional(
            "limit",
            "integer",
            "Maximum matches, default 20 and maximum 100",
        ),
    ]),
    ActionSpec::new(
        "skills.get",
        "Resolve one caller-visible skill entry by published URI",
        "SkillGetResponse",
    )
    .params(&[URI_PARAM]),
    ActionSpec::new(
        "skills.read",
        "Read one manifest-bound verified text file from a caller-visible skill",
        "VisibleSkillFile",
    )
    .params(&[URI_PARAM]),
];

/// The HTTP control plane is Artifact-centered; native Skill protocol reads do
/// not share its action namespace.
pub(crate) fn api_actions() -> &'static [ActionSpec] {
    crate::dispatch::artifacts::ACTIONS
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn api_catalog_contains_artifact_management_without_collisions() {
        let names = api_actions()
            .iter()
            .map(|action| action.name)
            .collect::<Vec<_>>();
        assert_eq!(names.len(), 20);
        assert_eq!(
            names.iter().copied().collect::<BTreeSet<_>>().len(),
            names.len()
        );
        assert!(names.contains(&"artifacts.search"));
        assert!(names.contains(&"artifacts.activate"));
        assert!(!names.iter().any(|name| name.contains("list_changed")));
        for action in api_actions().iter().filter(|action| {
            matches!(
                action.name,
                "artifacts.create"
                    | "artifacts.save"
                    | "artifacts.activate"
                    | "artifacts.deactivate"
                    | "artifacts.archive"
                    | "artifacts.rollback"
                    | "artifacts.import"
                    | "artifacts.refresh"
            )
        }) {
            let names = action
                .params
                .iter()
                .map(|param| param.name)
                .collect::<BTreeSet<_>>();
            assert!(
                names.contains("expected_library_version"),
                "{} lacks CAS",
                action.name
            );
            assert!(
                names.contains("idempotency_key"),
                "{} lacks idempotency",
                action.name
            );
        }
    }

    #[test]
    fn shared_mcp_and_cli_catalog_excludes_management_and_callbacks() {
        assert_eq!(ACTIONS.len(), 6);
        assert!(
            ACTIONS
                .iter()
                .all(|action| !action.name.starts_with("artifacts."))
        );
        assert!(
            ACTIONS
                .iter()
                .all(|action| !action.name.contains("callback"))
        );
    }
}
