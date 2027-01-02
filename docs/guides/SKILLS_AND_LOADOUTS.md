---
title: "Skills and loadouts"
created: "2026-08-18"
updated: "2027-01-02"
---

# Skills and loadouts

A **skill** is a set of instructions for an agent, such as how to review code. Your MCP servers can offer skills, and you decide whose to trust.

A **loadout** is a named set of servers, tools, skills and files. Put it behind an address of its own, and the agents that connect there see only that set.

You can manage both on the command line, over the web API, over MCP and in the web page. All four follow the same rules.

## Choose whose skills to trust

Skills tell your agents what to do, so Labby doesn't trust a server's skills by itself, even when the server says that it has some (the MCP Skills extension, `io.modelcontextprotocol/skills`). Two settings on each server decide:

| Setting | What it means |
| --- | --- |
| `proxy_skills = false` | The default. Labby takes no skills from this server. |
| `proxy_skills = true` | You trust this server's skills. Labby lists and checks them. |
| `expose_skills = null` | Agents see every skill that passed the check. |
| `expose_skills = []` | Agents see none. |
| `expose_skills = [patterns]` | Agents see the skills with these names. `*` stands for any part of a name. |

**An empty list means none, and no list means all.** That differs from the older lists for tools, files and prompts.

A server whose skills you trust needs a name in lowercase letters, digits and hyphens, with no hyphen at either end. The name tells where a skill is from. `labby` is taken.

### With commands

~~~bash
labby skill source list
labby skill source list --upstream github
labby skill source trust github --yes
labby skill source untrust github
labby skill source exposure set github --pattern 'review-*' --pattern deploy
labby skill source exposure clear github
~~~

You can also set them when you add or change a server:

~~~bash
labby server add github --url https://mcp.example.com --proxy-skills true --expose-skill 'review-*'
labby server set github --proxy-skills true --expose-skill 'review-*'
labby server set github --clear-expose-skills
~~~

### From your own programs

Send these to `POST /v1/gateway`, signed in. To see the skills of all servers, or of one:

~~~json
{ "action": "gateway.skills.list", "params": {} }
~~~

~~~json
{ "action": "gateway.skills.list", "params": { "upstream": "github" } }
~~~

To change the settings, use `gateway.update`:

~~~json
{
  "action": "gateway.update",
  "params": {
    "name": "github",
    "patch": {
      "proxy_skills": true,
      "expose_skills": ["review-*"]
    }
  }
}
~~~

The list has one entry for each server: whether it is on and trusted, whether it offers skills, the skills that passed and failed the check, how many were left out, whether the list was cut, how old it is, and an error if there was one. Each skill says where it is from and why agents see it or not. The older `exposed` field is still there:

~~~json
{
  "identity": {
    "provider": { "kind": "mcp_sep", "instance": "github" },
    "source_id": "skill://github/review/SKILL.md"
  },
  "exposed": true,
  "exposure": {
    "status": "exposed",
    "reason": "matched_pattern",
    "matched_pattern": "review-*"
  }
}
~~~

This only explains. Seeing a skill gives nobody the right to use a tool.

### When a server doesn't answer

- The skills of your other servers still show. `skills/list` adds `unreachableUpstreams`, `excludedSkills` and `truncated` to say what is missing.
- `skills/get` looks in the same list. For a valid skill address that the list left out, it can ask the server itself.
- Reading a skill's file checks the address, the trust and your choice again. Knowing the address of a hidden skill doesn't help.
- An unknown server name gives `not_found`, and tells you how to list the right names.
- If Labby's gateway isn't running, you get `runtime_unavailable`, and should start `labby serve` or connect to it again.
- A Labby built without skills says so and names the build you need.

### What is in the log

Each look at the skills is logged with where it came from, the server, whether it is trusted, how many skills were found, offered and refused, the time it took and the kind of error. `skills/list` and `skills/get` log their start, end and errors. If only one server fails, that is logged as such. The text of skills and passwords are never logged.

## What a loadout is

A loadout can only make the choice smaller. It never gives access to something you have turned off on the server itself, or that the person may not use.

**A loadout decides what may be used. A [snippet](../services/SNIPPETS.md) is a script that uses it.** A snippet can use only what the loadout and the person's rights allow, even when it says that it needs more.

Each loadout has:

- a name, and a description if you like
- the MCP servers in it
- switches: `expose_tools`, `expose_resources`, `expose_prompts`, `expose_skills` and `expose_code_mode`
- lists of single things, if you like: `skills`, `snippets` and `files`

**Skills need files.** Agents read a skill as a file, called a resource in MCP. A loadout with skills on and resources off is refused.

**Leave `services` empty for now**, and don't use `--service`. The field is there for Labby's own services, but the check behind it knows none yet, so it refuses any name. This says nothing about which of Labby's own actions Code Mode can use.

## Choose single things

Three lists pick out single things:

| List | What you put in it | Without the list |
| --- | --- | --- |
| `skills` | the skill's address, `skill://…/SKILL.md`, as `skills/list` shows it | every skill that the chosen servers and Labby offer |
| `snippets` | the snippet's name | no saved snippets in Code Mode |
| `files` | the file's ID in Stash, 26 characters | no files from Stash, unless `services` has `stash` |

A list means exactly those things, and `[]` means none. Leaving it out, or setting it to `null` in a patch, means that there is no list. A list can't bring back something that is turned off for agents or that the person may not see. Each takes 1024 entries at most.

- **Skills.** You don't have to choose the server too. Its listed skills are then available, and its tools, files and prompts aren't. You still have to trust its skills. In a Team's loadout, the Team's sign-in is checked for that server as well.
- **Snippets.** Agents find and run them in Code Mode, so `expose_code_mode` has to be on. A listed snippet can't call one that isn't listed, and it can use only the servers in the loadout. If the `snippets` service is chosen too, agents can't make snippets there or run a script of their own through it.
- **Files.** Needs resources or tools. Agents can read, rename, move, share or delete a listed file, if they may do that anyway. They can't save, upload or watch files there, because a new file is on no list. That goes for a new version of a listed file too.

Things that don't exist are accepted, because they may come back. Only their form is checked. If a switch keeps listed things out of reach, such as skills with `expose_skills = false`, you get an error.

~~~toml
[[loadouts]]
name = "standup"
upstreams = []
expose_code_mode = true
skills = ["skill://labby/using-labby/SKILL.md"]
snippets = ["daily-summary"]
files = ["01ARZ3NDEKTSV4RRFFQ69G5FAV"]
~~~

**Do not run an older Labby with these lists.** It doesn't know them, so the loadout would offer every skill again. Remove the loadout or its address before you go back. For the same reason, send the lists you want to keep with `gateway.loadout.update`: it replaces the whole loadout, and a missing list means no list.

## Manage loadouts

### With commands

~~~bash
labby loadout list
labby loadout get operations
labby loadout add operations --upstream github --code-mode
labby loadout set operations --expose-tools false --expose-skills true
labby loadout set operations --clear-upstreams
# Single things. Repeat an option, or put commas between values:
labby loadout add standup --code-mode --snippet daily-summary --skill skill://labby/using-labby/SKILL.md
labby loadout set standup --file 01ARZ3NDEKTSV4RRFFQ69G5FAV
labby loadout set standup --clear-skill-list
# A loadout that is in use changes at the next restart:
labby loadout set operations --expose-tools false --stage-for-restart
labby loadout remove operations --stage-for-restart
~~~

- `add` turns on tools, resources, prompts and skills, and leaves Code Mode off. Turn things off with `--no-tools`, `--no-resources`, `--no-prompts` and `--no-skills`.
- `--skill`, `--snippet` and `--file` replace the whole list of that kind. `--clear-skill-list`, `--clear-snippet-list` and `--clear-file-list` remove the list.
- `set` changes only what you name.
- **If an address uses the loadout right now**, changing or removing it fails with `restart_required`. Add `--stage-for-restart` to save the change. It counts after Labby has restarted.

### From your own programs

~~~json
{ "action": "gateway.loadout.list_state", "params": {} }
~~~

~~~json
{
  "action": "gateway.loadout.add",
  "params": {
    "loadout": {
      "name": "operations",
      "description": "Operations agents",
      "upstreams": ["github"],
      "services": [],
      "expose_tools": false,
      "expose_resources": true,
      "expose_prompts": true,
      "expose_skills": true,
      "expose_code_mode": true
    }
  }
}
~~~

To change only some fields:

~~~json
{
  "action": "gateway.loadout.patch",
  "params": {
    "name": "operations",
    "patch": {
      "expose_tools": false,
      "expose_skills": true
    }
  }
}
~~~

`gateway.loadout.update` replaces the whole loadout. For one that is in use, `gateway.loadout.stage_update` and `gateway.loadout.stage_patch` save the change for the next restart and answer `restart_required=true`. `gateway.loadout.list_state` shows what is saved beside what is running, and which changes wait.

**To remove a loadout that is in use with one restart**, first stage a change to every address that uses it, so that none does. Then call `gateway.loadout.stage_remove`. Labby refuses as long as a saved address still names the loadout. The running one keeps it until the restart.

## Give a loadout an address

A protected route is an address with a sign-in. Name the loadout as its target:

~~~json
{
  "action": "gateway.protected_route.add",
  "params": {
    "route": {
      "name": "operations",
      "enabled": true,
      "public_host": "mcp.example.com",
      "public_path": "/operations",
      "upstream": null,
      "backend_url": "",
      "scopes": ["mcp:read"],
      "health_path": null,
      "target": {
        "kind": "gateway_subset",
        "loadout": "operations"
      }
    }
  }
}
~~~

Use either a loadout, or servers, services and Code Mode listed in the route itself. Not both.

**These addresses change only when Labby restarts.** So adding, changing or removing one directly answers `restart_required`. Use the staged actions, which save the change for the next restart: `gateway.protected_route.stage_add`, `stage_update` and `stage_remove`. `restart_required` and `pending_operation` in the answer compare what is saved with what is running, so undoing a staged change can show that no restart is needed anymore. `gateway.protected_route.list_state` shows what waits.

- The web page stages these changes by itself and marks them **Restart · add/update/remove**.
- The command line stages new routes and changes to a loadout route by itself. Add `--stage-for-restart` when you turn a running one into a direct route, remove a running one, or make more changes while a restart is already waiting.
- Once one such change waits, all later changes to routes wait with it. That way a rename never happens by half.
- Restart `labby serve` to apply them.
- You can't remove a loadout while any route names it, even one that is turned off.

## When Labby refuses a loadout

The error says what to do. You get one when:

- the name is empty or taken
- a server isn't there: add it first, or take it out
- a name belongs to a part of Labby: choose it as a service
- Labby doesn't know the service: see `gateway.supported_services`
- every switch is off
- skills are on and resources are off
- a switch keeps listed skills, snippets or files out of reach: it names the switch
- a route names a loadout that doesn't exist
- you remove a loadout that routes still use: it names the routes

## What agents see when something is off

Labby checks this on every use, and not only in the lists.

| Off | What happens |
| --- | --- |
| Tools | The tools of your servers and of Labby aren't listed and can't be used. Code Mode still works if it is on. |
| Resources | `resources/list` and the list of templates are empty, and `resources/read` is refused. Code Mode still works with text, but `codemode_ui` is gone, and tools lose their links to pages that couldn't be opened here. |
| Prompts | `prompts/list` is empty, and `prompts/get` is refused. |
| Skills | `skills/list` is empty and isn't kept by caches. `skills/get` and reading a skill's file are refused, and Code Mode doesn't know about skills. |
| Code Mode | It can't be used at this address. |

A list is then empty, because that is what apps expect. Reading, getting or running something says that the loadout is the reason, so that an agent doesn't take it for a mistake.

## In the web page

**Loadouts** has a page of its own, `/loadouts`. Its form chooses servers and switches. It can't choose single things yet, and keeps the lists you have when it saves. It won't let you turn on skills without resources. If a loadout is in use, the page saves your change for the next restart and says so.

**Settings**, then **Surfaces**, has the addresses. Choose a loadout for one there, and the fields for a single server are turned off. Changes wait for the next restart, marked **Restart · add/update/remove**. Before you remove an address, here, on the Protected routes page or on a server's page, a question names it and says whether the apps that use it lose access right away or after the restart. If Labby refuses, the error shows there.

**Gateway** counts the skills each server has and offers, beside its tools, files and prompts. The **Skills** page shows which servers you trust, problems with any of them, what was left out, whether the list was cut and how old it is.

## How we test it

~~~bash
cargo check -p labby-gateway --features skills --locked
cargo check -p labby --all-features --locked
cargo test -p labby-gateway --features skills --locked loadout_
cargo test -p labby-gateway --features skills --locked protected_route_rejects_unknown_loadout
cargo test -p labby-gateway --features skills --locked update_upstream_applies_and_clears_expose_skills
cargo test -p labby --lib --features skills --locked route_scope
cargo test -p labby --test cli_contract --all-features --locked
pnpm --dir apps/web exec tsc --noEmit
pnpm --dir apps/web run test:unit
pnpm --dir apps/web run lint
~~~
