//! Shared dispatch layer for the agent host's account actions.
//!
//! Accounts are the owner's own Claude and Codex logins that AHP sessions run
//! under (see `docs/services/AGENT_HOST.md`). The runtime lives in
//! `labby_agent_host::accounts`; this module owns the actions, the
//! installation's account file and the sealer built on Labby's at-rest key
//! (`labby_auth::upstream::encryption`, the same AEAD and key handling as
//! `dispatch/agent_events.rs`).
//!
//! [`installation_host`] starts the installation's one agent host the first
//! time a client connects, with the adapters `[agent_host]` configures.
//!
//! Every action is caller-bound: the surface that mounts the agent host binds
//! the verified owner into [`AgentHostDispatchContext`]. Without one,
//! [`dispatch_unbound`] serves only `help` and `schema`.

use std::path::Path;
use std::sync::Arc;

use labby_agent_host::accounts::{Accounts, MadeBy, PoolChange, SecretSealer, SignInFor};
use labby_agent_host::host::{Host, MAX_CHATS, Webhooks};
use labby_agent_host::map::AcpMapper;
use labby_agent_host::provider::{AcpProviderRuntime, ProviderConfig};
use labby_agent_host::store::SqliteSessionStore;
use labby_agent_host::usage::Usage;
use labby_agent_host::{AccountId, AgentHostError, OwnerId, ProviderKind, SecretValue, SessionId};
use labby_auth::upstream::encryption::{EncryptionKey, open_with_aad, seal_with_aad};
use labby_primitives::action::{ActionSpec, ParamSpec};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::config::{AgentHostPreferences, ConfigScalarPatch, ConfigScalarValue};
use crate::dispatch::error::ToolError;
use crate::dispatch::helpers::{
    action_schema, help_payload, optional_bool, optional_str, require_str, to_json,
};

pub mod activity;
mod artifacts;
pub mod automations;
pub mod devices;
#[cfg(test)]
mod idle_tests;
pub mod mcp_tokens;
mod moves;
pub mod peers;
pub mod pulse;
pub mod relay;
pub mod shared_settings;
mod startup;
pub mod usage;

use devices::sharing;

/// Service name.
pub const SERVICE: &str = "agent_host";

const ACCOUNT_ID: ParamSpec = ParamSpec {
    name: "account_id",
    ty: "string",
    required: true,
    description: "Account id from agent_host.accounts.list",
};

const SIGN_IN_ID: ParamSpec = ParamSpec {
    name: "sign_in_id",
    ty: "string",
    required: true,
    description: "Sign-in id from agent_host.accounts.sign_in",
};

const POOL_ID: ParamSpec = ParamSpec {
    name: "pool_id",
    ty: "string",
    required: true,
    description: "Pool id from agent_host.pools.list",
};

/// The agent host as this installation runs it.
pub type LabbyHost = Host<SqliteSessionStore, Arc<AcpProviderRuntime>, Arc<Accounts>, AcpMapper>;

const LINKED_LABBY: ParamSpec = ParamSpec {
    name: "upstream",
    ty: "string",
    required: true,
    description: "Name of the linked Labby in gateway.list",
};

/// The action that needs the installation's running host.
pub const MOVE_SESSION: &str = "agent_host.sessions.move";

const DEVICE_SSH: ParamSpec = ParamSpec {
    name: "ssh",
    ty: "string",
    required: true,
    description: "Host from gateway.ssh_hosts.list, a host name or user@host. This Labby signs in with its own SSH key",
};

const DEVICE_NAME: ParamSpec = ParamSpec {
    name: "name",
    ty: "string",
    required: true,
    description: "Your name for the device: lower case letters, digits, - and _",
};

const SINCE: ParamSpec = ParamSpec {
    name: "since",
    ty: "string",
    required: false,
    description: "Turns that started at or after this time or day; 7 days before `until` when left out",
};

const UNTIL: ParamSpec = ParamSpec {
    name: "until",
    ty: "string",
    required: false,
    description: "Turns that started before this time or day; now when left out",
};

const TIME_ZONE: ParamSpec = ParamSpec {
    name: "time_zone",
    ty: "string",
    required: false,
    description: "Where days begin, such as `America/New_York`; UTC when left out",
};

const EVERYONE: ParamSpec = ParamSpec {
    name: "everyone",
    ty: "boolean",
    required: false,
    description: "Everyone's sessions and not only yours; needs an administrator",
};

const LINKED: ParamSpec = ParamSpec {
    name: "linked",
    ty: "boolean",
    required: false,
    description: "Also your sessions on the linked Labbys and devices you are signed in to, with those that did not answer in `labbys`; needs an administrator",
};

const LABBY: ParamSpec = ParamSpec {
    name: "labby",
    ty: "string",
    required: false,
    description: "Only the linked Labby or device of this name; needs an administrator",
};

const TOOL: ParamSpec = ParamSpec {
    name: "tool",
    ty: "string",
    required: false,
    description: "Only turns that called this tool",
};

const ACTIVITY_ONLY: ParamSpec = ParamSpec {
    name: "only",
    ty: "object",
    required: false,
    description: "Only turns with these values, such as {\"outcome\": \"failed\", \"agent\": \"codex\"}; the keys are `agent`, `account`, `model`, `person`, `session`, `outcome` and `reason`",
};

/// Action catalog for the agent host's accounts, linked Labbys and devices.
pub const ACTIONS: &[ActionSpec] = &[
    ActionSpec {
        name: "agent_host.sessions.move",
        description: "Move one of your Claude or Codex sessions to a linked Labby or your device, or from it to this one, as the same session with its history, settings, MCP servers and instructions. It stops here first and can then only go on there. Project files are not copied. Ask again to finish a move that broke off",
        destructive: true,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "session",
                ty: "string",
                required: true,
                description: "The session's id or ahp-session URI",
            },
            ParamSpec {
                name: "to",
                ty: "string",
                required: false,
                description: "Name of the linked Labby or device that gets the session. Give this or from",
            },
            ParamSpec {
                name: "from",
                ty: "string",
                required: false,
                description: "Name of the linked Labby or device that has the session. Give this or to",
            },
            ParamSpec {
                name: "working_directory",
                ty: "string",
                required: false,
                description: "Existing folder on the machine that gets the session, as an absolute path. Without it, the same path below the home folder there",
            },
            ParamSpec {
                name: "account_id",
                ty: "string",
                required: false,
                description: "Account on the Labby that gets the session. Without it, your default there",
            },
        ],
        returns: "MovedSession",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.sessions.moves",
        description: "List your session moves that this Labby has under way, that wait to be finished, or that ended in the last ten minutes, with how much is copied",
        destructive: false,
        requires_admin: true,
        params: &[ParamSpec {
            name: "forget",
            ty: "string",
            required: false,
            description: "`ahp-session:` URI of a session whose move to take off the list first, unless it is under way",
        }],
        returns: "SessionMove[]",
        output_schema: None,
    },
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
        name: "agent_host.accounts.list",
        description: "List your Claude and Codex accounts for agent sessions, defaults first",
        destructive: false,
        requires_admin: true,
        params: &[ParamSpec {
            name: "provider",
            ty: "string",
            required: false,
            description: "Only this provider: claude or codex",
        }],
        returns: "Account[]",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.sign_in",
        description: "Start Claude's or Codex's own login on this Labby, or ChatGPT's for Codex, and return the link to approve it on; finish it with agent_host.accounts.sign_in_finish. Replaces a sign-in you already started",
        destructive: false,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "provider",
                ty: "string",
                required: false,
                description: "For a new account: claude or codex",
            },
            ParamSpec {
                name: "label",
                ty: "string",
                required: false,
                description: "For a new account: your name for it, unique per provider",
            },
            ParamSpec {
                name: "account_id",
                ty: "string",
                required: false,
                description: "Instead of provider and label: the account to sign in again",
            },
            ParamSpec {
                name: "method",
                ty: "string",
                required: false,
                description: "For a new Codex account: chatgpt to sign in with ChatGPT once for every machine it is shared with; program (the default) for Codex's own login, which each machine needs",
            },
        ],
        returns: "SignIn",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.sign_in_finish",
        description: "Finish a sign-in: hand over the code Claude's page showed or the address ChatGPT's page ended on, or without a code wait up to 20 seconds for the owner to approve. Answers `waiting` or `done` with the account",
        destructive: false,
        requires_admin: true,
        params: &[
            SIGN_IN_ID,
            ParamSpec {
                name: "code",
                ty: "string",
                required: false,
                description: "The code Claude's page showed, or the whole address ChatGPT's page ended on; never stored or returned",
            },
        ],
        returns: "SignInStatus",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.sign_in_cancel",
        description: "Stop a sign-in that is still waiting",
        destructive: false,
        requires_admin: true,
        params: &[SIGN_IN_ID],
        returns: "{ cancelled }",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.add",
        description: "Add an account without the sign-in: Claude from a `claude setup-token` token, Codex with the command that signs it in on the host, or either from the login the host already has",
        destructive: false,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "provider",
                ty: "string",
                required: true,
                description: "claude or codex",
            },
            ParamSpec {
                name: "label",
                ty: "string",
                required: true,
                description: "Your name for the account, unique per provider",
            },
            ParamSpec {
                name: "token",
                ty: "string",
                required: false,
                description: "Claude only: the token `claude setup-token` prints, or an op://vault/item/field reference read once with the 1Password CLI; sealed before it is stored and never returned",
            },
            ParamSpec {
                name: "machine_login",
                ty: "boolean",
                required: false,
                description: "Instead of a login of its own, use the one the user Labby runs as already has. Only for owners in [agent_host] machine_login_owners; never made the default by itself",
            },
        ],
        returns: "{ account, login? }",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.remove",
        description: "Remove an account, its sealed token and its Codex home. Its chats stay in the list. Those that are running go on with the login until their agent stops; after that none can go on. The history in a Codex home goes with it, and what a running agent writes there later is deleted when the last one stops; Claude keeps its own, and Labby can no longer delete it there. The machine's own login stays signed in, and gets its chats back when it is added again",
        destructive: true,
        requires_admin: true,
        params: &[ACCOUNT_ID],
        returns: "Account",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.set_default",
        description: "Make an account the default for sessions of its provider that name no account",
        destructive: false,
        requires_admin: true,
        params: &[ACCOUNT_ID],
        returns: "Account",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.check",
        description: "Check whether a session can start under an account",
        destructive: false,
        requires_admin: true,
        params: &[ACCOUNT_ID],
        returns: "AccountHealth",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.usage",
        description: "Show how much of its plan an account has used and when each limit resets. Codex is asked now; Claude reports only while a chat runs, so its limits are the last ones reported",
        destructive: false,
        requires_admin: true,
        params: &[ACCOUNT_ID],
        returns: "AccountUsage",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.accounts.login",
        description: "Return the `codex login --device-auth` command that signs a Codex account in again",
        destructive: false,
        requires_admin: true,
        params: &[ACCOUNT_ID],
        returns: "CodexLogin",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.webhooks.open",
        description: "Give a webhook trigger of an automation its address and a new signing key, shown only now. A key it had before stops working; the address stays",
        // A sender that uses the key before is cut off.
        destructive: true,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "automation",
                ty: "string",
                required: true,
                description: "The automation's ahp-automation: URI",
            },
            ParamSpec {
                name: "trigger_id",
                ty: "string",
                required: true,
                description: "Id of its webhook trigger",
            },
        ],
        returns: "OpenedWebhook",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.pools.list",
        description: "List your account pools with their accounts and the active one",
        destructive: false,
        requires_admin: true,
        params: &[],
        returns: "Pool[]",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.pools.create",
        description: "Group accounts of one provider in a pool. A session that asks for the pool's id as its account runs under the active one, at first the first",
        destructive: false,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "label",
                ty: "string",
                required: true,
                description: "Your name for the pool, unique per provider",
            },
            ParamSpec {
                name: "account_ids",
                ty: "string[]",
                required: true,
                description: "Its accounts, in order; an account is in one pool at most",
            },
        ],
        returns: "Pool",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.pools.update",
        description: "Rename a pool, change its accounts, pick its active one, or have its chats move on at a limit. Otherwise sessions that already run stay on their account",
        destructive: false,
        requires_admin: true,
        params: &[
            POOL_ID,
            ParamSpec {
                name: "label",
                ty: "string",
                required: false,
                description: "A new name",
            },
            ParamSpec {
                name: "account_ids",
                ty: "string[]",
                required: false,
                description: "All of its accounts, in order",
            },
            ParamSpec {
                name: "active",
                ty: "string",
                required: false,
                description: "The id of the account in it that new sessions run under",
            },
            ParamSpec {
                name: "switch_at_limit",
                ty: "boolean",
                required: false,
                description: "Whether a chat whose account reaches its limit moves to another account of the pool that has some left, which becomes the active one. Off in a new pool",
            },
        ],
        returns: "Pool",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.pools.remove",
        description: "Remove a pool. Its accounts stay",
        destructive: false,
        requires_admin: true,
        params: &[POOL_ID],
        returns: "Pool",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.relay.status",
        description: "Show the machines that joined this Labby with what they have on loan, and the Labby this machine joined with the state of its connection",
        destructive: false,
        requires_admin: true,
        params: &[],
        returns: "RelayStatus",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.relay.invite",
        description: "Make a one-time code, good for 10 minutes, with which another of your machines joins this Labby to borrow the accounts you share. It opens no chats here unless accounts_only is false",
        destructive: false,
        requires_admin: true,
        params: &[
            MACHINE,
            ParamSpec {
                name: "accounts_only",
                ty: "boolean",
                required: false,
                description: "false also lets the machine open agent hosts on this Labby and on your other machines. An agent host can run any command, and so reach every account this Labby holds, shared or not (default true)",
            },
        ],
        returns: "RelayInvite",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.relay.remove",
        description: "Remove a machine that joined this Labby. Its key stops working at once; an agent that already runs there keeps its login until it stops",
        destructive: true,
        requires_admin: true,
        params: &[MACHINE],
        returns: "RelayMachine",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.relay.share",
        description: "Let your machines that joined this Labby use an account or pool, or stop that. Nothing is shared until you do",
        destructive: false,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "id",
                ty: "string",
                required: true,
                description: "Account id from agent_host.accounts.list, or pool id from agent_host.pools.list. A pool's accounts are shared with it",
            },
            ParamSpec {
                name: "shared",
                ty: "boolean",
                required: false,
                description: "false stops sharing it (default true)",
            },
        ],
        returns: "Shared",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.relay.join",
        description: "Join this machine to your main Labby with a code from agent_host.relay.invite there. What you share there can then be used here",
        destructive: false,
        requires_admin: true,
        params: &[
            ParamSpec {
                name: "code",
                ty: "string",
                required: true,
                description: "The join code",
            },
            ParamSpec {
                name: "url",
                ty: "string",
                required: false,
                description: "The main Labby's address, when the code does not hold it",
            },
            ParamSpec {
                name: "accounts_only",
                ty: "boolean",
                required: false,
                description: "false also lets the main Labby, and the machines it lets do so, open this machine's agent host, which can run any command here (default true)",
            },
            ParamSpec {
                name: "follow_settings",
                ty: "boolean",
                required: false,
                description: "true also takes this Labby's shared settings from the main Labby, as agent_host.relay.follow_settings does; left out, nothing changes about that",
            },
        ],
        returns: "RelayStatus",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.relay.follow_settings",
        description: "Take this Labby's shared settings (offering ACP v2, when idle agents stop, Code Mode limits, MCP Apps, upstream timeouts and reconnecting) from the main Labby this machine joined, now and whenever they change there, or stop that. They replace the ones here and stay after it stops. Paths, ports, sign-ins, servers and schedules are never shared",
        destructive: false,
        requires_admin: true,
        params: &[ParamSpec {
            name: "follow",
            ty: "boolean",
            required: false,
            description: "false gives this Labby settings of its own again (default true)",
        }],
        returns: "RelayStatus",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.relay.leave",
        description: "Leave the main Labby. Accounts borrowed from it start no more chats here",
        destructive: true,
        requires_admin: true,
        params: &[],
        returns: "RelayLeft",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.relay.retry",
        description: "Try the connection to the main Labby and every paused account again at once",
        destructive: false,
        requires_admin: true,
        params: &[],
        returns: "RelayStatus",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.peers.sign_in",
        description: "Start your own sign-in to a linked Labby and return the link to approve it on, in a browser signed in to this Labby as you. Its agent host then opens your sessions there",
        destructive: false,
        requires_admin: true,
        params: &[LINKED_LABBY],
        returns: "BeginAuthorization",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.peers.sign_out",
        description: "Forget your own sign-in to a linked Labby. Your sessions there stay",
        destructive: false,
        requires_admin: true,
        params: &[LINKED_LABBY],
        returns: "{ signed_out }",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.chats.list",
        description: "List the chats Claude or Codex has on this machine from outside Labby, archived ones too, last used first, and which of them are in Labby already. Needs the account that uses the machine's own login",
        destructive: false,
        requires_admin: true,
        params: &[
            ACCOUNT_ID,
            ParamSpec {
                name: "cursor",
                ty: "string",
                required: false,
                description: "`next_cursor` of the page before; the first page when left out",
            },
            ParamSpec {
                name: "limit",
                ty: "integer",
                required: false,
                description: "The most chats to list, 1 to 200; 100 when left out. A page can have fewer, or none, and still a next one",
            },
        ],
        returns: "{ chats: { id, agent, folder, folder_exists, title, updated_at, archived, session }[], next_cursor }",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.chats.import",
        description: "Add chats from agent_host.chats.list to Labby. No agent is started and the chats' own files stay as they are. Can be repeated: a chat that is in Labby already is skipped",
        destructive: false,
        requires_admin: true,
        params: &[
            ACCOUNT_ID,
            ParamSpec {
                name: "ids",
                ty: "string[]",
                required: true,
                description: "The chats' ids, 1 to 200 at a time",
            },
        ],
        returns: "{ results: { id, session?, skipped?, message? }[] }",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.usage.report",
        description: "Show how many tokens agent chats used: input, cached input and output, with the cost where the agent gives one, in total, over time and split by person, machine, account, pool, agent, model or chat. A count nobody knows is null, and never zero",
        destructive: false,
        requires_admin: false,
        params: &[
            ParamSpec {
                name: "since",
                ty: "string",
                required: false,
                description: "Turns that started at or after this time or day; 7 days before `until` when left out",
            },
            ParamSpec {
                name: "until",
                ty: "string",
                required: false,
                description: "Turns that started before this time or day; now when left out",
            },
            ParamSpec {
                name: "by",
                ty: "string",
                required: false,
                description: "What to split it by: `person`, `machine`, `account`, `pool`, `agent`, `model` (when left out) or `chat`",
            },
            ParamSpec {
                name: "only",
                ty: "object",
                required: false,
                description: "Count only turns with these values, such as {\"agent\": \"codex\", \"pool\": null}; the keys are those of `by`, the values are a group's `key`",
            },
            ParamSpec {
                name: "everyone",
                ty: "boolean",
                required: false,
                description: "Everyone's use and not only yours; needs an administrator",
            },
            ParamSpec {
                name: "time_zone",
                ty: "string",
                required: false,
                description: "Where days begin, such as `America/New_York`; UTC when left out",
            },
            ParamSpec {
                name: "limit",
                ty: "integer",
                required: false,
                description: "How many groups to list, the largest first; 50 when left out",
            },
        ],
        returns: "UsageReport",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.devices.check",
        description: "Say whether this Labby can sign in to a machine over SSH, or the fingerprint of its host key to confirm first",
        destructive: false,
        requires_admin: true,
        params: &[DEVICE_SSH],
        returns: "{ host_key, signed_in, os?, arch?, user? }",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.devices.add",
        description: "Install Labby on a machine over SSH, as a service of the SSH user, and add it as your device. Answers at once; follow it with agent_host.devices.list",
        destructive: false,
        requires_admin: true,
        params: &[
            DEVICE_NAME,
            DEVICE_SSH,
            ParamSpec {
                name: "host_key_fingerprint",
                ty: "string",
                required: false,
                description: "For a machine this Labby does not know yet: the fingerprint from agent_host.devices.check, once you compared it",
            },
        ],
        returns: "Device",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.devices.list",
        description: "List your devices: installing, ready, removing or failed, and whether they are online",
        destructive: false,
        requires_admin: true,
        params: &[],
        returns: "{ devices: Device[] }",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.devices.share",
        description: "Let a device borrow the accounts and pools you share with your machines, or stop that. Whoever uses that machine as the SSH user, and the agents there, can then use them",
        destructive: false,
        requires_admin: true,
        params: &[
            DEVICE_NAME,
            ParamSpec {
                name: "shared",
                ty: "boolean",
                required: false,
                description: "false ends it at once. Default true",
            },
            ParamSpec {
                name: "url",
                ty: "string",
                required: false,
                description: "The https:// address the device reaches this Labby at, when that is not its public one",
            },
        ],
        returns: "{ name, sharing }",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.activity.now",
        description: "Show the sessions that run now, those that wait for a person or have gone quiet first, and the agents Labby does not start for a while because they kept failing",
        destructive: false,
        requires_admin: false,
        params: &[EVERYONE, LINKED, LABBY],
        returns: "{ sessions, agents_running, agents_limit, left_alone, recording }",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.activity.report",
        description: "Show how agent chats went: turns, how long they took and why they failed, retries, tool calls, and what happened to agents, in total, over time and split by agent, account, model or person",
        destructive: false,
        requires_admin: false,
        params: &[
            SINCE,
            UNTIL,
            ParamSpec {
                name: "by",
                ty: "string",
                required: false,
                description: "What to split it by: `agent` (when left out), `account`, `model` or `person`",
            },
            ACTIVITY_ONLY,
            TOOL,
            TIME_ZONE,
            EVERYONE,
            LINKED,
            LABBY,
        ],
        returns: "ActivityReport",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.activity.sessions",
        description: "List every session, imported ones included, with its turns, failures, times and tool calls. `recorded` is false for one with no turn on record, whose numbers are not known",
        destructive: false,
        requires_admin: false,
        params: &[
            ParamSpec {
                name: "search",
                ty: "string",
                required: false,
                description: "Only sessions with this in their title, or whose id begins with it",
            },
            ParamSpec {
                name: "sort",
                ty: "string",
                required: false,
                description: "The most of this first: `recent` (when left out), `turns`, `failures`, `time`, `waited` or `tools`",
            },
            ParamSpec {
                name: "since",
                ty: "string",
                required: false,
                description: "Only what happened at or after this time or day; everything when left out",
            },
            UNTIL,
            ACTIVITY_ONLY,
            TOOL,
            TIME_ZONE,
            ParamSpec {
                name: "recorded",
                ty: "boolean",
                required: false,
                description: "Only sessions with turns on record in that time, not those that only changed in it",
            },
            ParamSpec {
                name: "limit",
                ty: "integer",
                required: false,
                description: "How many to list; 50 when left out, at most 2000",
            },
            ParamSpec {
                name: "offset",
                ty: "integer",
                required: false,
                description: "How many to skip",
            },
            EVERYONE,
            LINKED,
            LABBY,
        ],
        returns: "{ items, total, recorded, offset, recording }",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.activity.session",
        description: "Show the newest turns of one session, each with its tools, tokens and why it failed, and what happened to its agent",
        destructive: false,
        requires_admin: false,
        params: &[
            ParamSpec {
                name: "session",
                ty: "string",
                required: true,
                description: "Session id from agent_host.activity.sessions",
            },
            EVERYONE,
            LABBY,
        ],
        returns: "SessionReport",
        output_schema: None,
    },
    ActionSpec {
        name: "agent_host.devices.remove",
        description: "Close your connections to a device and remove the Labby installed there. Chats and accounts on it stay",
        destructive: true,
        requires_admin: true,
        params: &[
            DEVICE_NAME,
            ParamSpec {
                name: "forget",
                ty: "boolean",
                required: false,
                description: "Only forget it here, for a machine that is gone",
            },
        ],
        returns: "Device",
        output_schema: None,
    },
];

const MACHINE: ParamSpec = ParamSpec {
    name: "machine",
    ty: "string",
    required: true,
    description: "The machine's name: letters, digits, dots, dashes and underscores",
};

/// What a bound surface supplies: the verified owner, the account store and
/// the linked Labbys the owner can reach, or why they cannot reach any.
#[derive(Clone)]
pub struct AgentHostDispatchContext {
    /// The verified principal acting.
    pub owner: OwnerId,
    /// The installation's accounts.
    pub accounts: Arc<Accounts>,
    /// The sign-in behind `owner`, unless it is the installation's own token.
    pub made_by: Option<MadeBy>,
    /// The installation's relay, once it started.
    pub relay: Option<Arc<relay::Relay>>,
    /// The caller's way to linked Labbys.
    pub links: Result<peers::Links, ToolError>,
    /// Stands for the caller in that host's log.
    pub actor: Option<Arc<str>>,
    /// What the caller may see of token use.
    pub caller: usage::UsageCaller,
    /// The machines this Labby installed itself on.
    pub devices: Result<devices::Devices, ToolError>,
    /// The agent host, for the actions that [`needs_host`] names.
    pub host: Option<LabbyHost>,
}

/// Whether an action works on the agent host's sessions.
#[must_use]
pub fn needs_host(action: &str) -> bool {
    action.starts_with("agent_host.chats.") || action == MOVE_SESSION
}

/// Dispatch an account action for a bound owner.
pub async fn dispatch(
    context: &AgentHostDispatchContext,
    action: &str,
    params: Value,
) -> Result<Value, ToolError> {
    // A verified, bound action may start account/provider/relay effects that
    // have no complete terminal receipt. Withdraw idle proof before dispatch.
    if action.starts_with("agent_host.")
        && !matches!(action, "agent_host.accounts.list" | "agent_host.pools.list")
    {
        withdraw_account_idle();
        withdraw_relay_idle();
    }
    let accounts = &context.accounts;
    let owner = &context.owner;
    match action {
        "help" | "schema" => dispatch_unbound(action, params).await,
        "agent_host.accounts.list" => {
            let provider = optional_str(&params, "provider")?
                .map(provider)
                .transpose()?;
            to_json(accounts.list(owner, provider).await.map_err(tool_error)?)
        }
        "agent_host.chats.list" => {
            let (host, provider, account) = chats_of(context, &params).await?;
            let cursor = optional_str(&params, "cursor")?;
            let limit = match params.get("limit").filter(|limit| !limit.is_null()) {
                None => 100,
                // Zero is refused with the rest that is out of range.
                Some(limit) => limit
                    .as_u64()
                    .and_then(|limit| usize::try_from(limit).ok())
                    .unwrap_or(0),
            };
            let page = host.list_chats(owner, provider, &account, cursor, limit);
            to_json(page.await.map_err(tool_error)?)
        }
        "agent_host.chats.import" => {
            let ids = params.get("ids").cloned().unwrap_or_default();
            let ids: Vec<String> =
                serde_json::from_value(ids).map_err(|_| ToolError::InvalidParam {
                    message: format!("ids must be a list of 1 to {MAX_CHATS} chat ids"),
                    param: "ids".into(),
                })?;
            let (host, provider, account) = chats_of(context, &params).await?;
            let results = host.import_chats(owner, provider, &account, ids);
            Ok(json!({ "results": results.await.map_err(tool_error)? }))
        }
        "agent_host.accounts.sign_in" => {
            let wanted = sign_in_for(&params)?;
            to_json(accounts.sign_in(owner, wanted).await.map_err(tool_error)?)
        }
        "agent_host.accounts.sign_in_finish" => {
            let code = optional_str(&params, "code")?.map(SecretValue::new);
            let sign_in = require_str(&params, "sign_in_id")?;
            to_json(
                accounts
                    .finish_sign_in(owner, sign_in, code)
                    .await
                    .map_err(tool_error)?,
            )
        }
        "agent_host.accounts.sign_in_cancel" => {
            accounts.cancel_sign_in(owner, require_str(&params, "sign_in_id")?);
            Ok(json!({ "cancelled": true }))
        }
        "agent_host.accounts.add" => {
            let label = require_str(&params, "label")?;
            let token = optional_str(&params, "token")?;
            if machine_login(&params)? {
                if token.is_some() {
                    return Err(ToolError::InvalidParam {
                        message: "this machine's own login takes no token".into(),
                        param: "token".into(),
                    });
                }
                let provider = provider(require_str(&params, "provider")?)?;
                let account = accounts
                    .add_machine_login(owner, provider, label)
                    .await
                    .map_err(tool_error)?;
                return Ok(json!({ "account": account }));
            }
            match provider(require_str(&params, "provider")?)? {
                ProviderKind::Claude => {
                    let token = token.ok_or_else(|| ToolError::MissingParam {
                        message: "a Claude account needs the token `claude setup-token` prints"
                            .into(),
                        param: "token".into(),
                    })?;
                    let token = claude_token(token).await?;
                    let account = accounts
                        .add_claude(owner, label, token)
                        .await
                        .map_err(tool_error)?;
                    Ok(json!({ "account": account }))
                }
                ProviderKind::Codex => {
                    if token.is_some() {
                        return Err(ToolError::InvalidParam {
                            message: "Codex accounts take no token; sign in with the returned login command".into(),
                            param: "token".into(),
                        });
                    }
                    let (account, login) =
                        accounts.add_codex(owner, label).await.map_err(tool_error)?;
                    Ok(json!({ "account": account, "login": login }))
                }
                ProviderKind::Custom(_) => unreachable!("provider() takes only claude or codex"),
            }
        }
        "agent_host.accounts.remove" => to_json(
            accounts
                .remove(owner, &account_id(&params)?)
                .await
                .map_err(tool_error)?,
        ),
        "agent_host.accounts.set_default" => to_json(
            accounts
                .set_default(owner, &account_id(&params)?)
                .await
                .map_err(tool_error)?,
        ),
        "agent_host.accounts.check" => to_json(
            accounts
                .check(owner, &account_id(&params)?)
                .await
                .map_err(tool_error)?,
        ),
        "agent_host.accounts.usage" => to_json(
            accounts
                .usage(owner, &account_id(&params)?)
                .await
                .map_err(tool_error)?,
        ),
        "agent_host.accounts.login" => to_json(
            accounts
                .codex_login(owner, &account_id(&params)?)
                .await
                .map_err(tool_error)?,
        ),
        MOVE_SESSION => moves::move_session(context, &params).await,
        "agent_host.sessions.moves" => moves::list(owner, &params),
        "agent_host.webhooks.open" => {
            let automation = require_str(&params, "automation")?;
            let trigger = require_str(&params, "trigger_id")?;
            let webhooks = installation_webhooks().ok_or_else(|| ToolError::Sdk {
                sdk_kind: "service_unavailable".into(),
                message: "the agent host is not running, so webhooks cannot be opened; Labby's log says why".into(),
            })?;
            let opened = webhooks
                .open(owner, automation, trigger)
                .await
                .map_err(tool_error)?;
            Ok(json!({
                "path": format!("/webhooks/{}", opened.address),
                "key": opened.key.expose(),
            }))
        }
        "agent_host.pools.list" => to_json(accounts.pools(owner).await.map_err(tool_error)?),
        "agent_host.pools.create" => {
            let label = require_str(&params, "label")?;
            let ids = account_ids(&params)?.ok_or_else(|| ToolError::MissingParam {
                message: "a pool needs the ids of its accounts".into(),
                param: "account_ids".into(),
            })?;
            to_json(
                accounts
                    .create_pool(owner, label, ids)
                    .await
                    .map_err(tool_error)?,
            )
        }
        "agent_host.pools.update" => {
            let change = PoolChange {
                label: optional_str(&params, "label")?.map(str::to_owned),
                accounts: account_ids(&params)?,
                active: optional_str(&params, "active")?.map(AccountId::new),
                switch_at_limit: optional_bool(&params, "switch_at_limit")?,
            };
            to_json(
                accounts
                    .update_pool(owner, &pool_id(&params)?, change)
                    .await
                    .map_err(tool_error)?,
            )
        }
        "agent_host.pools.remove" => to_json(
            accounts
                .remove_pool(owner, &pool_id(&params)?)
                .await
                .map_err(tool_error)?,
        ),
        shared if shared.starts_with("agent_host.relay.") => {
            relay::dispatch(context, shared, &params).await
        }
        "agent_host.peers.sign_in" => {
            let name = require_str(&params, "upstream")?;
            context.links.clone()?.sign_in(name).await
        }
        "agent_host.peers.sign_out" => {
            let name = require_str(&params, "upstream")?;
            context.links.clone()?.sign_out(name).await
        }
        usage::REPORT => usage::report(context, &params).await,
        known if activity::is_open(known) => activity::dispatch(context, known, &params).await,
        device if device.starts_with("agent_host.devices.") => {
            let taken = async |name: &str| match &context.links {
                Ok(links) => links.has(name).await,
                Err(_) => false,
            };
            let devices = context.devices.clone()?;
            if device == "agent_host.devices.share" {
                return share_with_device(context, &devices, &params).await;
            }
            let labby = |name: &str| devices.labbys(owner).remove(name);
            let before = params["name"].as_str().and_then(labby);
            let mut answer = devices.dispatch(owner, device, &params, taken).await?;
            let Some(relay) = &context.relay else {
                return Ok(answer);
            };
            sharing::end_for_two(&devices, relay).await;
            match device {
                "agent_host.devices.list" => {
                    // The devices are worth showing without it.
                    let told = sharing::describe(&devices, relay, owner, &mut answer).await;
                    if let Err(error) = told {
                        tracing::warn!(
                            service = SERVICE,
                            kind = error.kind(),
                            "cannot tell which devices borrow accounts"
                        );
                    }
                }
                "agent_host.devices.add" => {
                    // Under another SSH name only its setup tells that it is a
                    // machine somebody else here has.
                    let (devices, relay) = (devices.clone(), Arc::clone(relay));
                    let owner = owner.clone();
                    let name = require_str(&params, "name")?.to_owned();
                    drop(tokio::spawn(async move {
                        devices.settled(&owner, &name).await;
                        sharing::end_for_two(&devices, &relay).await;
                    }));
                }
                "agent_host.devices.remove" => {
                    let name = require_str(&params, "name")?;
                    sharing::stop(relay, owner, name, before.as_deref(), "its owner removed the device")
                        .await
                        .map_err(|error| ToolError::Sdk {
                            sdk_kind: error.kind().to_owned(),
                            message: format!(
                                "`{name}` is being removed, but it may still borrow accounts: remove it with agent_host.relay.remove as well ({})",
                                error.user_message()
                            ),
                        })?;
                }
                _ => {}
            }
            Ok(answer)
        }
        unknown => Err(unknown_action(unknown)),
    }
}

/// `agent_host.devices.share`: let a device borrow, or stop that.
async fn share_with_device(
    context: &AgentHostDispatchContext,
    devices: &devices::Devices,
    params: &Value,
) -> Result<Value, ToolError> {
    let (owner, name) = (&context.owner, require_str(params, "name")?);
    let relay = relay::started(context)?;
    if optional_bool(params, "shared")?.unwrap_or(true) {
        let (made_by, url) = (context.made_by.clone(), optional_str(params, "url")?);
        return sharing::start(devices, relay, owner, made_by, name, url).await;
    }
    let labby = devices.labbys(owner).remove(name);
    let reason = "its owner stopped sharing accounts with this device";
    let was = sharing::stop(relay, owner, name, labby.as_deref(), reason).await?;
    Ok(json!({ "name": name, "sharing": null, "stopped": was }))
}

fn machine_login(params: &Value) -> Result<bool, ToolError> {
    match params.get("machine_login") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(wanted)) => Ok(*wanted),
        Some(_) => Err(ToolError::InvalidParam {
            message: "machine_login must be true or false".into(),
            param: "machine_login".into(),
        }),
    }
}

fn pool_id(params: &Value) -> Result<AccountId, ToolError> {
    require_str(params, "pool_id").map(AccountId::new)
}

fn account_ids(params: &Value) -> Result<Option<Vec<AccountId>>, ToolError> {
    let Some(ids) = params.get("account_ids") else {
        return Ok(None);
    };
    serde_json::from_value(ids.clone())
        .map(Some)
        .map_err(|_| ToolError::InvalidParam {
            message: "parameter `account_ids` must be a list of account ids".into(),
            param: "account_ids".into(),
        })
}

/// Which account a sign-in is for: an existing one, or a new one's provider
/// and name.
fn sign_in_for(params: &Value) -> Result<SignInFor, ToolError> {
    if optional_str(params, "account_id")?.is_none() {
        return Ok(SignInFor::New {
            provider: provider(require_str(params, "provider")?)?,
            label: require_str(params, "label")?.to_owned(),
            chatgpt: match optional_str(params, "method")? {
                None | Some("program") => false,
                Some("chatgpt") => true,
                Some(_) => {
                    return Err(ToolError::InvalidParam {
                        message: "method must be program or chatgpt".into(),
                        param: "method".into(),
                    });
                }
            },
        });
    }
    if ["provider", "label", "method"]
        .iter()
        .any(|name| params.get(name).is_some_and(|value| !value.is_null()))
    {
        return Err(ToolError::InvalidParam {
            message: "give account_id for an account you have, or provider and label for a new one"
                .into(),
            param: "account_id".into(),
        });
    }
    Ok(SignInFor::Existing(account_id(params)?))
}

/// Registry fallback with no bound owner: `help` and `schema` only.
pub async fn dispatch_unbound(action: &str, params: Value) -> Result<Value, ToolError> {
    match action {
        "help" => Ok(help_payload(SERVICE, ACTIONS)),
        "schema" => action_schema(ACTIONS, require_str(&params, "action")?),
        known if ACTIONS.iter().any(|spec| spec.name == known) => Err(ToolError::Forbidden {
            message: "agent host actions need a verified owner".into(),
            required_scopes: Vec::new(),
        }),
        unknown => Err(unknown_action(unknown)),
    }
}

static ACCOUNTS: OnceCell<Arc<Accounts>> = OnceCell::const_new();
static ACCOUNT_STARTUP: startup::StartupOwner = startup::StartupOwner::new();

/// The installation's accounts, opened once under `<root>/agent-host/`, so a
/// change to who may use the machine's login needs a restart.
pub async fn installation_accounts(
    preferences: &AgentHostPreferences,
) -> Result<Arc<Accounts>, ToolError> {
    installation_accounts_under_startup(preferences, None).await
}

async fn installation_accounts_under_startup(
    preferences: &AgentHostPreferences,
    admitted: Option<labby_agent_host::host::UpdateLease>,
) -> Result<Arc<Accounts>, ToolError> {
    let owners = preferences.machine_login_owners.clone();
    let opened = ACCOUNT_STARTUP
        .ensure(
            || ACCOUNTS.get().is_some(),
            || {
                let admitted = match admitted {
                    Some(lease) => Some(lease),
                    None => enter_installation_startup()?,
                };
                Ok(async move {
                    let _admitted = admitted;
                    ACCOUNTS
                        .get_or_try_init(|| async {
                            tokio::task::spawn_blocking(move || {
                                let paths = crate::installation::InstallationPaths::resolve()
                                    .map_err(open_failed)?;
                                paths.prepare_root().map_err(open_failed)?;
                                open_accounts(&paths.root().join("agent-host"), &owners)
                            })
                            .await
                            .map_err(|_| open_failed("the work broke off"))?
                        })
                        .await
                        .map(|_| ())
                })
            },
        )
        .await;
    if opened.is_err() {
        withdraw_host_idle();
        withdraw_relay_idle();
    }
    opened?;
    ACCOUNTS
        .get()
        .cloned()
        .ok_or_else(|| open_failed("account initialization was unavailable"))
}

/// The installation's session index, opened once.
async fn installation_sessions() -> Result<SqliteSessionStore, ToolError> {
    static SESSIONS: OnceCell<SqliteSessionStore> = OnceCell::const_new();
    SESSIONS
        .get_or_try_init(|| async {
            let sealer = installation_sealer().await?;
            tokio::task::spawn_blocking(|| {
                let paths =
                    crate::installation::InstallationPaths::resolve().map_err(host_failed)?;
                let database = paths.root().join("agent-host").join("sessions.sqlite3");
                #[cfg(unix)]
                crate::dispatch::helpers::create_db_file_0600(&database);
                SqliteSessionStore::open_at(&database)
                    .map(|store| store.with_sealer(sealer))
                    .map_err(|error| host_failed(error.with_advice()))
            })
            .await
            .map_err(|_| host_failed("the work broke off"))?
        })
        .await
        .cloned()
}

static USAGE: OnceCell<Usage> = OnceCell::const_new();

/// The record of token use, started once. It goes on when its file fails.
async fn installation_usage(preferences: &AgentHostPreferences) -> Result<Usage, ToolError> {
    withdraw_account_idle();
    USAGE
        .get_or_try_init(|| async {
            let accounts = installation_accounts(preferences).await?;
            let (folder, machine) = tokio::task::spawn_blocking(|| {
                let paths =
                    crate::installation::InstallationPaths::resolve().map_err(open_failed)?;
                let machine =
                    crate::installation::identity::installation_id(&paths).map_err(open_failed)?;
                Ok::<_, ToolError>((paths.root().join("agent-host"), machine))
            })
            .await
            .map_err(open_failed)??;
            Ok(Usage::start(&folder, &machine, Some(accounts)).await)
        })
        .await
        .cloned()
}

/// Call `open` until it works, waiting twice as long after each failure.
async fn keep_trying<T, F: Future<Output = Result<T, ToolError>>>(open: impl Fn() -> F) -> T {
    let mut wait = std::time::Duration::from_secs(5);
    loop {
        tokio::time::sleep(wait).await;
        match open().await {
            Ok(opened) => return opened,
            Err(error) => tracing::debug!(service = SERVICE, kind = error.kind(), "still failing"),
        }
        wait = (wait * 2).min(std::time::Duration::from_mins(10));
    }
}

/// Provider events the host has not read yet; adapters wait when it is full.
const PROVIDER_EVENT_BUFFER: usize = 256;
/// How long a shutdown waits for the replies it cuts off to be written down.
const SAVE_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

/// The installation's agent host, its agents' Labby MCP tokens, the runtime
/// that owns its adapters, the scheduler of its automations, the handle that
/// closes its terminals, and its webhooks.
type InstallationHost = (
    LabbyHost,
    Option<Arc<mcp_tokens::AgentMcpTokens>>,
    Arc<AcpProviderRuntime>,
    Option<tokio::task::JoinHandle<()>>,
    Arc<dyn Webhooks>,
);
static HOST: OnceCell<InstallationHost> = OnceCell::const_new();

static HOST_STARTUP: startup::StartupOwner = startup::StartupOwner::new();

type DrainOwner = Arc<dyn labby_runtime::RuntimeDrainSource>;

struct HostUpdateAdmissions {
    agent_host: Option<DrainOwner>,
    terminals: Option<DrainOwner>,
    automations: Option<DrainOwner>,
    relay: Option<DrainOwner>,
}
static UPDATE_DRAIN_GATE: std::sync::OnceLock<HostUpdateAdmissions> = std::sync::OnceLock::new();

pub(crate) fn set_update_drain_gate(gate: Arc<crate::update_drain::DrainGate>) {
    let _ = UPDATE_DRAIN_GATE.get_or_init(|| {
        use crate::update_drain::DrainSource;
        HostUpdateAdmissions {
            agent_host: gate.runtime_source(DrainSource::AgentHost),
            terminals: gate.runtime_source(DrainSource::Terminals),
            automations: gate.runtime_source(DrainSource::Automations),
            relay: gate.runtime_source(DrainSource::Relay),
        }
    });
}

fn enter_installation_startup() -> Result<Option<labby_agent_host::host::UpdateLease>, ToolError> {
    UPDATE_DRAIN_GATE
        .get()
        .map(|admissions| {
            admissions
                .agent_host
                .as_ref()
                .and_then(|owner| owner.enter())
                .map(labby_agent_host::host::UpdateLease::new)
                .ok_or_else(|| ToolError::Sdk {
                    sdk_kind: "service_unavailable".into(),
                    message: "agent host update admission is closed".into(),
                })
        })
        .transpose()
}

fn update_admission(owner: Option<DrainOwner>) -> labby_agent_host::host::UpdateAdmission {
    Arc::new(move || {
        owner
            .as_ref()?
            .enter()
            .map(labby_agent_host::host::UpdateLease::new)
    })
}

fn withdraw(owner: &Option<DrainOwner>) {
    if let Some(owner) = owner {
        owner.mark_unknown();
    }
}

fn withdraw_account_idle() {
    if let Some(owners) = UPDATE_DRAIN_GATE.get() {
        withdraw(&owners.agent_host);
    }
}

pub(crate) fn withdraw_host_idle() {
    if let Some(owners) = UPDATE_DRAIN_GATE.get() {
        withdraw(&owners.agent_host);
        withdraw(&owners.terminals);
        withdraw(&owners.automations);
    }
}

pub(crate) fn withdraw_relay_idle() {
    if let Some(owners) = UPDATE_DRAIN_GATE.get() {
        withdraw(&owners.relay);
    }
}

pub(crate) fn withdraw_relay_use() {
    withdraw_account_idle();
    withdraw_relay_idle();
}

fn idle_session_inventory(root: &Path) -> bool {
    [
        "sessions.sqlite3",
        "sessions.sqlite3-wal",
        "sessions.sqlite3-shm",
        "sessions.sqlite3-journal",
        "devices.json",
        "usage.sqlite3",
        "usage.sqlite3-wal",
        "usage.sqlite3-shm",
        "usage.sqlite3-journal",
        "usage-waiting.json",
        // A moved or interrupted session may have durable work even when
        // the local session index is absent.
        "unfinished-moves.json",
        "incoming",
        "moved",
        "workspaces",
    ]
    .iter()
    .all(|name| {
        matches!(
            std::fs::symlink_metadata(root.join("agent-host").join(name)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        )
    })
}

/// Only the successful relay startup (which owns account initialization) can
/// publish the unused-host census. Sticky unknown defeats any racing later use.
async fn account_idle_census(accounts: &Accounts) -> bool {
    let empty = matches!(accounts.relay_inventory_empty().await, Ok(true));
    let local = crate::installation::InstallationPaths::resolve()
        .is_ok_and(|paths| idle_session_inventory(paths.root()));
    if !empty || !local || HOST.get().is_some() || USAGE.get().is_some() {
        withdraw_host_idle();
        withdraw_relay_idle();
        return false;
    }
    let Some(owners) = UPDATE_DRAIN_GATE.get() else {
        return false;
    };
    for owner in [&owners.agent_host, &owners.terminals, &owners.automations]
        .into_iter()
        .flatten()
    {
        if owner.baseline_known() {
            owner.mark_accounted();
        }
    }
    true
}

/// Candidate-only census before application admission opens. The caller
/// obtained the exact still-held recovery proof from the quarantined gate;
/// never initialize/migrate the accounts or start an external worker here.
#[cfg(unix)]
pub(crate) fn qualify_candidate_idle(
    paths: &crate::installation::InstallationPaths,
    proof: &crate::durable_state::CandidateRecoveryProof,
) -> bool {
    let database = paths.root().join("agent-host/accounts.sqlite3");
    let empty = proof.owners_live()
        && proof.storage_verified()
        && proof.covers_existing_file(&database)
        && idle_session_inventory(paths.root())
        && HOST.get().is_none()
        && USAGE.get().is_none()
        && ACCOUNTS.get().is_none()
        && immutable_account_inventory_empty(&database);
    if !empty {
        withdraw_host_idle();
        withdraw_relay_idle();
        return false;
    }
    let Some(owners) = UPDATE_DRAIN_GATE.get() else {
        return false;
    };
    let sources = [
        &owners.agent_host,
        &owners.terminals,
        &owners.automations,
        &owners.relay,
    ];
    if !sources
        .iter()
        .all(|owner| owner.as_ref().is_some_and(|o| o.baseline_known()))
    {
        return false;
    }
    sources
        .into_iter()
        .all(|owner| owner.as_ref().is_some_and(|o| o.mark_accounted()))
}

/// Immutable mode never creates a journal or shared-memory file. Refuse any
/// existing sidecar instead of ignoring its contents, any alias, or a large
/// account file whose bounded metadata census is not qualified here.
#[cfg(unix)]
fn immutable_account_inventory_empty(database: &Path) -> bool {
    use rusqlite::{Connection, OpenFlags};
    let Some(parent) = database.parent() else {
        return false;
    };
    let no_sidecars = || {
        [
            "accounts.sqlite3-wal",
            "accounts.sqlite3-shm",
            "accounts.sqlite3-journal",
        ]
        .iter()
        .all(|name| {
            matches!(std::fs::symlink_metadata(parent.join(name)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        })
    };
    let qualified_file = || {
        std::fs::symlink_metadata(database)
            .is_ok_and(|m| m.is_file() && m.len() > 0 && m.len() <= 32 * 1024 * 1024)
            && std::fs::canonicalize(database).is_ok_and(|canonical| canonical == database)
    };
    if !no_sidecars() || !qualified_file() {
        return false;
    }
    let Ok(mut uri) = url::Url::from_file_path(database) else {
        return false;
    };
    uri.set_query(Some("immutable=1&mode=ro"));
    let Ok(db) = Connection::open_with_flags(
        uri.as_str(),
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW
            | OpenFlags::SQLITE_OPEN_URI,
    ) else {
        return false;
    };
    if db
        .busy_timeout(std::time::Duration::from_millis(50))
        .is_err()
        || db.pragma_update(None, "trusted_schema", false).is_err()
    {
        return false;
    }
    let empty = matches!(Accounts::relay_inventory_empty_in(&db), Ok(true));
    drop(db);
    empty && no_sidecars() && qualified_file()
}

fn account_relay_idle() {
    if let Some(owner) = UPDATE_DRAIN_GATE.get().and_then(|o| o.relay.as_ref())
        && owner.baseline_known()
    {
        owner.mark_accounted();
    }
}

fn settle_idle_relay() {
    if let Some(owner) = UPDATE_DRAIN_GATE.get().and_then(|o| o.relay.as_ref()) {
        owner.mark_shutdown_settled();
    }
}

fn settle_idle_host() {
    if let Some(owners) = UPDATE_DRAIN_GATE.get() {
        for owner in [&owners.agent_host, &owners.terminals, &owners.automations]
            .into_iter()
            .flatten()
        {
            owner.mark_shutdown_settled();
        }
    }
}

/// The installation's agent host, started on first use under
/// `<root>/agent-host/` with the adapters `preferences` names. Later calls
/// return the same host, so a configuration change needs a restart.
pub async fn installation_host(
    preferences: &AgentHostPreferences,
    tokens: Option<Arc<mcp_tokens::AgentMcpTokens>>,
    gate: automations::AdministratorGate,
) -> Result<(LabbyHost, Option<Arc<mcp_tokens::AgentMcpTokens>>), ToolError> {
    let preferences = preferences.clone();
    HOST_STARTUP
        .ensure(
            || HOST.get().is_some(),
            || {
                let admitted = enter_installation_startup()?;
                // Once the host is initialized, provider/terminal/scheduler
                // work can occur without complete durable exit evidence.
                withdraw_host_idle();
                Ok(async move {
                    initialize_installation_host(&preferences, tokens, gate, admitted).await
                })
            },
        )
        .await?;
    HOST.get()
        .map(|(host, tokens, runtime, ..)| {
            take_acp_v2(host, runtime);
            (host.clone(), tokens.clone())
        })
        .ok_or_else(|| host_failed("installation initialization was unavailable"))
}

async fn initialize_installation_host(
    preferences: &AgentHostPreferences,
    tokens: Option<Arc<mcp_tokens::AgentMcpTokens>>,
    gate: automations::AdministratorGate,
    admitted: Option<labby_agent_host::host::UpdateLease>,
) -> Result<(), ToolError> {
    HOST.get_or_try_init(|| async {
        let accounts = installation_accounts_under_startup(preferences, admitted.clone()).await?;
        let store = installation_sessions().await?;
        let defaults = ProviderConfig::default();
        let mut agents = labby_agent_host::host::default_agents();
        let mut custom = std::collections::BTreeMap::new();
        for (provider, agent) in &preferences.agents {
            let name = provider.as_str();
            let label = agent.label.as_deref().unwrap_or(name);
            let description = agent
                .description
                .clone()
                .unwrap_or_else(|| format!("{label} over ACP"));
            agents.extend(labby_agent_host::host::agent_info(
                *provider,
                label,
                &description,
            ));
            custom.insert(
                name.to_owned(),
                labby_agent_host::provider::LaunchSpec {
                    command: agent.command.clone(),
                    args: agent.args.clone(),
                    env: agent.env.clone(),
                },
            );
        }
        let config = ProviderConfig {
            claude: preferences
                .claude
                .clone()
                .unwrap_or(defaults.claude.clone()),
            codex: preferences.codex.clone().unwrap_or(defaults.codex.clone()),
            custom,
            acp_v2: preferences.acp_v2,
            ..defaults
        };
        let (events, received) = tokio::sync::mpsc::channel(PROVIDER_EVENT_BUFFER);
        let mut runtime = AcpProviderRuntime::new(config, events.clone());
        if let Some(admissions) = UPDATE_DRAIN_GATE.get() {
            runtime = runtime.with_update_admission(update_admission(admissions.agent_host.clone()));
        }
        let runtime = Arc::new(runtime.with_accounts(Accounts::clone(&accounts)));
        let usage = installation_usage(preferences).await;
        let host = Host::with_agents(
            preferences.limits(),
            agents,
            store.clone(),
            Arc::clone(&runtime),
            accounts,
            AcpMapper::new(events),
        );
        if let Some(admissions) = UPDATE_DRAIN_GATE.get() {
            host.set_update_admission(update_admission(admissions.terminals.clone()), update_admission(admissions.automations.clone()));
        }
        for (provider, agent) in &preferences.agents {
            if let Some(sign_in) = &agent.sign_in {
                host.set_sign_in(*provider, sign_in.clone());
            }
        }
        offer_settings(&host, &runtime, preferences.acp_v2);
        match usage {
            Ok(usage) => host.set_usage(usage),
            // Chats do not wait for it.
            Err(error) => {
                tracing::error!(
                    service = SERVICE,
                    kind = error.kind(),
                    %error,
                    "token use is not recorded, because its record could not be opened; Labby keeps trying"
                );
                let host = host.clone();
                let preferences = preferences.clone();
                drop(tokio::spawn(async move {
                    host.set_usage(keep_trying(|| installation_usage(&preferences)).await);
                    tracing::info!(service = SERVICE, "token use is recorded again");
                }));
            }
        }
        // Agents get Labby's tools only where it can give them a token.
        if let Some(tokens) = &tokens {
            host.set_mcp_tokens(tokens.clone());
        }
        if let Ok(paths) = crate::installation::InstallationPaths::resolve() {
            host.set_session_workspaces(paths.root().join("agent-host").join("workspaces"));
            moves::remember_in(&paths.root().join("agent-host"));
            host.set_private_folder(paths.root().to_owned());
        }
        if let Some(keeper) = gate.keeper() {
            host.set_keeper(Arc::new(keeper));
        }
        // Without its automations the host still serves chats, and says to its
        // clients that it has none.
        let gate: Arc<dyn labby_agent_host::host::OwnerGate> = Arc::new(gate);
        let scheduler = host.start_automations(store, Arc::clone(&gate)).await;
        let scheduler = scheduler.inspect_err(|error| {
            tracing::error!(service = SERVICE, kind = error.kind(), error = %error, "agent host automations could not be loaded and do not run");
        }).ok();
        // Its tasks end when the host is dropped, which is never while Labby runs.
        drop(host.run_provider_events(received));
        drop(host.run_reaper());
        drop(host.run_looks(gate));
        let webhooks: Arc<dyn Webhooks> = Arc::new(host.clone());
        Ok((host, tokens, runtime, scheduler, webhooks))
    })
    .await
    .map(|_| ())
}

/// Whether to offer ACP v2, as another Labby last said and the host has not
/// heard yet: it can start later, from preferences that are older.
static ACP_V2_TAKEN: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);

fn take_acp_v2(host: &LabbyHost, runtime: &AcpProviderRuntime) {
    let taken = ACP_V2_TAKEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if let Some(offer) = taken {
        runtime.offer_acp_v2(offer);
        host.settings_changed(serde_json::Map::from_iter([(ACP_V2.into(), offer.into())]));
    }
}

/// The installation's own settings, as far as Labbys share them.
fn installation_settings() -> Result<shared_settings::SharedSettings, ToolError> {
    let file = crate::config::config_toml_path().map_err(|error| ToolError::Sdk {
        sdk_kind: "internal_error".into(),
        message: format!("cannot find config.toml: {error:#}"),
    })?;
    let offer = |offer| {
        *ACP_V2_TAKEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(offer);
        if let Some((host, _, runtime, ..)) = HOST.get() {
            take_acp_v2(host, runtime);
        }
    };
    let settings = shared_settings::SharedSettings::new(file, Arc::new(offer));
    Ok(settings.with_followed(Arc::new(crate::config::followed::set)))
}

/// The webhooks of the installation's agent host, once that runs.
pub fn installation_webhooks() -> Option<&'static Arc<dyn Webhooks>> {
    HOST.get().map(|(.., webhooks)| webhooks)
}

/// What shows the artifacts that a Code Mode run saves beside the chat of the
/// agent that runs it, by the id of the access token it called with. `None`
/// when no hosted agent holds that token.
pub fn artifact_saved(token: &str) -> Option<(SessionId, labby_codemode::ArtifactSaved)> {
    let (host, tokens, ..) = HOST.get()?;
    let tokens = Arc::clone(tokens.as_ref()?);
    let session = tokens.session_of(token)?;
    let (dispatcher, token) = (host.dispatcher(), token.to_owned());
    let saved = move |folder: &Path, path: &str, kind: &str| {
        // The agent can have stopped, and its session's id can be another's now.
        if let Some(session) = tokens.session_of(&token) {
            dispatcher.show_saved(&session, folder, path, kind);
        }
    };
    Some((session, Arc::new(saved)))
}

/// Whether the access token `token` is held by an agent that an administrator
/// started. Such a token carries no `lab:admin`, yet its agent works with the
/// servers that the administrator set up.
pub fn is_administrators_agent(token: &str) -> bool {
    HOST.get()
        .and_then(|(_, tokens, ..)| tokens.as_ref())
        .is_some_and(|tokens| tokens.is_administrators(token))
}

/// Let clients turn ACP v2 on and off, for the agents that start from then on,
/// and keep it in `config.toml`. Every client has `lab:admin`, as that needs.
fn offer_settings(
    host: &Host<SqliteSessionStore, Arc<AcpProviderRuntime>, Arc<Accounts>, AcpMapper>,
    runtime: &Arc<AcpProviderRuntime>,
    acp_v2: bool,
) {
    let settings = serde_json::from_value(json!({
        "schema": {"type": "object", "properties": {ACP_V2: {
            "type": "boolean",
            "title": "Offer ACP v2",
            "description": "Speak version 2 of the Agent Client Protocol, a draft, with agents that take it. Counts for agents that start from now on.",
            "default": true,
        }}},
        "values": {ACP_V2: acp_v2},
    }));
    let Ok(settings) = settings else {
        return;
    };
    let runtime = Arc::clone(runtime);
    host.set_settings(settings, move |change| {
        let Some(offer) = change.get(ACP_V2).and_then(Value::as_bool) else {
            return Ok(());
        };
        crate::config::followed::may_change(&[crate::config::followed::ACP_V2])
            .map_err(|error| error.user_message().to_owned())?;
        let path = crate::config::config_toml_path().map_err(|error| format!("{error:#}"))?;
        let key = format!("agent_host.{ACP_V2}");
        let patch = ConfigScalarPatch::new(key, ConfigScalarValue::Bool(offer));
        let outcome = crate::config::patch_config_scalars(&path, &[patch])
            .map_err(|error| format!("{error:#}"))?;
        if let Some(warning) = outcome.maintenance_warning {
            tracing::warn!(
                service = SERVICE,
                warning,
                "config.toml was written, but its backups need a look"
            );
        }
        runtime.offer_acp_v2(offer);
        Ok(())
    });
}

/// The host setting that offers agents ACP v2, as `config.toml` names it too.
const ACP_V2: &str = "acp_v2";

/// Start the installation's agent host if it was ever used, so its automations
/// run without anyone connected.
pub async fn resume_installation_host(
    preferences: &AgentHostPreferences,
    tokens: Option<Arc<mcp_tokens::AgentMcpTokens>>,
    gate: automations::AdministratorGate,
) {
    let used = crate::installation::InstallationPaths::resolve()
        .is_ok_and(|paths| paths.root().join("agent-host/sessions.sqlite3").is_file());
    if used && let Err(error) = installation_host(preferences, tokens, gate).await {
        tracing::warn!(service = SERVICE, error = %error, "automations wait until a client connects");
    }
}

/// Stop the installation host's adapters, its terminals and what either
/// started, if the host was started. Serve calls this on shutdown, also because
/// each adapter runs in its own process group: a signal sent to Labby alone or
/// from a terminal does not reach it. Each adapter gets the runtime's shutdown
/// grace to exit before it is killed.
pub async fn shutdown_installation_host() {
    // Host initialization may need the account store, so join it before closing
    // account admission. No cancellation of active migrations or replay.
    let host_join = HOST_STARTUP.close_and_join().await;
    if let Err(error) = &host_join {
        tracing::warn!(
            service = SERVICE,
            kind = error.kind(),
            "agent host startup did not settle cleanly"
        );
    }
    let account_join = ACCOUNT_STARTUP.close_and_join().await;
    if let Err(error) = &account_join {
        tracing::warn!(
            service = SERVICE,
            kind = error.kind(),
            "agent host account startup did not settle cleanly"
        );
    }
    if host_join.is_ok()
        && account_join.is_ok()
        && HOST.get().is_none()
        && USAGE.get().is_none()
        && ACCOUNTS.get().is_some()
    {
        settle_idle_host();
    } else {
        withdraw_host_idle();
    }
    if let Some((host, _, runtime, scheduler, _)) = HOST.get() {
        let dispatcher = host.dispatcher();
        // What is due now waits for the next start.
        if let Some(scheduler) = scheduler {
            scheduler.abort();
        }
        // First, while the replies can still say why they end.
        let written = tokio::time::timeout(SAVE_GRACE, dispatcher.end_sessions());
        let ((), (), written) =
            tokio::join!(runtime.shutdown(), dispatcher.close_terminals(), written);
        if written.is_err() {
            tracing::warn!(
                surface = "agent_host",
                "stopped before every reply that was cut off was written down"
            );
        }
    }
    if let Some(usage) = USAGE.get() {
        usage.flush().await;
    }
}

/// Why the agent host did not start, for the log and for the owner who asked.
fn host_failed(error: impl std::fmt::Display) -> ToolError {
    tracing::warn!(service = SERVICE, %error, "the agent host could not start");
    ToolError::Sdk {
        sdk_kind: "service_unavailable".into(),
        message: format!("the agent host could not start: {error}"),
    }
}

/// The installation's at-rest sealer for the agent host: the accounts' key,
/// which also seals what clients add to sessions (with its own AAD).
async fn installation_sealer() -> Result<Arc<InstallationSealer>, ToolError> {
    tokio::task::spawn_blocking(|| {
        let paths = crate::installation::InstallationPaths::resolve().map_err(open_failed)?;
        let directory = paths.root().join("agent-host");
        crate::installation::secure_file::create_private_dir(&directory).map_err(open_failed)?;
        open_key(&directory).map(|key| Arc::new(InstallationSealer(key)))
    })
    .await
    .map_err(|_| open_failed("the work broke off"))?
}

fn open_key(directory: &Path) -> Result<EncryptionKey, ToolError> {
    crate::dispatch::agent_events::load_or_create_key(&directory.join("account-encryption.key"))
        .map_err(open_failed)
}

fn open_accounts(
    directory: &Path,
    machine_login_owners: &[String],
) -> Result<Arc<Accounts>, ToolError> {
    crate::installation::secure_file::create_private_dir(directory).map_err(open_failed)?;
    let key = open_key(directory)?;
    let database = directory.join("accounts.sqlite3");
    #[cfg(unix)]
    crate::dispatch::helpers::create_db_file_0600(&database);
    let accounts = Accounts::open(
        &database,
        directory.join("codex"),
        Arc::new(InstallationSealer(key)),
    )
    .map_err(tool_error)?
    .with_machine_login_for(machine_login_owners.iter().map(OwnerId::new).collect());
    Ok(Arc::new(accounts))
}

/// [`SecretSealer`] over Labby's ChaCha20-Poly1305 at-rest encryption. The
/// stored value is the 12-byte nonce followed by the ciphertext.
struct InstallationSealer(EncryptionKey);

impl SecretSealer for InstallationSealer {
    fn seal(&self, aad: &[u8], secret: &[u8]) -> labby_agent_host::Result<Vec<u8>> {
        let (ciphertext, mut nonce) = seal_with_aad(&self.0, secret, aad)
            .map_err(|_| AgentHostError::Io(std::io::Error::other("account sealing failed")))?;
        nonce.extend(ciphertext);
        Ok(nonce)
    }

    fn open(&self, aad: &[u8], sealed: &[u8]) -> labby_agent_host::Result<SecretValue> {
        let unreadable = || AgentHostError::Forbidden;
        let (nonce, ciphertext) = sealed.split_at_checked(12).ok_or_else(unreadable)?;
        let plain = zeroize::Zeroizing::new(
            open_with_aad(&self.0, ciphertext, nonce, aad).map_err(|_| unreadable())?,
        );
        let text = std::str::from_utf8(&plain).map_err(|_| unreadable())?;
        Ok(SecretValue::new(text))
    }
}

fn provider(value: &str) -> Result<ProviderKind, ToolError> {
    match value {
        "claude" => Ok(ProviderKind::Claude),
        "codex" => Ok(ProviderKind::Codex),
        _ => Err(ToolError::InvalidParam {
            message: "provider must be `claude` or `codex`".into(),
            param: "provider".into(),
        }),
    }
}

fn account_id(params: &Value) -> Result<AccountId, ToolError> {
    Ok(AccountId::new(require_str(params, "account_id")?))
}

/// The agent host, and the agent and account whose chats PARAMS mean.
async fn chats_of<'a>(
    context: &'a AgentHostDispatchContext,
    params: &Value,
) -> Result<(&'a LabbyHost, ProviderKind, AccountId), ToolError> {
    let id = account_id(params)?;
    let own = context.accounts.list(&context.owner, None).await;
    let own = own.map_err(tool_error)?;
    let account = own.into_iter().find(|account| account.id == id);
    let account = account.ok_or_else(|| ToolError::Sdk {
        sdk_kind: "not_found".into(),
        message: format!("you have no account {id}; agent_host.accounts.list has yours"),
    })?;
    let host = context
        .host
        .as_ref()
        .ok_or_else(|| host_failed("it does not run here"))?;
    Ok((host, account.provider, id))
}

fn tool_error(error: AgentHostError) -> ToolError {
    match error {
        AgentHostError::Forbidden => ToolError::Forbidden {
            message: error.to_string(),
            required_scopes: Vec::new(),
        },
        AgentHostError::InvalidRequest(message) => ToolError::InvalidParam {
            message,
            param: "params".into(),
        },
        AgentHostError::Io(_) | AgentHostError::Store(_) => {
            tracing::warn!(
                service = SERVICE,
                kind = error.kind(),
                error = %error,
                "agent host account store failed"
            );
            unavailable(error.with_advice())
        }
        other => ToolError::Sdk {
            sdk_kind: other.kind().into(),
            message: other.with_advice(),
        },
    }
}

/// The pasted token, or the value of its 1Password reference.
async fn claude_token(token: &str) -> Result<SecretValue, ToolError> {
    let token = token.trim();
    if !crate::config::onepassword::is_reference(token) {
        return Ok(SecretValue::new(token));
    }
    let reference = token.to_owned();
    let read = tokio::task::spawn_blocking(move || crate::config::onepassword::read(&reference))
        .await
        .map_err(|error| {
            tracing::error!(
                service = SERVICE,
                panicked = error.is_panic(),
                "reading a 1Password reference broke off"
            );
            ToolError::Sdk {
                sdk_kind: "internal_error".into(),
                message: "reading the token from 1Password broke off; try again".into(),
            }
        })?;
    read.map(SecretValue::new).map_err(onepassword_error)
}

fn onepassword_error(error: crate::config::onepassword::OnePasswordError) -> ToolError {
    use crate::config::onepassword::OnePasswordError;
    match error {
        OnePasswordError::InvalidReference => ToolError::InvalidParam {
            message: error.to_string(),
            param: "token".into(),
        },
        OnePasswordError::Unavailable { .. } | OnePasswordError::TimedOut => ToolError::Sdk {
            sdk_kind: "source_unavailable".into(),
            message: error.to_string(),
        },
        OnePasswordError::Failed { .. } | OnePasswordError::InvalidValue => ToolError::Sdk {
            sdk_kind: "invalid_param".into(),
            message: error.to_string(),
        },
    }
}

fn unavailable(why: impl std::fmt::Display) -> ToolError {
    ToolError::Sdk {
        sdk_kind: "service_unavailable".into(),
        message: format!("agent host accounts are unavailable: {why}"),
    }
}

/// [`unavailable`], also logging why the account store could not open.
fn open_failed(error: impl std::fmt::Display) -> ToolError {
    tracing::warn!(
        service = SERVICE,
        error = %error,
        "agent host account store could not open"
    );
    unavailable(error)
}

fn unknown_action(action: &str) -> ToolError {
    ToolError::UnknownAction {
        message: format!("unknown action `{SERVICE}.{action}`"),
        valid: ACTIONS.iter().map(|spec| spec.name.to_owned()).collect(),
        hint: None,
    }
}

#[cfg(test)]
#[path = "agent_host"]
mod tests {
    mod regressions;

    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use labby_auth::upstream::encryption::load_key;

    use super::*;

    const NOT_A_REAL_TOKEN: &str = "sk-ant-oat01-made-up-for-tests";

    fn context(dir: &tempfile::TempDir) -> AgentHostDispatchContext {
        let key = load_key(&STANDARD.encode([b'k'; 32])).unwrap();
        let accounts =
            Accounts::memory(dir.path().join("codex"), Arc::new(InstallationSealer(key)))
                .unwrap()
                .with_codex_program(dir.path().join("no-codex-here"));
        AgentHostDispatchContext {
            owner: OwnerId::new("user-test"),
            accounts: Arc::new(accounts),
            made_by: None,
            relay: None,
            links: peers::Links::new(None, "user-test", None),
            actor: None,
            caller: usage::UsageCaller::default(),
            devices: Ok(devices::Devices::open(dir.path(), "no-ssh-here".into()).unwrap()),
            host: None,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_record_that_cannot_be_opened_is_tried_again() {
        let tries = std::cell::Cell::new(0);
        let opened = keep_trying(|| {
            tries.set(tries.get() + 1);
            let works = tries.get() == 4;
            async move {
                works
                    .then_some("opened")
                    .ok_or_else(|| host_failed("closed"))
            }
        });
        assert_eq!(opened.await, "opened");
        assert_eq!(tries.get(), 4);
    }

    #[tokio::test]
    async fn accounts_round_trip_without_ever_returning_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let context = context(&dir);
        let mut outputs = Vec::new();

        let claude = dispatch(
            &context,
            "agent_host.accounts.add",
            json!({ "provider": "claude", "label": "personal", "token": NOT_A_REAL_TOKEN }),
        )
        .await
        .unwrap();
        let claude_id = claude["account"]["id"].as_str().unwrap().to_owned();
        assert_eq!(claude["account"]["is_default"], true);
        outputs.push(claude);

        let codex = dispatch(
            &context,
            "agent_host.accounts.add",
            json!({ "provider": "codex", "label": "work" }),
        )
        .await
        .unwrap();
        assert_eq!(codex["login"]["args"], json!(["login", "--device-auth"]));
        let codex_id = codex["account"]["id"].as_str().unwrap().to_owned();
        outputs.push(codex);

        for (action, params) in [
            ("agent_host.accounts.list", json!({})),
            ("agent_host.accounts.list", json!({ "provider": "claude" })),
            (
                "agent_host.accounts.check",
                json!({ "account_id": claude_id }),
            ),
            (
                "agent_host.accounts.check",
                json!({ "account_id": codex_id }),
            ),
            (
                "agent_host.accounts.login",
                json!({ "account_id": codex_id }),
            ),
            (
                "agent_host.accounts.set_default",
                json!({ "account_id": claude_id }),
            ),
            (
                "agent_host.accounts.usage",
                json!({ "account_id": claude_id }),
            ),
            (
                "agent_host.accounts.usage",
                json!({ "account_id": codex_id }),
            ),
        ] {
            outputs.push(dispatch(&context, action, params).await.unwrap());
        }
        assert_eq!(outputs[2].as_array().unwrap().len(), 2);
        assert_eq!(outputs[3].as_array().unwrap().len(), 1);
        assert_eq!(outputs[4]["ready"], true);
        assert_eq!(outputs[5]["ready"], false);
        for usage in &outputs[8..10] {
            assert_eq!(usage["windows"], json!([]));
            assert!(usage["message"].is_string());
        }

        let removed = dispatch(
            &context,
            "agent_host.accounts.remove",
            json!({ "account_id": claude_id }),
        )
        .await
        .unwrap();
        outputs.push(removed);
        for output in &outputs {
            assert!(!output.to_string().contains(NOT_A_REAL_TOKEN));
        }
    }

    #[tokio::test]
    async fn pools_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let context = context(&dir);
        let mut ids = Vec::new();
        for label in ["home", "work"] {
            let params = json!({ "provider": "codex", "label": label });
            let added = dispatch(&context, "agent_host.accounts.add", params).await;
            ids.push(added.unwrap()["account"]["id"].clone());
        }
        let call = |action: &'static str, params: Value| dispatch(&context, action, params);
        for (params, param) in [
            (json!({ "account_ids": ids }), "label"),
            (json!({ "label": "main" }), "account_ids"),
        ] {
            let error = call("agent_host.pools.create", params).await.unwrap_err();
            assert_eq!(error.kind(), "missing_param", "{param}");
        }
        let params = json!({ "label": "main", "account_ids": "home" });
        let error = call("agent_host.pools.create", params).await.unwrap_err();
        assert_eq!(error.kind(), "invalid_param");

        let params = json!({ "label": "main", "account_ids": ids });
        let pool = call("agent_host.pools.create", params).await.unwrap();
        assert_eq!((&pool["accounts"], &pool["active"]), (&json!(ids), &ids[0]));
        let params = json!({ "pool_id": pool["id"], "active": ids[1], "label": "all" });
        let pool = call("agent_host.pools.update", params).await.unwrap();
        assert_eq!((&pool["label"], &pool["active"]), (&json!("all"), &ids[1]));
        let params = json!({ "pool_id": pool["id"], "account_ids": [ids[0]] });
        let pool = call("agent_host.pools.update", params).await.unwrap();
        assert_eq!(pool["accounts"], json!([ids[0]]));
        assert_eq!(pool["switch_at_limit"], json!(false));
        let params = json!({ "pool_id": pool["id"], "switch_at_limit": "yes" });
        let error = call("agent_host.pools.update", params).await.unwrap_err();
        assert_eq!(error.kind(), "invalid_param");
        let params = json!({ "pool_id": pool["id"], "switch_at_limit": true });
        let pool = call("agent_host.pools.update", params).await.unwrap();
        assert_eq!(pool["switch_at_limit"], json!(true));
        let listed = call("agent_host.pools.list", json!({})).await.unwrap();
        assert_eq!(listed, json!([pool]));
        let params = json!({ "pool_id": pool["id"] });
        call("agent_host.pools.remove", params).await.unwrap();
        let listed = call("agent_host.pools.list", json!({})).await.unwrap();
        assert_eq!(listed, json!([]));
    }

    #[tokio::test]
    async fn bad_provider_and_token_combinations_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let context = context(&dir);
        for params in [
            json!({ "provider": "gemini", "label": "x" }),
            json!({ "provider": "claude", "label": "x" }),
            json!({ "provider": "codex", "label": "x", "token": NOT_A_REAL_TOKEN }),
            json!({ "provider": "claude", "label": "x", "token": "has a space" }),
            json!({ "provider": "claude", "label": "x", "token": "op://Vault/item" }),
        ] {
            let error = dispatch(&context, "agent_host.accounts.add", params)
                .await
                .unwrap_err();
            assert!(!format!("{error:?}").contains(NOT_A_REAL_TOKEN));
        }
        let error = dispatch(
            &context,
            "agent_host.accounts.check",
            json!({ "account_id": "missing" }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "not_found");
    }

    #[tokio::test]
    async fn a_sign_in_names_one_account_and_says_when_it_cannot_start() {
        let dir = tempfile::tempdir().unwrap();
        let context = context(&dir);
        for (params, kind) in [
            (json!({}), "missing_param"),
            (json!({ "provider": "codex" }), "missing_param"),
            (
                json!({ "provider": "gemini", "label": "x" }),
                "invalid_param",
            ),
            (
                json!({ "provider": "codex", "label": "x", "account_id": "id-1" }),
                "invalid_param",
            ),
            (json!({ "account_id": "missing" }), "not_found"),
            (
                json!({ "account_id": "id-1", "method": "chatgpt" }),
                "invalid_param",
            ),
            (
                json!({ "provider": "codex", "label": "x", "method": "x" }),
                "invalid_param",
            ),
        ] {
            let error = dispatch(&context, "agent_host.accounts.sign_in", params.clone())
                .await
                .unwrap_err();
            assert_eq!(error.kind(), kind, "{params}");
        }
        let error = dispatch(
            &context,
            "agent_host.accounts.sign_in",
            json!({ "provider": "codex", "label": "work" }),
        )
        .await
        .unwrap_err();
        assert!(format!("{error:?}").contains("is not installed"));

        // ChatGPT's needs no program here, and only its page's address back.
        let started = dispatch(
            &context,
            "agent_host.accounts.sign_in",
            json!({ "provider": "codex", "label": "work", "method": "chatgpt" }),
        )
        .await
        .unwrap();
        assert_eq!(started["needs_code"], true);

        let error = dispatch(
            &context,
            "agent_host.accounts.sign_in_finish",
            json!({ "sign_in_id": "over", "code": NOT_A_REAL_TOKEN }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "not_found");
        assert!(!format!("{error:?}").contains(NOT_A_REAL_TOKEN));
        let cancelled = dispatch(
            &context,
            "agent_host.accounts.sign_in_cancel",
            json!({ "sign_in_id": "over" }),
        )
        .await
        .unwrap();
        assert_eq!(cancelled, json!({ "cancelled": true }));
    }

    #[tokio::test]
    async fn another_owner_is_forbidden() {
        let dir = tempfile::tempdir().unwrap();
        let context = context(&dir);
        let added = dispatch(
            &context,
            "agent_host.accounts.add",
            json!({ "provider": "codex", "label": "work" }),
        )
        .await
        .unwrap();
        let other = AgentHostDispatchContext {
            owner: OwnerId::new("user-other"),
            accounts: Arc::clone(&context.accounts),
            made_by: None,
            relay: None,
            links: context.links.clone(),
            actor: None,
            caller: usage::UsageCaller::default(),
            devices: context.devices.clone(),
            host: None,
        };
        let error = dispatch(
            &other,
            "agent_host.accounts.remove",
            json!({ "account_id": added["account"]["id"] }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), "forbidden");
    }

    #[tokio::test]
    async fn unbound_dispatch_serves_only_the_catalog() {
        assert!(dispatch_unbound("help", json!({})).await.is_ok());
        assert!(
            dispatch_unbound("schema", json!({ "action": "agent_host.accounts.add" }))
                .await
                .is_ok()
        );
        let error = dispatch_unbound("agent_host.accounts.list", json!({}))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), "forbidden");
        let error = dispatch_unbound("nope", json!({})).await.unwrap_err();
        assert_eq!(error.kind(), "unknown_action");
    }

    #[test]
    fn every_action_but_a_persons_own_usage_requires_admin() {
        for spec in ACTIONS {
            assert_eq!(
                spec.requires_admin,
                !matches!(spec.name, "help" | "schema" | usage::REPORT)
                    && !activity::is_open(spec.name),
                "{}",
                spec.name
            );
        }
    }

    #[test]
    fn sealed_tokens_are_bound_to_their_account() {
        let key = load_key(&STANDARD.encode([b'k'; 32])).unwrap();
        let sealer = InstallationSealer(key);
        let sealed = sealer.seal(b"account-a", b"secret").unwrap();
        assert_eq!(
            sealer.open(b"account-a", &sealed).unwrap().expose(),
            "secret"
        );
        assert!(sealer.open(b"account-b", &sealed).is_err());
        assert!(sealer.open(b"account-a", &sealed[..5]).is_err());
    }

    #[tokio::test]
    async fn the_installation_file_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let directory = dir.path().join("agent-host");
        let accounts = open_accounts(&directory, &[]).unwrap();
        accounts
            .add_claude(
                &OwnerId::new("user-test"),
                "personal",
                SecretValue::new(NOT_A_REAL_TOKEN),
            )
            .await
            .unwrap();
        let bytes = std::fs::read(directory.join("accounts.sqlite3")).unwrap();
        assert!(
            !bytes
                .windows(NOT_A_REAL_TOKEN.len())
                .any(|window| window == NOT_A_REAL_TOKEN.as_bytes())
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            for path in ["accounts.sqlite3", "account-encryption.key"] {
                let mode = std::fs::metadata(directory.join(path))
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o077, 0, "{path}");
            }
        }
    }

    #[test]
    fn an_account_store_that_cannot_open_logs_why() {
        use tracing_subscriber::layer::SubscriberExt as _;

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("not-a-directory");
        std::fs::write(&file, b"").unwrap();

        let _lock = crate::test_support::TRACING_TEST_LOCK.lock().unwrap();
        let logs = crate::test_support::SharedBuf::default();
        let subscriber = tracing_subscriber::registry().with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .without_time()
                .with_writer(logs.clone()),
        );
        let _subscriber = tracing::subscriber::set_default(subscriber);
        crate::test_support::rebuild_tracing_interest_cache();

        let opened = open_accounts(&file.join("agent-host"), &[]);
        let Err(ToolError::Sdk { sdk_kind, message }) = opened else {
            panic!("it opened inside a file");
        };
        assert_eq!(sdk_kind, "service_unavailable");
        // The owner who asked learns why too.
        assert!(message.contains("accounts are unavailable: "), "{message}");
        assert!(message.contains("os error"), "{message}");
        let output = crate::test_support::captured_logs(&logs);
        assert!(
            output.contains("agent host account store could not open"),
            "{output}"
        );
        assert!(output.contains("error="), "{output}");
    }

    #[tokio::test]
    async fn an_owner_the_configuration_names_adds_the_machines_login() {
        let dir = tempfile::tempdir().unwrap();
        let named = ["user-test".to_owned()];
        let context = AgentHostDispatchContext {
            owner: OwnerId::new("user-test"),
            accounts: open_accounts(&dir.path().join("agent-host"), &named).unwrap(),
            made_by: None,
            relay: None,
            links: peers::Links::new(None, "user-test", None),
            actor: None,
            caller: usage::UsageCaller::default(),
            devices: Ok(devices::Devices::open(dir.path(), "no-ssh-here".into()).unwrap()),
            host: None,
        };
        let params = json!({ "provider": "claude", "label": "here", "machine_login": true });
        let added = dispatch(&context, "agent_host.accounts.add", params).await;
        assert_eq!(added.unwrap()["account"]["machine_login"], true);
    }

    #[tokio::test]
    async fn the_machines_login_is_refused_to_an_admin_who_is_not_named() {
        let dir = tempfile::tempdir().unwrap();
        let context = context(&dir);
        let add = |extra: Value| {
            let mut params = json!({ "provider": "claude", "label": "here" });
            params
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            dispatch(&context, "agent_host.accounts.add", params)
        };
        let refused = add(json!({ "machine_login": true })).await.unwrap_err();
        assert!(refused.to_string().contains("user-test"), "{refused}");
        let with_token = json!({ "machine_login": true, "token": NOT_A_REAL_TOKEN });
        let refused = add(with_token).await.unwrap_err();
        assert_eq!(refused.kind(), "invalid_param");
        assert!(!refused.to_string().contains(NOT_A_REAL_TOKEN));
        let refused = add(json!({ "machine_login": "yes" })).await.unwrap_err();
        assert_eq!(refused.kind(), "invalid_param");
        let listed = context.accounts.list(&context.owner, None).await;
        assert_eq!(listed.unwrap(), Vec::new());
    }
}
