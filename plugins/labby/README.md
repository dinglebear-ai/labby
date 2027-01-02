# Labby client plugins

The canonical skills live in `.apm/skills/`. Self-contained packages for Claude and Codex are checked in under `plugins/labby/claude/` and `plugins/labby/codex/`. Each contains a portable Agent Plugins `plugin.json`, the skill files, and any client-native project files APM can generate. The `.claude-plugin/` manifest at this directory provides the usage skills to existing Claude marketplace consumers; the separate `plugins/install-labby` package owns guided installation and HTTP MCP client configuration.

Install a client package directly with a client that supports Agent Plugins 1.0. File-based clients can copy that package's native skill directory and merge its MCP configuration into their existing settings. See each package's README before copying settings. Regenerate checked-in packages with `python3 scripts/generate-native-plugins.py` and verify them with `--check`.

Other clients can still connect to Labby over MCP; they have no ready-made package here.

Labby server configuration remains owned by the Labby binary, Settings UI, and setup CLI. These packages ship no Claude Code lifecycle hooks.
