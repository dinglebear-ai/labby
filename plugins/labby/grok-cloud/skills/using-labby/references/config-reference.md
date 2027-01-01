# Configuration Reference

`LABBY_HOME` selects Labby's durable state root and must be absolute. It defaults
to `~/.labby`. Labby reads `.env` and `config.toml` only from that selected root;
it does not consult current-directory or conflicting home fallbacks.

Runtime precedence is CLI flags, process environment (including the selected
`.env`), `config.toml`, then built-in defaults. Existing process values win over
dotenv. Keep secrets in `$LABBY_HOME/.env` and non-secret product preferences in
`$LABBY_HOME/config.toml`. Read `docs/runtime/CONFIG.md` for the complete contract
and use generated environment docs for current keys.

## Env Var Naming Convention

```
LABBY_MCP_HTTP_TOKEN            # static bearer token for Labby HTTP/MCP
LABBY_GW_<NAME>_AUTH_HEADER     # auth header for one gateway upstream
```

Use `docs/generated/env-reference.md` for current Labby-owned env vars. For
gateway auth, prefer `gateway.add`/`gateway.update` with `bearer_token_env` and
let Labby derive `LABBY_GW_<NAME>_AUTH_HEADER` when possible.

## Logging

```
LABBY_LOG=labby=info,labby_apis=warn  # tracing filter directive (default)
LABBY_LOG_FORMAT=json                # emit newline-delimited JSON (for prod/CI)
```

## Code Mode Config

Root `[code_mode]` controls Code Mode limits:

```toml
[code_mode]
enabled = true
mcp_ui_enabled = false
read_tool_enabled = true         # false removes codemode_read
task_promotion = true            # long runs become MCP Tasks where supported
task_after_ms = 2000
input_wait_ms = 1800000          # how long a question to the person may wait
trace_params = true
result_shape_policy = "off"      # off | truncate
timeout_ms = 300000
max_source_bytes = 1048576
max_response_bytes = 24576
max_response_tokens = 6000
max_programmatic_response_bytes = 1048576   # 0 disables; else 1024..=4194304
token_estimate_divisor = 4
max_log_entries = 1000
max_log_bytes = 65536
```

`max_programmatic_response_bytes` caps the larger per-call budget an MCP client
program may request through `tools/call` `_meta`
(`ai.dinglebear.labby/responseBudget`). Tool arguments cannot request it, so
agents keep `max_response_bytes`.

`gateway.code_mode.set` does not accept `max_source_bytes`; edit it through the
typed admin `settings.config.update` surface or the configuration file. The
action accepts the other public fields shown here. `result_shape_policy =
"truncate"` shapes only successful completed final `result` values for
model-facing output. It does not affect sandbox-visible `callTool()` results,
does not retain raw results, and is not redaction.

This is the common model-facing subset. Runtime docs cover semantic search,
widget callbacks, artifacts, runner-pool behavior, per-run call budgets, and
per-call result limits. `trusted_read_only_tools` is retired compatibility input;
it is ignored and grants no read-only authority.

## Config Mutation

Use setup actions and the typed gateway commands instead of direct `.env`
edits when possible. For upstream MCP servers, use `labby server add`, `labby server set`,
`labby server discover`, `labby server import`, and `labby gateway reload`.
Settings that need a restart wait for `settings.restart`; then call
`settings.restart.confirm` with the `id` from `settings.restart.state` within 3
minutes, or Labby puts the old values back.
For operational gateway examples, read `gateway-operations.md`.
