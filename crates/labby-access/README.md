# labby-access

`labby-access` decides who someone is in a Labby installation and what they may
do there. It owns accounts, Teams, roles, Product credentials, and the SQLite
AccessStore with its schema migrations. It is an internal library
(`publish = false`).

It knows nothing about HTTP routes, MCP, the CLI, or the gateway. The product
reaches it through [crates/labby/src/access.rs](../labby/src/access.rs),
which re-exports it and adds the parts that need more: the gateway's action
rules, project loadout contexts, and the offline migration command.

| Start here | For |
| --- | --- |
| [runtime.rs](src/runtime.rs) | `AccessRuntime`: the store's state at startup, and bounded admission to it |
| [store.rs](src/store.rs) | `AccessStore`: opening, path checks, transactions |
| [migrations.rs](src/migrations.rs) | Schema versions, and the evidence an upgrade needs |
| [authority.rs](src/authority.rs) | Whether an action is allowed, as a short-lived lease |
| [credential_verifier.rs](src/credential_verifier.rs) | Checking Product credentials, with limits on guessing |
| [team.rs](src/team.rs), [team_provision.rs](src/team_provision.rs) | Teams, invitations, and people let in by an allowlist |
| [secure_file.rs](src/secure_file.rs) | Private files that are never followed through a link |

The behavior is described in [Access](../../docs/services/ACCESS.md) and
[access control](../../docs/access-control/ARCHITECTURE.md).

## Tests

The `testkit` feature exposes fixtures to the tests of other crates. Only
dev-dependencies may turn it on.

```bash
cargo nextest run -p labby-access
cargo clippy -p labby-access --all-features --all-targets -- -D warnings
```
