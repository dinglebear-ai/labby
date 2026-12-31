use labby_primitives::action::{ActionSpec, ParamSpec};

const NAME_PARAM: ParamSpec = ParamSpec {
    name: "name",
    ty: "string",
    required: true,
    description: "Source name: lowercase letters, digits, and '-'",
};

/// Action catalog for git skill sources.
pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        name: "help",
        description: "Show this action catalog",
        destructive: false,
        requires_admin: false,
        params: &[],
        returns: "Catalog",
        output_schema: None,
    },
    ActionSpec {
        name: "schema",
        description: "Return the parameter schema for a named action",
        destructive: false,
        requires_admin: false,
        params: &[ParamSpec {
            name: "action",
            ty: "string",
            required: true,
            description: "Action name to describe",
        }],
        returns: "Schema",
        output_schema: None,
    },
    ActionSpec {
        name: "skill_sources.list",
        description: "List git skill sources with the commit, skills, and sync status of each",
        destructive: false,
        requires_admin: true,
        params: &[],
        returns: "SkillSourceList",
        output_schema: None,
    },
    ActionSpec {
        name: "skill_sources.sync",
        description: "Fetch one git skill source, or all of them, now and publish any change",
        destructive: false,
        requires_admin: true,
        params: &[ParamSpec {
            name: "name",
            ty: "string",
            required: false,
            description: "Source to sync; omit to sync every source",
        }],
        returns: "SkillSourceList",
        output_schema: None,
    },
    ActionSpec {
        name: "skill_sources.read",
        description: "Read one skill's SKILL.md and file list from a git skill source's served commit",
        destructive: false,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "name",
                ty: "string",
                required: true,
                description: "Source name",
            },
            ParamSpec {
                name: "skill",
                ty: "string",
                required: true,
                description: "Skill folder name in that source",
            },
        ],
        returns: "SkillSourceSkill",
        output_schema: None,
    },
    ActionSpec {
        name: "skill_sources.add",
        description: "Add or update a git skill source in config.toml and start syncing it",
        destructive: false,
        requires_admin: true,
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "url",
                ty: "string",
                required: true,
                description: "Git remote: https://, ssh://, git@host:path, or a local path. Credentials come from the host's git setup",
            },
            ParamSpec {
                name: "ref",
                ty: "string",
                required: false,
                description: "Branch, tag, or commit to follow; default is the remote's default branch",
            },
            ParamSpec {
                name: "path",
                ty: "string",
                required: false,
                description: "Directory in the repository holding one folder per skill; omit for skills/ when present, else the root; an empty string always scans the root",
            },
            ParamSpec {
                name: "interval_secs",
                ty: "integer",
                required: false,
                description: "Seconds between fetches, at least 30; default 300",
            },
        ],
        returns: "SkillSourceList",
        output_schema: None,
    },
    ActionSpec {
        name: "skill_sources.set_agent_access",
        description: "Turn one skill of a git skill source on or off; while it is off, Labby does not serve it",
        destructive: false,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "name",
                ty: "string",
                required: true,
                description: "Source name",
            },
            ParamSpec {
                name: "skill",
                ty: "string",
                required: true,
                description: "Skill folder name in that source",
            },
            ParamSpec {
                name: "allowed",
                ty: "boolean",
                required: true,
                description: "true turns the skill on, false turns it off",
            },
        ],
        returns: "SourceSkill",
        output_schema: None,
    },
    ActionSpec {
        name: "skill_sources.remove",
        description: "Remove a git skill source from config.toml and stop serving its skills",
        destructive: true,
        requires_admin: true,
        params: &[NAME_PARAM],
        returns: "SkillSourceList",
        output_schema: None,
    },
];
