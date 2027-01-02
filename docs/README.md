# Labby documentation

Start here to find the page you need. Most pages are for one of three readers:

- **You use Labby**: read the [guides](#use-labby).
- **You run Labby** on a computer or server: read [Run Labby](#run-labby).
- **You change Labby's code**: read [Work on Labby](#work-on-labby).

What the code does is what counts. If a page says something else, the page is wrong, so please fix it. The lists in [generated/](./generated/README.md) are made from the code, with every feature turned on. What your own Labby offers also depends on its system, its settings, the address you use and who you are.

## Use Labby

- [Set up Labby](./services/SETUP.md): install it, sign in and connect your apps.
- [Use the labby command](./surfaces/CLI.md)
- [Skills and loadouts](./guides/SKILLS_AND_LOADOUTS.md): choose whose skills to trust, and give agents a smaller set of tools.
- [Write snippets](./snippets/README.md): small saved scripts that use your tools.
- [Share a local MCP server](./guides/STDIO_MCP_PROXY.md) with other apps and devices.
- [Turn a command line program into an MCP server](./guides/CLI_MCP.md)
- [Plugins for Claude and Codex](./PLUGINS.md)
- [Write artifacts for Claude and Codex](./artifacts/provider-authoring-reference.md): file formats, settings and the rules Labby checks.
- [Get in when you have no account yet](./guides/LOCAL_ACCESS_BOOTSTRAP.md): prepare, use and take back a proof on the computer itself.
- [Each service](#current-product-services), one by one.

## Run Labby

- [Look after Labby](./OPERATIONS.md): build, check, update and release.
- [Settings](./runtime/CONFIG.md) and [environment variables](./runtime/ENV.md)
- [Sign-in with OAuth](./runtime/OAUTH.md) and [passing sign-ins on to another machine](./runtime/CALLBACK_RELAY.md)
- [Put Labby behind a reverse proxy](./runtime/REVERSE_PROXY.md)
- [Run Labby on a server of its own](./runtime/HOST_GATEWAY.md)
- [The Unraid plugin](./runtime/UNRAID.md)
- [Get your data back after a loss](./runtime/DISASTER_RECOVERY.md)
- [What to do when admin access leaked](./runtime/PRIVILEGE_EXPOSURE_RUNBOOK.md)
- [How Labby updates itself](./design/IN_PLACE_UPDATES.md) and [restarts for changed settings](./design/SETTINGS_RESTART.md)

## Current Product Services

A service is one area of what Labby does. The [service list](./generated/service-catalog.md) made from the code is the exact one.

| Service | Page | What it is for |
| --- | --- | --- |
| `a2ui` | [services/A2UI.md](./services/A2UI.md) | Forms and pages that agents describe: which parts there are, checking one, and showing it |
| `access` | [services/ACCESS.md](./services/ACCESS.md) and [access-control/](./access-control/) | People, Teams, invitations, admins, and getting back in |
| agent host (`/v1/agent-host`) | [services/AGENT_HOST.md](./services/AGENT_HOST.md) | Chats with Claude and Codex that run on your Labby, their accounts, and linked Labbys (still being built) |
| `browser` | [services/BROWSER.md](./services/BROWSER.md) | Using what a website offers to agents (WebMCP), through a Chrome extension that you pair |
| `discover` | [services/DISCOVER.md](./services/DISCOVER.md) | Finding servers, skills and plugins in public lists and Stash, and adding them |
| `doctor` | [services/DOCTOR.md](./services/DOCTOR.md) | Checking that Labby, its sign-in and its connections work |
| `gateway` | [services/GATEWAY.md](./services/GATEWAY.md) | Your MCP servers, the addresses agents use, sign-ins and Code Mode |
| connections to your MCP servers | [services/UPSTREAM.md](./services/UPSTREAM.md) | How Labby reaches them, what it lists and hides, and what it does when one fails |
| `setup` | [services/SETUP.md](./services/SETUP.md) | First setup, settings, repair and installing Labby on a server |
| `server_logs` | [services/SERVER_LOGS.md](./services/SERVER_LOGS.md) | Labby's own log |
| `memory` | [services/MEMORY.md](./services/MEMORY.md) | Facts you want remembered, found by words and meaning, and recalled in chats |
| `oauth_relay` | [services/OAUTH_RELAY.md](./services/OAUTH_RELAY.md) | The machines that sign-ins are passed on to, and whether they answer |
| `skill_sources` | [services/SKILL_SOURCES.md](./services/SKILL_SOURCES.md) | Skills from Git repositories, kept up to date |
| `stash` | [services/STASH.md](./services/STASH.md) | Your files: upload, download, share, and let agents read them (Linux) |
| interceptors (experimental) | [services/INTERCEPTORS.md](./services/INTERCEPTORS.md) | Let one of your servers check, change or record calls that pass through Labby |
| `snippets` | [services/SNIPPETS.md](./services/SNIPPETS.md) | Saved Code Mode scripts: keep, check, test and run them |
| `artifacts` | [services/SKILLS.md](./services/SKILLS.md) and [artifacts/](./artifacts/) | A library of skills and other artifacts, with their versions |
| `lab_admin` | [services/LAB_ADMIN.md](./services/LAB_ADMIN.md) | A check for people who add a service. There only when you turn it on |
| the first owner | [services/ACCESS.md](./services/ACCESS.md#owner-bootstrap) | Creating the first account, in the browser or on the computer itself. Not part of the `access` service |
| `proxy` | [guides/STDIO_MCP_PROXY.md](./guides/STDIO_MCP_PROXY.md) | Giving a local MCP server a web address |

Don't copy lists of actions into these pages. The [action list](./generated/action-catalog.md) made from the code has every name, parameter, scope and place, and which actions can destroy something.

[Creating the first owner](./services/ACCESS.md#owner-bootstrap) has its own web routes. They aren't a service with a command and a tool.

## Ways to reach Labby

- [Command line](./surfaces/CLI.md)
- [Web API](./surfaces/HTTP_API.md): what the [list of routes](./generated/api-routes.md) doesn't say.
- [MCP](./surfaces/MCP.md): tools, files, prompts, Code Mode and MCP Apps.
- [Which MCP versions Labby follows](./surfaces/MCP_CONFORMANCE.md)
- [The Rust MCP library](./surfaces/RMCP.md) and how Labby uses it
- [Connections](./surfaces/TRANSPORT.md): stdio, Streamable HTTP and Unix sockets, and how they are protected.
- [Phoenix](./services/PHOENIX_ASSISTANT.md), the assistant in the web page

## Work on Labby

Read [the rules for contributors](../AGENTS.md) first. `CLAUDE.md` and `GEMINI.md` are links to the same file.

**Get started**

- [Development](./dev/DEVELOPMENT.md): what you need, where code goes, how to check and publish it.
- [Architecture](./ARCH.md): the parts and how a call moves through them.
- [Decisions](./adr/README.md) about the architecture, and why
- [Technology](./TECH.md): tools, libraries, builds and releases.
- [Conventions](./CONVENTIONS.md) that the code follows
- [Keep these docs right](./dev/DOCUMENTATION.md): who owns which page, and how to regenerate the lists.

**Build**

- [Services](./dev/SERVICES.md) and [adding a service](./dev/SERVICE_ONBOARDING.md)
- [Dispatch](./dev/DISPATCH.md): where the work of an action is done.
- [Code Mode](./dev/CODE_MODE.md)
- [Messages to agents](./dev/AGENT_NOTIFICATIONS.md): inboxes, MCP Events and Claude Channels.
- [Errors](./dev/ERRORS.md) and [logs](./dev/OBSERVABILITY.md)
- [Notes on server connections](./dev/UPSTREAM_INTERNALS.md): why that code is the way it is.
- [Output formats](./design/SERIALIZATION.md)

**Check and release**

- [Testing](./dev/TESTING.md) and [testing snippets](./dev/SNIPPET_TESTING.md)
- [Proof that Labby follows its rules](./dev/VERIFICATION.md), with the commands in the [verification workspace](../tools/verification/README.md)
- [Is a release easy to start with?](./dev/FIRST_USE_RELEASE_QUALIFICATION.md)
- [Rustdoc](./dev/RUSTDOC.md)
- [CI and releases](./runtime/CICD.md) and the [GitHub Actions runner](./runtime/ACTIONS_RUNNER.md)

**Exact rules that several parts share**

- [Errors that agents get](./contracts/agent-error-contract.md)
- [Who an installation is](./contracts/integration-identity-v1.md)
- [Tool errors in Code Mode](./contracts/code-mode-tool-errors.md)
- [What MCP tools return](./contracts/mcp-tool-output.md)
- [Tool schemas as files](./contracts/gateway-schema-resources.md)
- [Linked Labbys](./contracts/linked-labby.md): how one Labby uses what is behind another.
- [The Skills extension](./contracts/skills-extension.md)
- [Sharing a local MCP server](./contracts/stdio-mcp-proxy.md)
- [Labby inside Unraid](./contracts/unraid-core-integration-v1.md). It describes the boundary, and doesn't allow packaging Labby there.
- [Acting for someone else](./contracts/delegated-actor-assertion-v1.md): how Labby checks who a trusted host acts for.
- [Access, workspaces and sharing artifacts](./access-control/README.md)

**Design**

- [How the web page looks](./DESIGN.md) and its [exact rules](./design/design-system-contract.md)
- [Building components](./design/component-development.md)
- [How the command line looks](./design/CLI_DESIGN_SYSTEM.md)
- [Aurora theme for Claude Code](./design/CLAUDE_CODE_AURORA_THEME.md)
- [Brand files](./assets/brand/README.md)
- [All design pages](./design/README.md), among them [Google keys](./design/GOOGLE_CREDENTIAL_BROKER.md), [working with a Labby elsewhere](./design/REMOTE_GATEWAY_TARGET.md) and [adding a device over SSH](./design/AGENT_HOST_DEVICES.md)

**Not built yet, or only planned:** [features](./features/README.md). Each page has to say what isn't there yet.

## Lists made from the code

- [Services](./generated/service-catalog.md)
- [Actions](./generated/action-catalog.md)
- [Environment variables](./generated/env-reference.md)
- [Proxy settings](./generated/proxy-config-reference.md)
- [Web routes](./generated/api-routes.md)
- [MCP help](./generated/mcp-help.md)
- [Commands](./generated/cli-help.md)
- [Old commands and their new names](./generated/cli-migration.md)
- [Features](./generated/feature-matrix.md)
- [OpenAPI](./generated/openapi.json)

Never edit these by hand. Each comes from a place in the code that the [index](./generated/README.md) names. Change it there, then run:

```bash
just docs-generate
just docs-check
```

## When a page and the code disagree

1. Check the code and the lists made from it.
2. Fix the one page that owns the subject.
3. Regenerate the lists if you changed what they are made from.
4. Change links only where a reader needs to go from one subject to another.

Don't write a second page about a subject that has one. Plans and dated notes say what was once true, not what is. `docs/sessions/` and `docs/superpowers/` are only in Git's history, and `docs/references/` is a local cache that Git doesn't track. See [how to sort them](./dev/DOCUMENTATION.md#audit-the-tree-before-editing).
