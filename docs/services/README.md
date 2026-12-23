# Service Documentation

This directory documents Labby's current first-party product services. The generated [service catalog](../generated/service-catalog.md) and [action catalog](../generated/action-catalog.md) are authoritative for compiled availability, exact actions, schemas, scopes, destructive classification, and exposed surfaces.

| Service | Documentation |
| --- | --- |
| `access`, `projects`, owner bootstrap | [ACCESS.md](./ACCESS.md) |
| `agents`, `tasks` | [AGENT_TASKS.md](./AGENT_TASKS.md) |
| durable Task schedules and retries | [TASKS.md](./TASKS.md) |
| agent host (`/v1/agent-host`, in development) | [AGENT_HOST.md](./AGENT_HOST.md) |
| `artifacts`, `sources`, `jobs`, `uploads`, `bundles` | [SKILLS.md](./SKILLS.md) |
| `browser` | [BROWSER.md](./BROWSER.md) |
| `artifact_publish` | [ARTIFACT_PUBLISH.md](./ARTIFACT_PUBLISH.md) |
| `dev_containers` | [DEV_CONTAINERS.md](./DEV_CONTAINERS.md) |
| Depot provider discovery and configuration | [DEPOT_PROVIDERS.md](./DEPOT_PROVIDERS.md) |
| `doctor` | [DOCTOR.md](./DOCTOR.md) |
| `fs` | [FILESYSTEM.md](./FILESYSTEM.md) |
| `gateway` | [GATEWAY.md](./GATEWAY.md) |
| gateway upstream runtime | [UPSTREAM.md](./UPSTREAM.md) |
| `lab_admin` | [LAB_ADMIN.md](./LAB_ADMIN.md) |
| Assistant provider capabilities | [PHOENIX_ASSISTANT.md](./PHOENIX_ASSISTANT.md) |
| `proxy` | [../guides/STDIO_MCP_PROXY.md](../guides/STDIO_MCP_PROXY.md) |
| `server_logs` | [SERVER_LOGS.md](./SERVER_LOGS.md) |
| `setup` | [SETUP.md](./SETUP.md) |
| `skill_sources` | [SKILL_SOURCES.md](./SKILL_SOURCES.md) |
| `snippets` | [SNIPPETS.md](./SNIPPETS.md) |
| `stash` | [STASH.md](./STASH.md) |

Do not add duplicate action inventories here. Service prose explains ownership, safety, and operator intent; generated catalogs describe the exact live registry.
