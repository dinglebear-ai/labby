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
        description: "List git skill sources with the commit, skill folders, skills, skipped copies, subagents, and sync status of each",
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
                description: "The one directory to serve, holding one folder per skill; omit to find every skill folder (skills/, plugins, .agents, .claude, and other tools) and serve each skill once; an empty string scans only the root",
            },
            ParamSpec {
                name: "interval_secs",
                ty: "integer",
                required: false,
                description: "Seconds between fetches, at least 30; default 300",
            },
            ParamSpec {
                name: "expose_skills",
                ty: "string[]",
                required: false,
                description: "Skills that clients list, each `name` or `plugin:name`, `*` for any text; omit to keep the current choice, which is every skill for a new source",
            },
            ParamSpec {
                name: "expose_agents",
                ty: "string[]",
                required: false,
                description: "Subagents to give to chats that Labby starts, in the same form; omit to keep the current choice, which is none for a new source",
            },
        ],
        returns: "SkillSourceList",
        output_schema: None,
    },
    ActionSpec {
        name: "skill_sources.expose",
        description: "Choose which skills and subagents of a git skill source are given out",
        destructive: false,
        requires_admin: true,
        params: &[
            NAME_PARAM,
            ParamSpec {
                name: "skills",
                ty: "string[]",
                required: false,
                description: "Skills that clients list, each `name` or `plugin:name`, `*` for any text; the others are found only through Code Mode. null lists every skill, omit to change nothing",
            },
            ParamSpec {
                name: "agents",
                ty: "string[]",
                required: false,
                description: "Subagents to give to chats that Labby starts, in the same form; an empty list or null gives none, omit to change nothing",
            },
        ],
        returns: "SkillSourceList",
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
