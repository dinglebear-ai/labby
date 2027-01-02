# Product Design Docs

These pages explain why parts of Labby look and work the way they do. Most describe what Labby does today. The ones marked as superseded are kept as a record.

These documents describe design contracts that are implemented by, or intentionally constrain, the current Labby product.

## Canonical Design Contracts

- [design-system-contract.md](./design-system-contract.md): Aurora web UI tokens, component patterns, accessibility, and layout rules.
- [component-development.md](./component-development.md): workflow for building and reviewing Labby UI components.
- [CLI_DESIGN_SYSTEM.md](./CLI_DESIGN_SYSTEM.md): current human-readable CLI design contract. The implementation lives in `crates/labby-output/src/` and `crates/labby/src/cli/style.rs`.
- [CLAUDE_CODE_AURORA_THEME.md](./CLAUDE_CODE_AURORA_THEME.md): Aurora theme mapping for Claude Code.
- [SERIALIZATION.md](./SERIALIZATION.md): serialization and output-boundary contract across product surfaces.
- [GOOGLE_CREDENTIAL_BROKER.md](./GOOGLE_CREDENTIAL_BROKER.md): current Google credential ownership and broker design.
- [REMOTE_GATEWAY_TARGET.md](./REMOTE_GATEWAY_TARGET.md): explicit versus opportunistic remote gateway target behavior.
- [AGENT_HOST_DEVICES.md](./AGENT_HOST_DEVICES.md): installing Labby on another machine over SSH and opening its agent host.
- [INBOUND_IDENTITY_PROVIDER.md](./INBOUND_IDENTITY_PROVIDER.md): accepted Google/Authelia inbound identity, migration, renewal, and provider-generation contract.
- [AGENT_HOST_RELAY.md](./AGENT_HOST_RELAY.md): how a person's other Labbys borrow the accounts of one, and reach each other through it.

## Implementation And Alignment Records

These records document implemented UI boundaries or active acceptance work. They
are maintained because they explain constraints that are not obvious from the
component code, but they do not override the canonical contracts above.

- [browser-bridge-operator-ui.md](./browser-bridge-operator-ui.md): implemented `/browsers` operator lifecycle and safety boundary.
- [team-authority.md](./team-authority.md): implementation architecture for the normative [multi-user authority contract](../access-control/MULTI_USER_AUTHORITY.md).

## Superseded Decision Records

These records are kept for their history. They assumed that Labby integrates
Depot directly, which it does not, and are not product documentation.

- [labby-depot-saas-north-star.md](./labby-depot-saas-north-star.md): hosted Labby and Depot target that presented Depot through Labby.
- [phabby-control-plane.md](./phabby-control-plane.md) and [phabby-migration-ledger.md](./phabby-migration-ledger.md): shared Phoenix control plane for Labby and Depot.
- [ADR 0002](../adr/0002-labby-product-contracts-over-private-depot.md): Labby product contracts over the private Depot backend.

Other historical proposals and implementation sketches are not indexed here.
