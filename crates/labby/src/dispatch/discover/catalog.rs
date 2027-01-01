use labby_primitives::action::{ActionSpec, ParamSpec};

const ID_PARAM: ParamSpec = ParamSpec {
    name: "id",
    ty: "string",
    required: true,
    description: "The `id` of an item from `discover.search` or `discover.home`; `#` and the `id` of a part names one part of a plugin",
};

const URL_PARAM: ParamSpec = ParamSpec {
    name: "url",
    ty: "string",
    required: true,
    description: "The repository: `owner/name` on GitHub, or anything `skill_sources.add` takes as `url`",
};

const REF_PARAM: ParamSpec = ParamSpec {
    name: "ref",
    ty: "string",
    required: false,
    description: "Branch, tag or commit; omit for the default branch",
};

/// Action catalog for Discover.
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
        name: "discover.home",
        description: "Suggest servers, skills and plugins without a search: what goes with the servers that are configured, then popular ones of each kind",
        destructive: false,
        requires_admin: true,
        params: &[],
        returns: "DiscoverHome",
        output_schema: None,
    },
    ActionSpec {
        name: "discover.sources",
        description: "List the places Discover looks in: the MCP Registry, skills.sh, the public Claude and Codex marketplaces, and each repository in Stash, with how many plugins, servers, skills and subagents each repository holds",
        destructive: false,
        requires_admin: true,
        params: &[],
        returns: "DiscoverSources",
        output_schema: None,
    },
    ActionSpec {
        name: "discover.search",
        description: "Search every place at once. The same thing found in several is one item with all of them in `found_in`. A place that fails is named in `sources`, and the others still answer",
        destructive: false,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "query",
                ty: "string",
                required: false,
                description: "Words to look for; may be left out with a `source` that is a marketplace or a repository, to list all of it",
            },
            ParamSpec {
                name: "source",
                ty: "string",
                required: false,
                description: "Look only here: `registry`, `skills_sh`, `claude`, `codex`, or `stash:<name>`",
            },
            ParamSpec {
                name: "kind",
                ty: "server|skill|plugin|agent",
                required: false,
                description: "Only this kind",
            },
            ParamSpec {
                name: "limit",
                ty: "integer",
                required: false,
                description: "Most items to return, 60 when left out and at most 300; `total` says how many there are",
            },
        ],
        returns: "DiscoverResults",
        output_schema: None,
    },
    ActionSpec {
        name: "discover.read",
        description: "Read one item: each way to run a server with the values it needs and whether it has a sign-in page, the text of a skill, or the parts of a plugin. Fetches the repository of a skill or plugin to look inside; nothing of it is served or run",
        destructive: false,
        requires_admin: true,
        params: &[ID_PARAM],
        returns: "DiscoverItem",
        output_schema: None,
    },
    ActionSpec {
        name: "discover.add",
        description: "Add an item to Stash, turned off unless `on` is true, or turn one on or off that is there already. TRUST BOUNDARY: a server that runs locally is a command on the machine Labby is on, checked against the same allowlist as `gateway.add`",
        destructive: false,
        requires_admin: true,
        params: &[
            ID_PARAM,
            ParamSpec {
                name: "on",
                ty: "boolean",
                required: false,
                description: "Whether agents can use it right away. Left out, something new starts off and what is in Labby already stays as it is",
            },
            ParamSpec {
                name: "run",
                ty: "string",
                required: false,
                description: "For a server: the `id` of the way to run it; the first one Labby can use when left out",
            },
            ParamSpec {
                name: "parts",
                ty: "string[]",
                required: false,
                description: "For a plugin: the `id` of each part to add; every part when left out",
            },
            ParamSpec {
                name: "secret_values",
                ty: "object",
                required: false,
                description: "Write-only: values by the name of each need, secret or not. Secret ones go to the credential file and are never returned",
            },
        ],
        returns: "DiscoverAdded",
        output_schema: None,
    },
    ActionSpec {
        name: "discover.peek",
        description: "Look inside a repository before adding it: what it is and how many plugins, servers, skills and subagents it holds",
        destructive: false,
        requires_admin: true,
        params: &[URL_PARAM, REF_PARAM],
        returns: "DiscoverPeek",
        output_schema: None,
    },
    ActionSpec {
        name: "discover.add_source",
        description: "Keep a repository or marketplace in Stash to look through. Nothing of it reaches an agent until it is added. Take it out with `skill_sources.remove`",
        destructive: false,
        requires_admin: true,
        params: &[URL_PARAM, REF_PARAM],
        returns: "DiscoverSources",
        output_schema: None,
    },
];
