use labby_primitives::action::{ActionSpec, ParamSpec};

const ID_PARAM: ParamSpec = ParamSpec::required(
    "id",
    "string",
    "The `id` of an item from `discover.search` or `discover.home`; `#` and the `id` of a part names one part of a plugin",
);

const URL_PARAM: ParamSpec = ParamSpec::required(
    "url",
    "string",
    "The repository: `owner/name` on GitHub, or anything `skill_sources.add` takes as `url`",
);

const REF_PARAM: ParamSpec = ParamSpec::optional(
    "ref",
    "string",
    "Branch, tag or commit; omit for the default branch",
);

/// Action catalog for Discover.
pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec::new("help", "Show this action catalog", "Catalog"),
    ActionSpec::new("schema", "Return the parameter schema for a named action", "Schema").params(&[ParamSpec::required("action", "string", "Action name to describe")]),
    ActionSpec::new("discover.home", "Suggest servers, skills and plugins without a search: what goes with the servers that are configured, then popular ones of each kind", "DiscoverHome").admin(),
    ActionSpec::new("discover.sources", "List the places Discover looks in: the MCP Registry, skills.sh, the public Claude and Codex marketplaces, and each repository in Stash, with how many plugins, servers, skills and subagents each repository holds", "DiscoverSources").admin(),
    ActionSpec::new("discover.search", "Search every place at once. The same thing found in several is one item with all of them in `found_in`. A place that fails is named in `sources`, and the others still answer", "DiscoverResults").admin().params(&[
            ParamSpec::optional("query", "string", "Words to look for; may be left out with a `source` that is a marketplace or a repository, to list all of it"),
            ParamSpec::optional("source", "string", "Look only here: `registry`, `skills_sh`, `claude`, `codex`, or `stash:<name>`"),
            ParamSpec::optional("kind", "server|skill|plugin|agent", "Only this kind"),
            ParamSpec::optional("limit", "integer", "Most items to return, 60 when left out and at most 300; `total` says how many there are"),
        ]),
    ActionSpec::new("discover.read", "Read one item: each way to run a server with the values it needs and whether it has a sign-in page, the text of a skill, or the parts of a plugin. Fetches the repository of a skill or plugin to look inside; nothing of it is served or run", "DiscoverItem").admin().params(&[ID_PARAM]),
    ActionSpec::new("discover.add", "Add an item to Stash, turned off unless `on` is true, or turn one on or off that is there already. TRUST BOUNDARY: a server that runs locally is a command on the machine Labby is on, checked against the same allowlist as `gateway.add`", "DiscoverAdded").admin().params(&[
            ID_PARAM,
            ParamSpec::optional("on", "boolean", "Whether agents can use it right away. Left out, something new starts off and what is in Labby already stays as it is"),
            ParamSpec::optional("run", "string", "For a server: the `id` of the way to run it; the first one Labby can use when left out"),
            ParamSpec::optional("parts", "string[]", "For a plugin: the `id` of each part to add; every part when left out"),
            ParamSpec::optional("secret_values", "object", "Write-only: values by the name of each need, secret or not. Secret ones go to the credential file and are never returned"),
        ]),
    ActionSpec::new("discover.peek", "Look inside a repository before adding it: what it is and how many plugins, servers, skills and subagents it holds", "DiscoverPeek").admin().params(&[URL_PARAM, REF_PARAM]),
    ActionSpec::new("discover.add_source", "Keep a repository or marketplace in Stash to look through. Nothing of it reaches an agent until it is added. Take it out with `skill_sources.remove`", "DiscoverSources").admin().params(&[URL_PARAM, REF_PARAM]),
];
