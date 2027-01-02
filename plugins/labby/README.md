# Labby's skills for Claude and Codex

This folder holds the six skills that teach agents to use Labby, and the packages made from them.

- `.apm/skills/` has the skills. Edit them only here.
- `claude/` and `codex/` are complete packages: a `plugin.json`, the skills and the files the app looks for. Each has a README that says how to install it.
- `.claude-plugin/` is for people who get the plugin from the Claude marketplace.

To install Labby or connect Claude over HTTP, use the plugin in `plugins/install-labby` instead. Other apps can connect to Labby over MCP, but have no package here.

These packages contain no Claude Code hooks, and never change your Labby's settings. Do that in Labby's settings page or with `labby setup`.

After you change a skill, make the packages again and check them:

```bash
python3 scripts/generate-native-plugins.py
python3 scripts/generate-native-plugins.py --check
```
