---
title: "A2UI Service"
created: "2027-01-01"
updated: "2027-01-01"
---

# A2UI Service

[A2UI](https://a2ui.org) describes an interface as JSON: a list of components from
a catalog, and their data. The client draws it with its own parts, so an agent can
make an interface without any code that runs. The `a2ui` service keeps the
catalogs, checks a surface against them, and shows it through the
[A2UI extension for MCP](../surfaces/MCP.md#a2ui-extension).

An app on top of Labby needs no copy of a catalog or a checker. It puts its catalog
in Labby and asks Labby.

The generated [action catalog](../generated/action-catalog.md) is authoritative
for the exact action schema. No action changes anything, and none requires
`lab:admin`.

| Action | Effect |
| --- | --- |
| `a2ui.catalogs` | Every catalog, the folder for more, and each file there that could not be used, with the reason |
| `a2ui.catalog` | One catalog: its instructions and what each part is for. With `components` or `functions`, their schemas. With `whole`, the file |
| `a2ui.check` | What is wrong with a surface, and where |
| `a2ui.show` | Show a surface to the person |

## Catalogs

Labby speaks A2UI 1.0 and has its two official catalogs, `basic` and `mcp`, built
in. Any other catalog is a JSON file in `$LABBY_HOME/a2ui/catalogs/`, up to 32 files of
4 MiB. Labby sees a new, changed or removed file at the next call, without a restart.

A catalog file needs a `catalogId`, `"protocolVersion": "1.0"` and `components`. Its
`$ref`s can lead to itself and to `common_types.json` of A2UI, and nowhere else: Labby
never fetches a schema. A file that cannot be used is left out and named in `unusable`.

## Checking

`a2ui.check` takes the messages in the order a client gets them, as a list or as the
text of a file. It finds:

- a message that does not fit A2UI 1.0;
- a component or function that the catalog lacks, or with properties it does not allow;
- a function that is called where its catalog does not allow it (`allowedCallers`,
  `requiresUserActivation`);
- a surface without `root`, a component that is not there, one that holds itself, or one
  where the catalog does not allow it (`allowedParents`, `allowedChildren`).

Each problem names its place as a JSON pointer, and the component. `notes` holds what
draws but may not be meant, such as a component that nothing holds.

Inside Labby, `crate::a2ui::check::check` gives the same report, for code that adds
rules of its own.

## Showing

`a2ui.show` refuses a surface with a problem. It always needs `text`, which says the
same in words.

| The client | What it gets |
| --- | --- |
| Draws every catalog of the surface | The surface, and `"drawn": true` |
| Draws no A2UI, or not this catalog | The text, and `"drawn": false` |
| Calls `/v1/a2ui` over HTTP | The checked messages, to draw itself |

In Code Mode, a run shows the last surface that it made or called. A surface with the
id of an earlier one replaces it.

Labby answers no events, so a button on a surface of its own can call a function of the
client, such as `openUrl`, but not send an event. `a2ui.show` refuses a surface that sends
events or sets `sendDataModel`, and messages that call a function.

Labby keeps no surfaces here. Save one as a [Stash](STASH.md) file, such as
`report.a2ui.json`, and hand it to `messages` later. In Code Mode,
`{stash: "<file id>", as: "text"}` does that.
