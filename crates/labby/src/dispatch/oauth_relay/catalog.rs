use labby_primitives::action::{ActionSpec, ParamSpec};

const MACHINE_PARAM: ParamSpec = ParamSpec::required(
    "machine_id",
    "string",
    "Relay machine name: letters, digits, '-' and '_', at most 64",
);

const TARGET: &str = "The machine's Tailscale IP, such as 100.99.0.1; Labby fills in port 38935 and the callback path. A full http://<ip>:38935/callback/<machine_id> URL is accepted too";

/// Action catalog for OAuth relay machines.
pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec::new("help", "Show this action catalog", "Catalog"),
    ActionSpec::new("schema", "Return the parameter schema for a named action", "Schema").params(&[ParamSpec::required("action", "string", "Action name to describe")]),
    ActionSpec::new("oauth_relay.list", "List OAuth relay machines from the public registry and config.toml, with the callback address, target, and whether each is on", "OauthRelayList").admin(),
    ActionSpec::new("oauth_relay.check", "Try to connect to one relay machine's target and say whether it answers; no callback is sent", "OauthRelayCheck").admin().params(&[
            MACHINE_PARAM,
            ParamSpec::optional("source", "string", "Where the machine is set: registry or config; without it the registry is looked at first"),
        ]),
    ActionSpec::new("oauth_relay.add", "Add a machine to the public relay registry; a name that is already registered is refused", "OauthRelayList").admin().params(&[
            MACHINE_PARAM,
            ParamSpec::required("target", "string", TARGET),
            ParamSpec::optional("description", "string", "Note shown beside the machine"),
        ]),
    ActionSpec::new("oauth_relay.update", "Change a registered machine's target or description; whether it is on stays as it is", "OauthRelayList").admin().params(&[
            MACHINE_PARAM,
            ParamSpec::optional("target", "string", TARGET),
            ParamSpec::optional("description", "string", "Note shown beside the machine; an empty one clears it"),
        ]),
    ActionSpec::new("oauth_relay.enable", "Turn a registered relay machine on", "OauthRelayList").admin().params(&[MACHINE_PARAM]),
    ActionSpec::new("oauth_relay.disable", "Turn a registered relay machine off and keep it; callbacks for it are refused", "OauthRelayList").admin().params(&[MACHINE_PARAM]),
    ActionSpec::new("oauth_relay.remove", "Remove a machine from the public relay registry", "OauthRelayList").admin().destructive().params(&[MACHINE_PARAM]),
];
