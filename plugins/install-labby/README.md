# Install Labby with Claude Code

This plugin helps you install Labby, and connects Claude Code to it. It contains:

- the `install-labby` skill, which guides you through the setup and checks that it works
- a connection to your Labby, at `${user_config.server_url}/mcp`

**Installing the plugin changes nothing on your server.** It doesn't contain Labby, and it has no Claude Code hooks. It never touches `~/.labby/.env`.

## Set it up

| Setting | What to enter |
| --- | --- |
| `server_url` | The address of your Labby. `http://localhost:8765` is suggested, where a fresh Labby on this computer answers. Change it if Labby runs elsewhere, or if `labby setup` chose another port because 8765 was taken. The plugin adds `/mcp`. |
| `api_token` | Your Labby's token. Leave it empty if that address doesn't use one. |

If that address doesn't answer, Claude Code tells you. The plugin never switches to another Labby.

## Install and set up Labby itself

Install Labby on the computer that should run it. The skill guides you. Everything about the server is set there, in Labby's settings page, its files or with its command: sign-in, public addresses, CORS, admin access, logging and the keys for your servers. None of it is a setting of this plugin.

If something on the server is turned off or broken, Labby and `labby doctor` tell you.

For everyday work, also install the `labby` plugin. It has the skills for the gateway, Code Mode and snippets.
