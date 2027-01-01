use labby_primitives::action::{ActionSpec, ParamSpec};

const NAME_PARAM: ParamSpec = ParamSpec::required(
    "name",
    "string",
    "Source name: lowercase letters, digits, and '-'",
);

/// Action catalog for git skill sources.
pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec::new("help", "Show this action catalog", "Catalog"),
    ActionSpec::new("schema", "Return the parameter schema for a named action", "Schema").params(&[ParamSpec::required("action", "string", "Action name to describe")]),
    ActionSpec::new("skill_sources.list", "List git skill sources with the commit, skill folders, skills, skipped copies, subagents, plugins listed from other repositories, MCP servers of its plugins with what `gateway.add` takes for each once `skill_sources.keep_server` copied its files, and sync status of each", "SkillSourceList").admin(),
    ActionSpec::new("skill_sources.sync", "Fetch one git skill source, or all of them, now and publish any change", "SkillSourceList").admin().params(&[ParamSpec::optional("name", "string", "Source to sync; omit to sync every source")]),
    ActionSpec::new("skill_sources.read", "Read one skill's SKILL.md and file list from a git skill source's served commit", "SkillSourceSkill").admin().params(&[
            ParamSpec::required("name", "string", "Source name"),
            ParamSpec::required("skill", "string", "Skill folder name in that source"),
        ]),
    ActionSpec::new("skill_sources.add", "Add or update a git skill source in config.toml and start syncing it", "SkillSourceList").admin().params(&[
            NAME_PARAM,
            ParamSpec::required("url", "string", "Git remote: https://, ssh://, git@host:path, or a local path. Credentials come from the host's git setup"),
            ParamSpec::optional("ref", "string", "Branch, tag, or commit to follow; default is the remote's default branch"),
            ParamSpec::optional("root", "string", "The one folder of the repository to use, such as a plugin that a marketplace lists from it; omit for the whole repository"),
            ParamSpec::optional("path", "string", "The one directory to serve, holding one folder per skill; omit to find every skill folder (skills/, plugins, .agents, .claude, and other tools) and serve each skill once; an empty string scans only the root"),
            ParamSpec::optional("interval_secs", "integer", "Seconds between fetches, at least 30; default 300"),
            ParamSpec::optional("expose_skills", "string[]", "Skills that clients list, each `name` or `plugin:name`, `*` for any text; omit to keep the current choice, which is every skill for a new source"),
            ParamSpec::optional("expose_agents", "string[]", "Subagents to give to chats that Labby starts, in the same form; omit to keep the current choice, which is none for a new source"),
            ParamSpec::optional("only_skills", "string[]", "Skill folder names to use; Labby neither lists nor serves another. An empty list keeps the repository only to look through in Discover. Omit to use every skill, or to keep the list of a source that exists"),
            ParamSpec::optional("create", "boolean", "Refuse with `conflict` when a source has that name, instead of updating it"),
        ]),
    ActionSpec::new("skill_sources.expose", "Choose which skills and subagents of a git skill source are given out", "SkillSourceList").admin().params(&[
            NAME_PARAM,
            ParamSpec::optional("skills", "string[]", "Skills that clients list, each `name` or `plugin:name`, `*` for any text; the others are found only through Code Mode. null lists every skill, omit to change nothing"),
            ParamSpec::optional("agents", "string[]", "Subagents to give to chats that Labby starts, in the same form; an empty list or null gives none, omit to change nothing"),
        ]),
    ActionSpec::new("skill_sources.keep_server", "Copy the plugin files that one MCP server runs, before its `spec` goes to `gateway.add` or `gateway.update`; it starts nothing", "SkillSourceList").admin().params(&[
            NAME_PARAM,
            ParamSpec::required("plugin", "string", "`plugin` of the server in `skill_sources.list`"),
            ParamSpec::required("server", "string", "`name` of the server in `skill_sources.list`"),
            ParamSpec::optional("files", "string", "`files` of the server in `skill_sources.list`, if it has one; refused with `conflict` when the plugin has changed since"),
        ]),
    ActionSpec::new("skill_sources.set_agent_access", "Turn one skill of a git skill source on or off; while it is off, Labby does not serve it", "SourceSkill").admin().params(&[
            ParamSpec::required("name", "string", "Source name"),
            ParamSpec::required("skill", "string", "Skill folder name in that source"),
            ParamSpec::required("allowed", "boolean", "true turns the skill on, false turns it off"),
        ]),
    ActionSpec::new("skill_sources.remove", "Remove a git skill source from config.toml and stop serving its skills", "SkillSourceList").admin().destructive().params(&[NAME_PARAM]),
];
