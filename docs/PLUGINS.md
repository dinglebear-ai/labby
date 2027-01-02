---
title: "Plugins for Claude and Codex"
created: "2026-07-30"
updated: "2027-01-02"
---

# Plugins for Claude and Codex

Labby's plugins teach Claude and Codex how to use Labby. There are two, and you need only the one that fits:

- **`labby`** has the six skills for everyday work: Code Mode, snippets, your servers and so on.
- **`install-labby`** has a skill that guides you through installing Labby, and connects Claude to a Labby that runs already.

**Neither contains Labby itself.** Installing a plugin never installs, sets up or changes Labby on a server, and there are no Claude Code hooks that do something in the background.

Find both in [dendrite](https://github.com/dinglebear-ai/dendrite), our plugin marketplace. Labby no longer has a marketplace of its own, and doesn't install or remove Claude Code plugins.

## Install Labby first

Choose a release, `vX.Y.Z`. Download its `labby-install.sh` and the checksum, and check both before you run it: `gh attestation verify` proves that we built it, and the SHA-256 file that it arrived whole. The [README](../README.md) has the commands. Then:

```bash
LABBY_INSTALL_VERSION=vX.Y.Z sh ./labby-install.sh
labby setup
```

What the installer does:

- It gets Labby for your system from that release, refuses it if its SHA-256 file is missing or doesn't match, and puts it at `~/.local/bin/labby`.
- It doesn't build from source, unless you set `LABBY_ALLOW_SOURCE_FALLBACK=1`. Even then it keeps to the version you chose.
- It keeps what it installed, and a note about it that only you can read, in `.labby-install/` beside the program.
- `LABBY_INSTALL_ROLLBACK=1` goes back to the version before, without the internet. Your data stays as it is.
- If it is interrupted, the next run first restores what was there. If it can't, it keeps its notes and tells you.

That is all it does. Settings, keys, connections and repair are the job of `labby setup`.

`install.sh` in the top folder, `scripts/install.sh` and the copy that Labby's web page offers are the same script.

## Connect Claude to your Labby

`install-labby` connects over HTTP to a running `labby serve`, at `${user_config.server_url}/mcp`. So a computer with the plugin needs no Labby of its own. The suggested address is `http://localhost:8765`, where a fresh Labby on the same computer answers.

It always sends the token you give it, as `Authorization: Bearer ${user_config.api_token}`. **To sign in with OAuth instead, don't use this connection.** Add the address in the app's own MCP settings, without that header, and sign in there.

When you install `labby` from the Claude marketplace, you get only the skills, and no connection.

If something on the server is turned off or broken, Doctor and the warning in Labby tell you. The plugins don't try to repair it.

## Install the skills with APM

This repository is also an [APM](https://microsoft.github.io/apm/) package. `apm install -g dinglebear-ai/labby` installs the six skills and adds a `labby` MCP server that runs through npm. That entry sets `LABBY_MCP_NO_BUNDLED_SKILLS=1`, so that Labby doesn't list the same skills a second time. See [the skills inside Labby](services/SKILLS.md#skills-that-come-with-labby).

It contains no program and no hooks either. Setting up a server stays with `install-labby` and `labby setup`.

## Packages for one app

`plugins/labby/claude/` and `plugins/labby/codex/` are complete packages: an Agent Plugins `plugin.json`, copies of the six skills, and the same skills where the app looks for them. Other apps can connect to Labby over MCP, but have no package here.

`plugins/labby/` itself stays for people who installed it from the Claude marketplace.

## Change a plugin

The skills live in `plugins/labby/.apm/skills/`. Edit them there, and never in a package or in an app's own copy. The entries in the top folder's `skills/` are links to them. Then run:

```bash
python3 scripts/generate-native-plugins.py
python3 scripts/generate-native-plugins.py --check
```

Commit what that changes. The `native-plugins` job in CI runs it again with APM 0.31.0 and fails if something differs. It also compares the installer plugin's skill.

- If a skill brings a new way of working, also change what the program carries inside and what its tool says about itself. The [contributor rules](../AGENTS.md#plugin-primitives-source-and-regeneration) and the [plugin guide](../plugins/labby/AGENTS.md#primitive-ownership) say how.
- The `# x-release-please-version` mark in `apm.yml` lets Release Please keep its version equal to Labby's.
- `scripts/ci/test_native_plugin_generation.py`, part of `just docs-check`, checks that the suggested address is the one setup uses, and that every package names the same license.
- The [microsandbox skill](../plugins/labby/.apm/skills/implement-in-microsandbox/SKILL.md) guides work in a sandbox that you have allowed. It adds no way to deploy, and changes nothing in production.

To see which commands your Labby has, use `labby help`, or `labby help --all` for all of them. That works offline and comes from the program. What a running Labby offers over MCP is in `lab://catalog`, and can differ.
