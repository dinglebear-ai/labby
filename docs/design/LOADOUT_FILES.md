---
title: "Opening a loadout file"
created: "2026-12-29"
updated: "2026-12-29"
---

# Opening a loadout file

A `*.loadout.json` file describes one app. Its name becomes the name of a
[gateway loadout](../guides/SKILLS_AND_LOADOUTS.md). The app travels intact
between clients. The gateway keeps its local upstream selection separately.

```json
{
  "name": "Arrs",
  "app": {
    "icon": "clapperboard",
    "theme": "ocean",
    "servers": [{"id": "yarr", "connect": "bearer"}],
    "skills": ["downloads"],
    "agents": ["organizer"],
    "pages": [{
      "tools": ["yarr::queue"],
      "a2ui": [{
        "version": "1.0",
        "createSurface": {
          "surfaceId": "downloads",
          "catalogId": "urn:labby:desktop:v1",
          "components": [
            {"id": "root", "component": "Stack", "children": ["title"]},
            {"id": "title", "component": "Text", "text": "Downloads"}
          ]
        }
      }]
    }]
  }
}
```

## File contract

Use short public identifiers for servers, skills, agents, themes and icons.
Skill and agent names describe what the app needs. Opening does not change
global plugin exposure. A server ID is its normal namespace. For a missing
server, `connect` tells the recipient what to supply.

- `bearer` takes the recipient's HTTPS MCP endpoint and key.
- `oauth` takes their HTTPS endpoint and uses Labby's sign-in flow.
- `plugin` names a server from a configured plugin using `source` and
  `plugin` identifiers. The recipient reviews its target and supplies the
  values the local catalog requests. The file cannot provide a command.

Each page contains one desktop A2UI 1.0 createSurface message. Its surfaceId
is unique in the loadout. The initial portable subset accepts static Stack,
Row and Text components rooted at `root`. Include public labels only. No
external files, URLs, data snapshots, scripts, actions or credentials belong
in a page. Tool requirements use exact `server::tool` names for declared
servers. They grant no permissions. Displaying a page never invokes a tool.

## Open and read

1. In **Loadouts**, choose **Open file**. The client posts the JSON file
   to `/v1/gateway/loadouts/preview` with platform management access. It
   receives the validated `file`, `local` and `missing` ID lists and a
   `linked` map from server ID to link name. Use enabled local servers
   first, then namespaces the caller sees through connected links. Leave a
   disabled server alone. A linked name uses the existing Code Mode resolver
   under the caller's own authority. Never copy a credential or give a
   protected route access to a whole link to select one remote namespace.
2. Show one question with the complete list, targets and sign-in needs. Cancel
   leaves everything untouched. Only after confirmation, add the missing
   servers using the regular gateway operations and their write-only inputs.
   On failure, report it and preview again. Already added servers remain and
   do not need another key. Never replace a same-name loadout implicitly.
3. Save the app with the local selection using `gateway.loadout.add`.
   When a Team is selected, the loadout stores the app requirements only.
   Importing does not bind installation credentials to a Team or grant
   protected routes access to those servers. Use existing Team bindings
   and the loadout editor to select upstreams for protected routes.
   Clients use authenticated `POST /v1/gateway` with
   `{"action":"gateway.loadout.get","params":{"name":"Arrs"}}` and read
   `app.pages` in order. Each `a2ui` array is ready for the desktop renderer.
   The existing Team checks, loadout edits, staging and removal rules apply.
   Removing a loadout leaves its upstreams and plugins in place.

Switching running sessions, applying the theme, sign-in repair controls and
exporting the current screen are separate work.
