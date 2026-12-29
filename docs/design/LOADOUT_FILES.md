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
  "name": "Reading Desk",
  "app": {
    "icon": "book",
    "theme": "light",
    "servers": [{"id": "library", "connect": "bearer"}],
    "skills": ["reading"],
    "agents": ["organizer"],
    "pages": [{
      "tools": ["library::list"],
      "a2ui": [{
        "version": "1.0",
        "createSurface": {
          "surfaceId": "reading",
          "catalogId": "urn:labby:desktop:v1",
          "components": [
            {"id": "root", "component": "Stack", "children": ["title"]},
            {"id": "title", "component": "Text", "text": "Reading list"}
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
   `{"action":"gateway.loadout.get","params":{"name":"Reading Desk"}}` and read
   `app.pages` in order. Each `a2ui` array is ready for the desktop renderer.
   The existing Team checks, loadout edits, staging and removal rules apply.
   Removing a loadout leaves its upstreams and plugins in place.

## Read-only client contract

Send the normal authenticated action request to `POST /v1/gateway` with the
selected workspace's `x-labby-team-id` and the session's normal CSRF header
for browser requests. Use `gateway.loadout.list_state` with empty params for
the ordered page arrays on saved loadouts, or `gateway.loadout.get` with
`params.name` for one desired loadout. A missing `app` means a policy-only
loadout. A pending removal is unavailable. Do not reuse cached data after a
change of caller, gateway, Team or project. A refusal is not an empty result.

For each entry in `app.pages`, serialize **only** its `a2ui` array as JSON
and pass that text to the existing page reader. Each page has its own root.
Keep the sibling `tools` array as metadata. A static Text uses `text`, Row
and Stack use ordered child IDs. Reject unsupported versions, catalogs,
components or bindings visibly on that page. Do not execute events, resolve
paths, call tools or use a credential from the document. A read-only client
needs no preview, server-list or login permission.

## Workspace behavior

The active app selects its own server, skill and agent references, pages
and theme together in the Loadouts view. Light and dark apply within the app
card. Other theme identifiers retain the console colors. Back restores the
preceding selection in this tab. Reloading resets the view.
These are local choices. They do not reconfigure chats, install plugins,
change access, or modify the console theme. A manager can follow a repair
link to the existing server or plugin controls. Navigation requires a click
and never starts sign-in or a server mutation.

After a successful preview, use **Save a copy** with a new public name to
store the active app in the current workspace. This requires management
access and creates an empty route selection. **Export app** downloads the
validated file. **Copy to share** puts the same JSON on the clipboard.
Review public text before sharing the file with another installation,
a Team or a marketplace repository. The recipient chooses where to import
it and provides the endpoint and credentials. No link names, local policy,
bindings or access grants travel with it.
