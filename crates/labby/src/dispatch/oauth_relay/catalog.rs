use labby_primitives::action::{ActionSpec, ParamSpec};

const MACHINE_PARAM: ParamSpec = ParamSpec {
    name: "machine_id",
    ty: "string",
    required: true,
    description: "Relay machine name: letters, digits, '-' and '_', at most 64",
};

const TARGET: &str = "The machine's Tailscale IP, such as 100.99.0.1; Labby fills in port 38935 and the callback path. A full http://<ip>:38935/callback/<machine_id> URL is accepted too";

/// Action catalog for OAuth relay machines.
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
        name: "oauth_relay.list",
        description: "List OAuth relay machines from the public registry and config.toml, with the callback address, target, and whether each is on",
        destructive: false,
        requires_admin: true,
        params: &[],
        returns: "OauthRelayList",
        output_schema: None,
    },
    ActionSpec {
        name: "oauth_relay.check",
        description: "Try to connect to one relay machine's target and say whether it answers; no callback is sent",
        destructive: false,
        requires_admin: true,
        params: &[
            MACHINE_PARAM,
            ParamSpec {
                name: "source",
                ty: "string",
                required: false,
                description: "Where the machine is set: registry or config; without it the registry is looked at first",
            },
        ],
        returns: "OauthRelayCheck",
        output_schema: None,
    },
    ActionSpec {
        name: "oauth_relay.add",
        description: "Add a machine to the public relay registry; a name that is already registered is refused",
        destructive: false,
        requires_admin: true,
        params: &[
            MACHINE_PARAM,
            ParamSpec {
                name: "target",
                ty: "string",
                required: true,
                description: TARGET,
            },
            ParamSpec {
                name: "description",
                ty: "string",
                required: false,
                description: "Note shown beside the machine",
            },
        ],
        returns: "OauthRelayList",
        output_schema: None,
    },
    ActionSpec {
        name: "oauth_relay.update",
        description: "Change a registered machine's target or description; whether it is on stays as it is",
        destructive: false,
        requires_admin: true,
        params: &[
            MACHINE_PARAM,
            ParamSpec {
                name: "target",
                ty: "string",
                required: false,
                description: TARGET,
            },
            ParamSpec {
                name: "description",
                ty: "string",
                required: false,
                description: "Note shown beside the machine; an empty one clears it",
            },
        ],
        returns: "OauthRelayList",
        output_schema: None,
    },
    ActionSpec {
        name: "oauth_relay.enable",
        description: "Turn a registered relay machine on",
        destructive: false,
        requires_admin: true,
        params: &[MACHINE_PARAM],
        returns: "OauthRelayList",
        output_schema: None,
    },
    ActionSpec {
        name: "oauth_relay.disable",
        description: "Turn a registered relay machine off and keep it; callbacks for it are refused",
        destructive: false,
        requires_admin: true,
        params: &[MACHINE_PARAM],
        returns: "OauthRelayList",
        output_schema: None,
    },
    ActionSpec {
        name: "oauth_relay.remove",
        description: "Remove a machine from the public relay registry",
        destructive: true,
        requires_admin: true,
        params: &[MACHINE_PARAM],
        returns: "OauthRelayList",
        output_schema: None,
    },
];
