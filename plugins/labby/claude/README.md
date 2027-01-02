# Labby for Claude

This package teaches your agent how to use Labby. It has the six Labby skills and a connection that starts Labby with `npx -y @dinglebear/labby mcp`. Install this folder with an app that supports Agent Plugins 1.0.

If your app loads skills and MCP settings from files, copy the skill folders to where it looks for skills, and add the connection to the settings you already have. Don't replace your settings file. The hidden folders hold the same files for such apps.

Don't edit anything here. `python3 scripts/generate-native-plugins.py` makes it from `plugins/labby/.apm/skills`.
