# Every Labby setting, one line each

Read from the code of PR 1227 at 17de1b845 on December 29, 2026. Tests, fixtures and sample names are left out.

## How to read it

| Mark | Meaning |
|---|---|
| Shown | On the short list. A person sees it. |
| Secret | A password box. The value stays in .env and is never shown again. |
| Folds in | Another name for something in the last column. The old name keeps working. |
| Worked out | Labby finds the value itself. A value somebody set still wins. |
| Advanced | Behind the Advanced switch, in a group. |
| Internal | Labby or its tests set it, or nobody has a reason to touch it. Off the page, still accepted. |
| Does nothing | No code uses the value today. Still accepted, so old files load. |

## Counts

| | Variables | Keys in config.toml |
|---|---|---|
| Shown | 0 | 16 |
| Variable you may need | 1 | 0 |
| Secret | 4 | 0 |
| Folds in | 72 | 21 |
| Worked out | 10 | 2 |
| Advanced | 48 | 98 |
| Internal | 19 | 19 |
| Does nothing | 3 | 10 |
| **Total** | **157** | **166** |

The 12 lists below (servers, routes, skill sources and so on) are things you add, not settings, and are not counted.

## Variables

| Variable | What it does | When you leave it out | Mark | Where it goes | Read in |
|---|---|---|---|---|---|
| `LABBY_HOME` | Folder that holds everything Labby keeps: settings, secrets, databases. | ~/.labby | Variable you may need | stays an environment variable: it says where config.toml is | labby-gateway/upstream/auth.rs:47, labby-gateway/upstream/pool/connect_stdio.rs:636 +12 |
| `LABBY_MCP_HTTP_TOKEN` | The password-like token programs send to get in. The CLI also sends it. | none | Secret | stays in .env | labby/cli/serve.rs:1496, labby/dispatch/setup/bootstrap.rs:17 +2 |
| `LABBY_RECOVERY_KEY_PATH` | File with the key that seals and opens Labby's backups. | none | Secret | stays in .env, shown on the Backup page | labby/durable_state.rs:19 |
| `LABBY_GOOGLE_CLIENT_SECRET` | Google's secret for signing people in. | none | Secret | the one "client secret" box of the chosen sign-in | labby/config.rs:1581 |
| `LABBY_AUTHELIA_CLIENT_SECRET` | Authelia's secret for signing people in. | none | Secret | the one "client secret" box of the chosen sign-in | labby/config.rs:1589 |
| `LABBY_MCP_HTTP_HOST` | Which network Labby listens on. | 127.0.0.1 | Folds in | mcp.host | labby/cli/serve.rs:400, labby/composition/config_check.rs:214 +3 |
| `LABBY_MCP_HTTP_PORT` | Port Labby listens on. | 8765 | Folds in | mcp.port | labby/cli/serve.rs:405, labby/dispatch/setup/dispatch.rs:557 +2 |
| `LABBY_SERVICE_HOST` | Same as above, handed to the macOS service installer. | 127.0.0.1 | Folds in | mcp.host | labby/cli/setup/onboarding.rs:1802 |
| `LABBY_SERVICE_PORT` | Same as above, handed to the macOS service installer. | 8765 | Folds in | mcp.port | labby/cli/setup/onboarding.rs:1803 |
| `LABBY_PUBLIC_URL` | Web address people use to open Labby. | none | Folds in | public_urls.app | labby-gateway/gateway/oauth_lifecycle/probe.rs:206, labby/api/host_validation.rs:155 +3 |
| `LABBY_MCP_GATEWAY_URL` | Web address MCP clients use, when it differs. | same as the app | Folds in | public_urls.mcp_gateway (Advanced; empty means the same address) | labby/config.rs:593 |
| `LABBY_GOOGLE_CALLBACK_URL` | Where Google sends people back after signing in. | public address + /auth/google/callback | Worked out | worked out from the public address; an old value still wins | labby/config.rs:1582 |
| `LABBY_GOOGLE_CALLBACK_PATH` | Only the last part of that address. | /auth/google/callback | Worked out | worked out from the public address; an old value still wins | labby/config.rs:1583 |
| `LABBY_API_BASE_URL` | Where the first-owner setup command finds the running Labby. | http://127.0.0.1:8765 | Worked out | worked out from mcp.host and mcp.port; an old value still wins | labby/dispatch/setup/access_bootstrap.rs:230 |
| `LABBY_MCP_ALLOWED_HOSTS` | Extra host names Labby answers to. Added to the list in config.toml. | none | Folds in | mcp.allowed_hosts (Advanced) | labby/api/host_validation.rs:156, labby/composition/config_check.rs:217 |
| `LABBY_CORS_ORIGINS` | Other web pages whose scripts may call Labby. Replaces the list in config.toml. | local only | Folds in | api.cors_origins (Advanced) | labby/api/router.rs:1413 |
| `LABBY_AUTH_MODE` | Token only, or sign-in through a provider. | bearer | Folds in | auth.provider: one choice "How people sign in" | labby/config.rs:1615, labby/dispatch/setup/bootstrap.rs:52 +1 |
| `LABBY_AUTH_PROVIDER` | Which provider: Google, Authelia, Linear, OpenID or team. | worked out from the filled-in credentials | Folds in | auth.provider: one choice "How people sign in" | labby/config.rs:1385, labby/proxy/oauth.rs:120 |
| `LABBY_GOOGLE_CLIENT_ID` | Google's ID for this Labby. | none | Folds in | the one "client ID" box of the chosen sign-in | labby/config.rs:1580 |
| `LABBY_AUTHELIA_CLIENT_ID` | Authelia's ID for this Labby. | none | Folds in | the one "client ID" box of the chosen sign-in | labby/config.rs:1588 |
| `LABBY_LINEAR_CLIENT_ID` | Linear's ID for this Labby. | none | Folds in | the one "client ID" box of the chosen sign-in | labby/config.rs:1594 |
| `LABBY_OIDC_CLIENT_ID` | The OpenID login's ID for this Labby. | none | Folds in | the one "client ID" box of the chosen sign-in | labby/config.rs:1599 |
| `LABBY_AUTHELIA_ISSUER_URL` | Address of Authelia. | none | Folds in | the one "sign-in address" box of the chosen sign-in | labby/config.rs:1587 |
| `LABBY_OIDC_ISSUER_URL` | Address of the OpenID login. | none | Folds in | the one "sign-in address" box of the chosen sign-in | labby/config.rs:1599 |
| `LABBY_MCP_TEAM_ISSUER_URL` | Address of the team sign-in. | none | Folds in | the one "sign-in address" box of the chosen sign-in | labby/config.rs:1602 |
| `LABBY_LINEAR_MCP_UPSTREAM` | Sign in through this connected server instead of a Linear app. | none | Folds in | the one "sign in through" picker of the chosen sign-in | labby/config.rs:1391 |
| `LABBY_MCP_TEAM_UPSTREAM` | Connected server that handles the team sign-in. | none | Folds in | the one "sign in through" picker of the chosen sign-in | labby/config.rs:1412 |
| `LABBY_LINEAR_WORKSPACE_ID` | The one Linear workspace that may sign in. | none | Folds in | auth.linear_workspace_id, shown only for Linear | labby/config.rs:1595 |
| `LABBY_LINEAR_MCP_URL` | Labby fills this in from the connected server. A value from outside is ignored. | worked out | Internal | never set by a person | labby/config.rs:1381 |
| `LABBY_MCP_TEAM_URL` | Labby fills this in from the connected server. A value from outside is ignored. | worked out | Internal | never set by a person | labby/config.rs:1381 |
| `LABBY_AUTH_ADMIN_EMAIL` | Emails of the people who may change everything. | none | Folds in | auth.admin_email | labby/config.rs:1768 |
| `LABBY_AUTH_ALLOWED_EMAIL_DOMAINS` | Email domains whose people may sign in. | none | Folds in | auth.allowed_email_domains | labby/config.rs:1653 |
| `LABBY_AUTH_VIEWER_EMAIL_DOMAINS` | Email domains whose people may sign in and only look. | none | Folds in | auth.viewer_email_domains (Advanced) | labby/config.rs:1659 |
| `LABBY_AUTH_PERSONAL_OAUTH_RETURN_ORIGINS` | Other sites a personal sign-in may send the browser back to. | none | Folds in | auth.personal_oauth_return_origins (Advanced) | labby/config.rs:1665 |
| `LABBY_AUTH_ALLOWED_REDIRECT_URIS` | Apps that may finish a sign-in, by return address. Replaces the built-in list. | ChatGPT and Claude patterns | Folds in | auth.allowed_client_redirect_uris (Advanced) | labby/config.rs:1647 |
| `LABBY_AUTH_ENABLE_DYNAMIC_REGISTRATION` | Lets new apps introduce themselves to Labby. | on | Folds in | auth.enable_dynamic_registration (Advanced) | labby/config.rs:1618 |
| `LABBY_AUTH_SCOPES_SUPPORTED` | Permission names Labby accepts at its main address. | lab:read, lab, lab:admin | Advanced | new key auth.scopes_supported; today it exists only as a variable | labby-auth/config.rs:1035 |
| `LABBY_AUTH_MACHINE_CLIENTS_JSON` | Programs that sign in on their own. | none | Folds in | [[auth.machine_clients]] (Advanced) | labby/config.rs:1794 |
| `LABBY_AUTH_ENTERPRISE_ISSUERS_JSON` | Company identity servers Labby trusts. | none | Folds in | [[auth.enterprise_issuers]] (Advanced) | labby/config.rs:1800 |
| `LABBY_GOOGLE_SCOPES` | What Labby asks Google for. | openid, email, profile | Folds in | auth.google_scopes (Advanced) | labby/config.rs:1584 |
| `LABBY_AUTHELIA_TRUSTED_PRIVATE_ORIGIN` | Allows an Authelia on a private address. | none | Folds in | auth.authelia_trusted_private_origin (Advanced) | labby/config.rs:1590 |
| `LABBY_AUTHELIA_CA_CERT_PATH` | Certificate file for a private Authelia. | none | Folds in | auth.authelia_ca_certificate_path (Advanced) | labby/config.rs:1591 |
| `LABBY_AUTH_ACCESS_TOKEN_TTL_SECS` | How long an app stays signed in before it renews. | 1 hour | Folds in | auth.access_token_ttl_secs (Advanced) | labby/config.rs:1753 |
| `LABBY_AUTH_REFRESH_TOKEN_TTL_SECS` | How long until people must sign in again. | 30 days | Folds in | auth.refresh_token_ttl_secs (Advanced) | labby/config.rs:1758 |
| `LABBY_AUTH_CODE_TTL_SECS` | How long a one-time sign-in code works. | 5 minutes | Folds in | auth.auth_code_ttl_secs (Advanced) | labby/config.rs:1763 |
| `LABBY_AUTH_REGISTER_REQUESTS_PER_MINUTE` | New apps that may register per minute, per address. | 20 | Folds in | auth.register_requests_per_minute (Advanced, "Sign-in limits") | labby/config.rs:1773 |
| `LABBY_AUTH_AUTHORIZE_REQUESTS_PER_MINUTE` | Sign-in tries per minute, per address. | 60 | Folds in | auth.authorize_requests_per_minute (Advanced, "Sign-in limits") | labby/config.rs:1780 |
| `LABBY_AUTH_TOKEN_REQUESTS_PER_MINUTE` | Token renewals per minute, per address. | 120 | Folds in | auth.token_requests_per_minute (Advanced, "Sign-in limits") | labby/config.rs:1787 |
| `LABBY_AUTH_MAX_PENDING_OAUTH_STATES` | Sign-ins that may be half finished at once. | 1024 | Folds in | auth.max_pending_oauth_states (Advanced, "Sign-in limits") | labby/config.rs:1807 |
| `LABBY_AUTH_CODEX_ISSUER_COMPATIBILITY` | Workaround for Codex apps that can't finish signing in. | off | Folds in | auth.codex_issuer_compatibility (Advanced) | labby/config.rs:1814 |
| `LABBY_AUTH_SQLITE_PATH` | File with the sign-in records. | auth.db in Labby's folder | Folds in | auth.sqlite_path (Advanced, "File locations") | labby/config.rs:1626, labby/durable_state.rs:28 |
| `LABBY_AUTH_KEY_PATH` | File with the key that signs Labby's own tokens. | auth-jwt.pem in Labby's folder | Folds in | auth.key_path (Advanced, "File locations") | labby/config.rs:1634, labby/durable_state.rs:29 |
| `LABBY_AUTH_BOOTSTRAP_SECRET` | Nothing reads it any more. | none | Does nothing | accepted and ignored | labby/config.rs:1642 |
| `LABBY_TOKEN_ENCRYPTION_KEY` | Key that locks saved sign-ins of people. | setup makes one | Worked out | Labby makes it when it is missing and nothing is locked with one yet | labby/config.rs:1833, labby/dispatch/setup/bootstrap.rs:18 |
| `LABBY_OAUTH_ENCRYPTION_KEY` | Key that locks saved sign-ins to connected servers. | none, and the feature stops without it | Worked out | Labby makes it when it is missing and nothing is locked with one yet | labby-auth/state.rs:498, labby-gateway/gateway/oauth_lifecycle/probe.rs:202 +2 |
| `LABBY_ACTOR_KEY_SECRET` | Key that hides who did what in the activity log. | Labby makes one | Worked out | already made by Labby | labby/observability/activity.rs:17 |
| `LABBY_WEB_UI_AUTH_DISABLED` | Opens the web app without signing in. For development. | off | Folds in | web.disable_auth (Advanced, "Dangerous") | labby/config.rs:302 |
| `LABBY_WEB_UI_DISABLE_AUTH` | Older name of the same switch. | off | Folds in | web.disable_auth (Advanced, "Dangerous") | labby/config.rs:303 |
| `LABBY_HOST_VALIDATION_DISABLED` | Turns off the check of the host name. For tests. | off | Internal | stays for tests; doctor already warns | labby/api/host_validation.rs:138, labby/composition/config_check.rs:220 |
| `LABBY_DEV_MODE` | Lets web pages on ports 3000, 5173 and 8080 call Labby. | off | Folds in | api.dev_mode (Advanced, "Development") | labby/config.rs:209 |
| `LABBY_WEB_ASSETS_DIR` | Folder with another build of the web app. | the built-in one | Folds in | web.assets_dir (Advanced, "Development") | labby/cli/serve.rs:1266 |
| `LABBY_LOG` | How much detail the logs hold. | labby=info,rmcp=warn | Folds in | log.filter | labby/entrypoint.rs:91 |
| `LABBY_LOG_FORMAT` | Logs as text or as JSON lines. | text | Folds in | log.format (Advanced) | labby/entrypoint.rs:126 |
| `LABBY_LOG_COLOR` | Colors in the terminal's log lines. | automatic | Folds in | log.color (Advanced) | labby/entrypoint.rs:217 |
| `LABBY_LOG_DIR` | Folder for the log files. | logs in Labby's folder | Folds in | log.dir (Advanced, "File locations") | labby/config.rs:3330 |
| `LABBY_SYMBOLS` | Plain letters instead of symbols in the terminal. | unicode | Folds in | output.symbols (Advanced) | labby/config.rs:223, labby/output/theme.rs:95 |
| `LABBY_GW_UPSTREAM_STDERR` | How loudly the error output of local servers is logged. | debug | Folds in | gateway.upstream_stderr_level (Advanced) | labby-gateway/upstream/pool/stdio_stderr.rs:152 |
| `LABBY_MCP_TRANSPORT` | Web server, terminal pipe or socket. | http | Worked out | follows from the command: `labby serve` or `labby mcp`; mcp.transport stays (Advanced) | labby/cli/serve.rs:366, labby/dispatch/setup/dispatch.rs:549 |
| `LABBY_MCP_UNIX_SOCKET_PATH` | Socket file to listen on. | none | Folds in | mcp.socket_path (Advanced, "Socket") | labby/unix_listener.rs:124 |
| `LABBY_MCP_UNIX_SOCKET_MODE` | Who may open the socket file, as file permissions. | 0660 | Folds in | mcp.socket_mode (Advanced, "Socket") | labby/unix_listener.rs:151 |
| `LABBY_MCP_UNIX_SOCKET_UID` | Owner of the socket file. | Labby's user | Folds in | mcp.socket_uid (Advanced, "Socket") | labby/unix_listener.rs:161 |
| `LABBY_MCP_UNIX_SOCKET_GID` | Group of the socket file. | Labby's group | Folds in | mcp.socket_gid (Advanced, "Socket") | labby/unix_listener.rs:166 |
| `LABBY_MCP_UNIX_PEER_UID` | Only this user may connect to the socket. | anyone allowed by the file | Folds in | mcp.peer_uid (Advanced, "Socket") | labby/unix_listener.rs:178 |
| `LABBY_MCP_UNIX_PEER_GID` | Only this group may connect to the socket. | anyone allowed by the file | Folds in | mcp.peer_gid (Advanced, "Socket") | labby/unix_listener.rs:183 |
| `LABBY_INTEGRATED_TRUSTED_HOST` | Lets another program on this machine sign people in for Labby. | off | Advanced | new table [mcp.trusted_host], one block instead of 7 loose variables | labby/cli/serve.rs:1378 |
| `LABBY_TRUSTED_HOST_CURRENT_KEY_ID` | Name of that program's key. | none | Advanced | [mcp.trusted_host] | labby/cli/serve.rs:1395 |
| `LABBY_TRUSTED_HOST_CURRENT_PUBLIC_KEY` | That program's public key. | none | Advanced | [mcp.trusted_host] | labby/cli/serve.rs:1397 |
| `LABBY_TRUSTED_HOST_PREVIOUS_KEY_ID` | Name of the key before, while changing keys. | none | Advanced | [mcp.trusted_host] | labby/cli/serve.rs:1409 |
| `LABBY_TRUSTED_HOST_PREVIOUS_PUBLIC_KEY` | The key before, while changing keys. | none | Advanced | [mcp.trusted_host] | labby/cli/serve.rs:1410 |
| `LABBY_TRUSTED_HOST_AUTHORITY_GENERATION` | Number to raise when that program starts over. | none | Advanced | [mcp.trusted_host] | labby/cli/serve.rs:1399 |
| `LABBY_CORE_PROVIDER_SOCKET_PATH` | Socket of that program's own tools. | none | Advanced | [mcp.trusted_host] | labby/cli/serve.rs:2980 |
| `LABBY_ADMIN_ENABLED` | Shows the internal audit tool to agents. | off | Folds in | admin.enabled (Advanced) | labby/registry.rs:701 |
| `LABBY_SHOW_ALL` | Nothing uses it any more. | off | Does nothing | accepted and ignored, like mcp.show_all | labby/config.rs:205 |
| `LABBY_MCP_NO_BUNDLED_SKILLS` | Leaves out the skills that ship with Labby, for a client that has them already. | off | Advanced | only for `labby mcp`, same as --no-bundled-skills | labby/cli/serve.rs:106 |
| `LABBY_CONFIG_WATCH` | Reloads when a settings file is saved. | on | Advanced | new key gateway.watch_config; today only a variable | labby/config/watch.rs:72 |
| `LABBY_MCP_CATALOG_NOTIFICATION_TIMEOUT_MS` | How long to wait while telling one client the tool list changed. | 5 seconds | Folds in | mcp.catalog_notification_timeout_ms (Advanced, "Tool list updates") | labby/config.rs:237 |
| `LABBY_MCP_CATALOG_COALESCE_MS` | Waits this long to bundle tool list changes. | 0.25 seconds | Advanced | new table [mcp.catalog] (Advanced, "Tool list updates") | labby/mcp/catalog_coalesce.rs:59 |
| `LABBY_MCP_CATALOG_MAX_HOLD_MS` | Longest a change is held back. | 5 seconds | Advanced | [mcp.catalog] | labby/mcp/catalog_coalesce.rs:68 |
| `LABBY_MCP_CATALOG_CHURN_THRESHOLD` | Changes in the window before the log warns. | 4 | Advanced | [mcp.catalog] | labby/mcp/catalog_churn.rs:61 |
| `LABBY_MCP_CATALOG_CHURN_WINDOW_SECS` | Length of that window. | 1 minute | Advanced | [mcp.catalog] | labby/mcp/catalog_churn.rs:52 |
| `LABBY_PROTECTED_MCP_CONNECT_TIMEOUT_SECS` | How long to wait to reach a protected route's server. | 10 seconds | Folds in | api.protected_mcp_connect_timeout_secs (Advanced, "Waiting times") | labby/config.rs:229 |
| `LABBY_GATEWAY_MCP_LIST_WARM_TIMEOUT_MS` | How long to wait for servers when a client asks for the tool list. | 5 seconds | Folds in | gateway.mcp_list_warm_timeout_ms (Advanced, "Waiting times") | labby-gateway/gateway/runtime.rs:1001 |
| `LABBY_UPSTREAM_DISCOVERY_CONCURRENCY` | Servers contacted at the same time at start. | 3 | Folds in | gateway.upstream_discovery_concurrency (Advanced) | labby-gateway/upstream/pool/helpers.rs:516 |
| `LABBY_UPSTREAM_MAX_RESPONSE_BYTES` | Largest answer accepted from a server. | 10 MB, 24 MB for skills | Folds in | gateway.upstream_max_response_bytes (Advanced) | labby-gateway/upstream/pool/helpers.rs:318 |
| `LABBY_GW_UPSTREAM_MAX_IN_FLIGHT` | Calls to one server at the same time. | 8 | Advanced | new key gateway.max_calls_per_server; today only a variable | labby-gateway/upstream/pool/helpers.rs:177 |
| `LABBY_STDIO_OAUTH_CALLBACK_PORT` | Fixed port for a sign-in started from `labby mcp`. | any free port | Advanced | new key oauth.callback_port; today only a variable | labby/oauth/upstream_stdio.rs:79 |
| `LABBY_STDIO_SANDBOX_REQUIRED` | Runs local servers locked in a sandbox. | off | Advanced | new key gateway.sandbox: off, landlock or bubblewrap | labby-gateway/upstream/pool/connect_stdio.rs:278 |
| `LABBY_STDIO_SANDBOX_BACKEND` | Which sandbox. | landlock | Advanced | new key gateway.sandbox, the same one | labby-gateway/upstream/pool/connect_stdio.rs:43, labby/stdio_sandbox.rs:39 |
| `LABBY_OPENAPI_MCP_BIN` | Program that turns an API description into a server. | none, and the feature stops without it | Worked out | found beside the labby program; an old value still wins | labby-gateway/security/guided_openapi.rs:10 |
| `LABBY_OPENAPI_SPEC_ROOT` | Folder with API descriptions. | none, and the feature stops without it | Worked out | specs in Labby's folder; an old value still wins | labby-gateway/security/guided_openapi.rs:11 |
| `LABBY_CLI_MCP_MANIFEST_ROOT` | Folder with descriptions of command-line tools. | none, and the feature stops without it | Worked out | cli-tools in Labby's folder; an old value still wins | labby-gateway/security/guided_cli.rs:52 |
| `LABBY_GATEWAY_USAGE_DISABLED` | Stops counting which tools are used. | off | Advanced | new key gateway.usage_counts; today only a variable | labby/config/paths.rs:160 |
| `LABBY_CODE_MODE_JOURNAL_DISABLED` | Stops keeping the steps of Code Mode runs. | off | Advanced | new key code_mode.journal; today only a variable | labby/config/paths.rs:153 |
| `LABBY_CODE_MODE_WIDGET_CALLBACKS` | Lets a widget call a hidden tool by name. | off | Folds in | code_mode.widget_callbacks (Advanced) | labby/config.rs:214 |
| `LABBY_CODE_MODE_MAX_CALLS_PER_RUN` | Tool calls one program may make. | 512 | Folds in | code_mode.max_calls_per_run (Advanced, "Code Mode limits") | labby-codemode/config.rs:69 |
| `LABBY_CODE_MODE_CALLTOOL_RESULT_MAX_MIB` | Largest result one call may bring back. | 8 MB | Folds in | code_mode.calltool_result_max_mib (Advanced, "Code Mode limits") | labby-codemode/config.rs:94 |
| `LABBY_CODE_MODE_ARTIFACT_MAX_MIB` | Largest single file a program may save. | 8 MB | Folds in | code_mode.artifact_max_mib (Advanced, "Saved results") | labby-codemode/artifacts/config.rs:96 |
| `LABBY_CODE_MODE_ARTIFACT_MAX_STORE_MIB` | Space for all saved files. | 4 GB | Folds in | code_mode.artifact_max_store_mib (Advanced, "Saved results") | labby-codemode/artifacts/config.rs:123 |
| `LABBY_CODE_MODE_ARTIFACT_RETENTION_RUNS` | Runs whose files are kept. | 200 | Folds in | code_mode.artifact_retention_runs (Advanced, "Saved results") | labby-codemode/artifacts/config.rs:67 |
| `LABBY_CODE_MODE_AUTO_ARTIFACT_THRESHOLD_BYTES` | Answers larger than this are saved as a file. | 24 KB | Advanced | new key code_mode.artifact_auto_bytes, beside the other three | labby-codemode/response_artifacts.rs:11 |
| `LABBY_CODE_MODE_POOL_SIZE` | Program runners kept ready. | 2 | Advanced | new table [code_mode.runner] | labby-codemode/pool/config.rs:9 |
| `LABBY_CODE_MODE_POOL_MAX_OVERFLOW` | Extra runners when busy. | 8 | Advanced | [code_mode.runner] | labby-codemode/pool/config.rs:13 |
| `LABBY_CODE_MODE_POOL_RECYCLE_AFTER` | Uses before a runner is replaced. | 100 | Advanced | [code_mode.runner] | labby-codemode/pool/config.rs:11 |
| `LABBY_CODE_MODE_RUNNER_EXE` | Another runner program. | Labby itself | Advanced | [code_mode.runner] | labby-codemode/pool.rs:159, labby/testkit/notification_http.rs:107 |
| `LABBY_CODE_MODE_RUNNER_BACKEND` | Runs programs in a normal process or a small virtual machine. | process | Advanced | [code_mode.runner] | labby-codemode/runner_backend.rs:13, labby/dispatch/setup/host_service/microsandbox_image.rs:15 |
| `LABBY_CODE_MODE_MICROSANDBOX_EXE` | Program that starts the virtual machines. | none | Advanced | [code_mode.runner] | labby-codemode/runner_backend.rs:15, labby/dispatch/setup/host_service/microsandbox_image.rs:16 |
| `LABBY_CODE_MODE_MICROSANDBOX_IMAGE` | Disk image of the virtual machines. | none | Advanced | [code_mode.runner] | labby-codemode/runner_backend.rs:17, labby/dispatch/setup/host_service/microsandbox_image.rs:17 |
| `LABBY_CODE_MODE_MICROSANDBOX_MAX_RUNNERS` | Virtual machines at the same time. | 4 | Advanced | [code_mode.runner] | labby-codemode/pool/config.rs:16 |
| `LABBY_CODE_MODE_MICROSANDBOX_HELPER_TIMEOUT_MS` | How long starting one may take. | 5 seconds | Advanced | [code_mode.runner] | labby-codemode/pool/microsandbox.rs:44 |
| `LABBY_CODE_MODE_SANDBOX_PROFILE_JSON` | Rules for programs that run whole workloads. | none | Advanced | [code_mode.runner] | labby-codemode/sandbox.rs:141 |
| `LABBY_CODE_MODE_GIT_EXE` | Another git program. | the system's git | Advanced | new table [programs], with op and tailscale | labby-codemode/git/executable.rs:8 |
| `LABBY_TAILSCALE_BIN` | Another tailscale program. | tailscale | Advanced | new table [programs] | labby/cli/proxy.rs:162, labby/dispatch/doctor/preflight.rs:190 |
| `LABBY_OP_PROGRAM` | Another 1Password program. | op | Advanced | new table [programs] | labby/config/onepassword.rs:18 |
| `LABBY_SERVER_URL` | The Labby that commands on this computer talk to. | the one on this computer | Folds in | cli.current_context, set by `labby auth login` or `labby context add` | labby/cli/completion_cache.rs:216, labby/cli/context.rs:63 +5 |
| `LABBY_PROXY_BEARER_TOKEN` | Token for a server shared with `labby proxy`. Not Labby's own token. | made by setup | Advanced | stays in .env; only for `labby proxy` | labby/proxy/config.rs:7 |
| `LABBY_ENABLE_ANDROID_SDK` | Installs the Android tools during setup. | off | Folds in | setup.install_android_sdk (Advanced, "Setup") | labby/config.rs:219 |
| `LABBY_TAILSCALE_HOSTNAME` | This machine's name on Tailscale, during setup. | the host's name | Advanced | only for `labby setup --provision` | labby/dispatch/setup/provision.rs:31 |
| `LABBY_SKIP_SETUP` | Skips the first-run questions. | off | Folds in | LABBY_INSTALL_NO_SETUP and `labby setup --no-setup` (installer group) | labby/cli/setup.rs:865 |
| `LABBY_HOST_WATCHDOG` | Adds a watcher that restarts a stuck service. | off | Advanced | only while installing the service | labby/dispatch/setup/host_service.rs:1277 |
| `LABBY_LAUNCHD_LABEL` | Name of the macOS service. | ai.dinglebear.labby | Advanced | only while installing the service | labby/dispatch/setup/host_service/launchd.rs:89 |
| `LABBY_SERVICE_BIN` | Program the macOS service starts. | ~/.local/bin/labby | Internal | Labby hands this to its own installer | labby/cli/setup/onboarding.rs:1801 |
| `LABBY_ACCESS_MIGRATION_EVIDENCE` | File that approves one upgrade of the people database. | none | Advanced | only for `labby state access migrate` | labby/access/migrations.rs:639, labby/dispatch/setup.rs:61 |
| `LABBY_INSTALL_DIR` | Where the installer puts Labby. | ~/.local/bin | Advanced | only for the installer | labby/cli/update.rs:120, labby/self_update.rs:226 |
| `LABBY_INSTALL_REPO` | Where the installer downloads from. | dinglebear-ai/labby | Advanced | only for the installer | labby/self_update.rs:227 |
| `LABBY_INSTALL_CHANNEL` | Finished versions or early ones. | stable | Advanced | only for the installer | labby/self_update.rs:224 |
| `LABBY_INSTALL_VERSION` | Which version to install. | latest | Advanced | only for the installer | labby/self_update.rs:225 |
| `LABBY_INSTALL_NO_SETUP` | Installs without the first-run questions. | off | Advanced | only for the installer | labby/self_update.rs:228 |
| `LABBY_INSTALL_ROLLBACK` | Goes back to the version before. | off | Advanced | only for the installer | labby/self_update.rs:15 |
| `LABBY_INSTALL_LOCAL_BINARY` | Installs a file from this computer. | none | Advanced | only for the installer | labby/self_update.rs:16 |
| `LABBY_INSTALL_LOCAL_SHA256` | Fingerprint that file must have. | none | Advanced | only for the installer | labby/self_update.rs:17 |
| `LABBY_ALLOW_SOURCE_FALLBACK` | Builds Labby itself when the download fails. | off | Advanced | only for the installer | labby/self_update.rs:229 |
| `LABBY_INSTALL_RECOVER_ONLY` | Finishes an update that was cut off. | off | Internal | the updater sets it | labby/self_update.rs:14 |
| `LABBY_INSTALL_EXPECTED_VERSION` | Version the updater expects back. | none | Internal | the updater sets it | labby/self_update.rs:743 |
| `LABBY_INSTALL_EXPECTED_CHANNEL` | Kind of version the updater expects back. | none | Internal | the updater sets it | labby/self_update.rs:744 |
| `LABBY_MCP_PUBLIC_URL` | Only a check looks at the name; nothing uses its value. | none | Does nothing | dropped from that check | labby/installation/readiness.rs:151 |
| `LABBY_AGENT_RUN` | Labby marks the agents it starts with this. | set by Labby | Internal | never set by a person | labby-agent-host/provider/detached.rs:15 |
| `LABBY_SHELL_SECRET` | Labby's terminal uses this to trust its own shell. | set by Labby | Internal | never set by a person | labby-agent-host/host/terminal/integration.rs:107 |
| `LABBY_SPAWN_DEPTH` | Stops a Labby from starting itself in a loop. | set by Labby | Internal | never set by a person | labby/cli/serve.rs:461, labby/proxy/mcp_json.rs:315 |
| `LABBY_MCP_FORCE_STANDALONE` | Labby starts a helper copy of itself with this. | set by Labby | Internal | never set by a person | labby/cli/serve.rs:477, labby/proxy/mcp_json.rs:308 |
| `LABBY_MCP_PROXY_AGGREGATE` | Labby starts a helper copy of itself with this. | set by Labby | Internal | never set by a person | labby/cli/serve.rs:445, labby/proxy/mcp_json.rs:312 |
| `LABBY_E2E_TEAM_ID` | For Labby's own tests. | none | Internal | tests only | labby/cli.rs:88 |
| `LABBY_E2E_BOOTSTRAP_STATIC_OWNER` | For Labby's own tests. | off | Internal | tests only | labby/cli/serve.rs:585, labby/mcp/server.rs:1447 |
| `LABBY_HOST_SERVICE_FAIL_AFTER` | For Labby's own tests. | none | Internal | tests only | labby/dispatch/setup/host_service.rs:1325 |
| `LABBY_PROXY_TEST_RENEW_MS` | For Labby's own tests. | none | Internal | tests only | labby/proxy/oauth.rs:176 |
| `LABBY_TEST_GOOGLE_TOKEN_ENDPOINT` | For Labby's own tests. | none | Internal | tests only | labby-auth/state.rs:484 |
| `LABBY_TEST_GOOGLE_JWKS_ENDPOINT` | For Labby's own tests. | none | Internal | tests only | labby-auth/state.rs:485 |
| `LABBY_GATEWAY_ISOLATED_TEST` | For Labby's own tests. | none | Internal | tests only | labby-gateway/upstream/test_isolation.rs:4 |

### Other names

| Variable | What it does | When you leave it out | Mark | Where it goes |
|---|---|---|---|---|
| `CLAUDE_PLUGIN_OPTION_SERVER_URL` | The Labby that the Claude plugin talks to. | none | Advanced | filled in by Claude from the plugin's own settings |
| `CLAUDE_PLUGIN_OPTION_API_TOKEN` | The token that the Claude plugin sends. | none | Advanced | filled in by Claude from the plugin's own settings |
| `OPENAPI_<name>_TOKEN` | Token for one API you added. | none | Advanced | stays in .env, one for each API |
| `OPENAPI_<name>_API_KEY` | Key for one API you added. | none | Advanced | stays in .env, one for each API |
| `TS_AUTHKEY` | Joins this machine to Tailscale during setup. | none | Advanced | only for `labby setup --provision` |
| `TAILSCALE_TAILNET` | Nothing reads it, though the Settings page says so. | none | Does nothing | accepted and ignored |
| `LABBY_LOCAL_LOGS_*` | Five names in the sample settings file that no code reads. | none | Does nothing | taken out of the sample file |
| `LABBY_SETUP_*` | Eleven answers the installer passes to the first-run questions. | asked | Advanced | only for the installer |
| `LABBY_INSTALL_TARGET, _DOWNLOAD_TO` | Downloads Labby for another machine. | none | Internal | Labby uses these for new devices |

## Keys in config.toml

| Key | What it does | When you leave it out | Mark | Other names, or where it goes | On the Settings page today |
|---|---|---|---|---|---|
| `config_version` | Version of the file's layout. Labby writes it. | 1 | Internal | never set by a person |  |
| `output.format` | Commands answer in text or JSON. | text | Advanced |  | can be changed |
| `output.symbols` | Plain letters instead of symbols in the terminal. | unicode | Advanced | LABBY_SYMBOLS |  |
| `cli.current_context` | The Labby that commands on this computer talk to. | this computer | Advanced | LABBY_SERVER_URL, --server, --context |  |
| `mcp.transport` | Web server, terminal pipe or socket. | http | Worked out | LABBY_MCP_TRANSPORT | can be changed |
| `mcp.host` | Which network Labby listens on. | 127.0.0.1 | Shown | LABBY_MCP_HTTP_HOST, --host | can be changed |
| `mcp.port` | Port Labby listens on. | 8765 | Shown | LABBY_MCP_HTTP_PORT, --port | can be changed |
| `mcp.socket_path` | Socket file to listen on. | none | Advanced | LABBY_MCP_UNIX_SOCKET_PATH |  |
| `mcp.socket_mode` | Who may open the socket file. | 0660 | Advanced | LABBY_MCP_UNIX_SOCKET_MODE |  |
| `mcp.socket_uid` | Owner of the socket file. | Labby's user | Advanced | LABBY_MCP_UNIX_SOCKET_UID |  |
| `mcp.socket_gid` | Group of the socket file. | Labby's group | Advanced | LABBY_MCP_UNIX_SOCKET_GID |  |
| `mcp.peer_uid` | Only this user may connect. | anyone allowed by the file | Advanced | LABBY_MCP_UNIX_PEER_UID |  |
| `mcp.peer_gid` | Only this group may connect. | anyone allowed by the file | Advanced | LABBY_MCP_UNIX_PEER_GID |  |
| `mcp.allowed_hosts` | Extra host names Labby answers to. | none | Advanced | LABBY_MCP_ALLOWED_HOSTS | can be changed |
| `mcp.show_all` | Nothing uses it any more. | off | Does nothing | LABBY_SHOW_ALL |  |
| `mcp.catalog_notification_timeout_ms` | How long to wait while telling one client the tool list changed. | 5 seconds | Advanced | LABBY_MCP_CATALOG_NOTIFICATION_TIMEOUT_MS |  |
| `mcp.files.relay` | Which file transfers go through Labby. | only those a client can't do itself | Advanced |  |  |
| `mcp.files.max_file_bytes` | Largest file Labby passes on. | 256 MB | Advanced |  |  |
| `mcp.files.max_call_bytes` | Largest total for one call. | 1 GB | Advanced |  |  |
| `mcp.files.allow_private_url_targets` | Lets files go to private addresses. For test machines. | off | Advanced |  |  |
| `public_urls.app` | Web address people use to open Labby. | none | Shown | LABBY_PUBLIC_URL, auth.public_url | can be changed |
| `public_urls.mcp_gateway` | Web address MCP clients use, when it differs. | same as the app | Advanced | LABBY_MCP_GATEWAY_URL | can be changed |
| `auth.public_url` | Older place for the same web address. | none | Folds in | public_urls.app |  |
| `auth.mode` | Token only, or sign-in through a provider. | bearer | Folds in | auth.provider: one choice "How people sign in" |  |
| `auth.provider` | How people sign in. | token only | Shown | LABBY_AUTH_PROVIDER, LABBY_AUTH_MODE, auth.mode |  |
| `auth.admin_email` | Emails of the people who may change everything. | none | Shown | LABBY_AUTH_ADMIN_EMAIL |  |
| `auth.allowed_email_domains` | Email domains whose people may sign in. | none | Shown | LABBY_AUTH_ALLOWED_EMAIL_DOMAINS |  |
| `auth.viewer_email_domains` | Email domains whose people may sign in and only look. | none | Advanced | LABBY_AUTH_VIEWER_EMAIL_DOMAINS |  |
| `auth.viewer_project_id` | The project those people see. | none | Advanced |  |  |
| `auth.personal_oauth_return_origins` | Other sites a personal sign-in may send the browser back to. | none | Advanced | LABBY_AUTH_PERSONAL_OAUTH_RETURN_ORIGINS |  |
| `auth.allowed_client_redirect_uris` | Apps that may finish a sign-in, by return address. | ChatGPT and Claude patterns | Advanced | LABBY_AUTH_ALLOWED_REDIRECT_URIS |  |
| `auth.enable_dynamic_registration` | Lets new apps introduce themselves to Labby. | on | Advanced | LABBY_AUTH_ENABLE_DYNAMIC_REGISTRATION |  |
| `auth.google_client_id` | Google's ID for this Labby. | none | Folds in | the one "client ID" box of the chosen sign-in |  |
| `auth.google_client_secret` | Google's secret, in the wrong file. | none | Folds in | .env, where secrets belong; an old value still works |  |
| `auth.google_callback_path` | Last part of the address Google sends people back to. | /auth/google/callback | Worked out | worked out from the public address |  |
| `auth.google_scopes` | What Labby asks Google for. | openid, email, profile | Advanced | LABBY_GOOGLE_SCOPES |  |
| `auth.authelia_issuer_url` | Address of Authelia. | none | Folds in | the one "sign-in address" box of the chosen sign-in |  |
| `auth.authelia_client_id` | Authelia's ID for this Labby. | none | Folds in | the one "client ID" box of the chosen sign-in |  |
| `auth.authelia_client_secret` | Authelia's secret, in the wrong file. | none | Folds in | .env, where secrets belong; an old value still works |  |
| `auth.authelia_trusted_private_origin` | Allows an Authelia on a private address. | none | Advanced | LABBY_AUTHELIA_TRUSTED_PRIVATE_ORIGIN |  |
| `auth.authelia_ca_certificate_path` | Certificate file for a private Authelia. | none | Advanced | LABBY_AUTHELIA_CA_CERT_PATH |  |
| `auth.linear_client_id` | Linear's ID for this Labby. | none | Folds in | the one "client ID" box of the chosen sign-in |  |
| `auth.linear_workspace_id` | The one Linear workspace that may sign in. | none | Folds in | shown with the sign-in choice, only for Linear |  |
| `auth.linear_mcp_upstream` | Sign in through this connected server instead of a Linear app. | none | Folds in | the one "sign in through" picker of the chosen sign-in |  |
| `auth.mcp_team_upstream` | Connected server that handles the team sign-in. | none | Folds in | the one "sign in through" picker of the chosen sign-in |  |
| `auth.mcp_team_issuer_url` | Address of the team sign-in. | none | Folds in | the one "sign-in address" box of the chosen sign-in |  |
| `auth.oidc_issuer_url` | Address of the OpenID login. | none | Folds in | the one "sign-in address" box of the chosen sign-in |  |
| `auth.oidc_client_id` | The OpenID login's ID for this Labby. | none | Folds in | the one "client ID" box of the chosen sign-in |  |
| `auth.access_token_ttl_secs` | How long an app stays signed in before it renews. | 1 hour | Advanced | LABBY_AUTH_ACCESS_TOKEN_TTL_SECS |  |
| `auth.refresh_token_ttl_secs` | How long until people must sign in again. | 30 days | Advanced | LABBY_AUTH_REFRESH_TOKEN_TTL_SECS |  |
| `auth.auth_code_ttl_secs` | How long a one-time sign-in code works. | 5 minutes | Advanced | LABBY_AUTH_CODE_TTL_SECS |  |
| `auth.register_requests_per_minute` | New apps that may register per minute, per address. | 20 | Advanced | LABBY_AUTH_REGISTER_REQUESTS_PER_MINUTE |  |
| `auth.authorize_requests_per_minute` | Sign-in tries per minute, per address. | 60 | Advanced | LABBY_AUTH_AUTHORIZE_REQUESTS_PER_MINUTE |  |
| `auth.token_requests_per_minute` | Token renewals per minute, per address. | 120 | Advanced | LABBY_AUTH_TOKEN_REQUESTS_PER_MINUTE |  |
| `auth.max_pending_oauth_states` | Sign-ins that may be half finished at once. | 1024 | Advanced | LABBY_AUTH_MAX_PENDING_OAUTH_STATES |  |
| `auth.codex_issuer_compatibility` | Workaround for Codex apps that can't finish signing in. | off | Advanced | LABBY_AUTH_CODEX_ISSUER_COMPATIBILITY |  |
| `auth.sqlite_path` | File with the sign-in records. | auth.db in Labby's folder | Advanced | LABBY_AUTH_SQLITE_PATH |  |
| `auth.key_path` | File with the key that signs Labby's own tokens. | auth-jwt.pem in Labby's folder | Advanced | LABBY_AUTH_KEY_PATH |  |
| `auth.bootstrap_secret` | Nothing reads it any more. | none | Does nothing | LABBY_AUTH_BOOTSTRAP_SECRET |  |
| `log.filter` | How much detail the logs hold. | labby=info,rmcp=warn | Shown | LABBY_LOG, --log-level | can be changed |
| `log.format` | Logs as text or as JSON lines. | text | Advanced | LABBY_LOG_FORMAT | can be changed |
| `log.color` | Colors in the terminal's log lines. | automatic | Advanced | LABBY_LOG_COLOR, --color |  |
| `log.dir` | Folder for the log files. | logs in Labby's folder | Advanced | LABBY_LOG_DIR |  |
| `local_logs.store_path` | Nothing reads it any more. | none | Does nothing | LABBY_LOCAL_LOGS_STORE_PATH, never read |  |
| `local_logs.retention_days` | Nothing reads it. Logs are kept 7 days whatever it says. | none | Does nothing | LABBY_LOCAL_LOGS_RETENTION_DAYS, never read | can be changed |
| `local_logs.max_bytes` | Nothing reads it. Logs take 512 MB at most whatever it says. | none | Does nothing | LABBY_LOCAL_LOGS_MAX_BYTES, never read | can be changed |
| `local_logs.queue_capacity` | Nothing reads it any more. | none | Does nothing | LABBY_LOCAL_LOGS_QUEUE_CAPACITY, never read | can be changed |
| `local_logs.subscriber_capacity` | Nothing reads it any more. | none | Does nothing | LABBY_LOCAL_LOGS_SUBSCRIBER_CAPACITY, never read | can be changed |
| `api.cors_origins` | Other web pages whose scripts may call Labby. | local only | Advanced | LABBY_CORS_ORIGINS | can be changed |
| `api.dev_mode` | Lets web pages on ports 3000, 5173 and 8080 call Labby. | off | Advanced | LABBY_DEV_MODE |  |
| `api.protected_mcp_connect_timeout_secs` | How long to wait to reach a protected route's server. | 10 seconds | Advanced | LABBY_PROTECTED_MCP_CONNECT_TIMEOUT_SECS |  |
| `api.trust_forwarded_headers` | Believes the proxy in front about host name and caller. | off | Advanced |  |  |
| `web.assets_dir` | Folder with another build of the web app. | the built-in one | Advanced | LABBY_WEB_ASSETS_DIR | can be changed |
| `web.disable_auth` | Opens the web app without signing in. For development. | off | Advanced | LABBY_WEB_UI_AUTH_DISABLED, LABBY_WEB_UI_DISABLE_AUTH | shown only |
| `agent_host.name` | What your other machines call this Labby. | the machine's name | Shown |  |  |
| `agent_host.max_running_sessions` | Agents that may run at once. | 100 | Shown |  |  |
| `agent_host.idle_stop_minutes` | Stops an agent nobody has used for this long. | 30 minutes | Shown |  |  |
| `agent_host.claude_skills` | How Claude chats find Labby's skills. | by searching | Shown | shown as one picker with codex_skills |  |
| `agent_host.codex_skills` | How Codex chats find Labby's skills. | by searching | Folds in | one picker for both; can still differ in Advanced |  |
| `agent_host.max_new_sessions_per_minute` | New agents per minute. | 60 | Advanced |  |  |
| `agent_host.acp_v2` | Tries the newer way of talking to agents first. | on | Advanced |  |  |
| `agent_host.machine_login_owners` | People who may use this machine's own Claude and Codex sign-ins. | nobody | Advanced |  |  |
| `agent_host.claude` | Another way to start Claude. | built in | Advanced |  |  |
| `agent_host.codex` | Another way to start Codex. | built in | Advanced |  |  |
| `file_stash.principal_quota_bytes` | Space for each person's files. | 1 GB | Shown |  |  |
| `file_stash.instance_quota_bytes` | Space for everybody's files together. | 10 GB | Advanced |  |  |
| `file_stash.max_file_bytes` | Largest single file. | 100 MB | Advanced |  |  |
| `file_stash.root` | Folder for the files. | file-stash in Labby's folder | Advanced |  |  |
| `file_stash.max_live_files_per_principal` | Files each person may keep. | 1,000 | Advanced |  |  |
| `file_stash.max_live_files_per_instance` | Files everybody may keep together. | 100,000 | Advanced |  |  |
| `file_stash.page_size` | Files listed at once. | 50 | Internal | works without anybody touching it |  |
| `file_stash.max_query_bytes` | Longest search text. | 128 bytes | Internal | works without anybody touching it |  |
| `file_stash.max_header_bytes` | Longest file header. | 16 KB | Internal | works without anybody touching it |  |
| `file_stash.grant_recipients_page_size` | People listed at once when sharing. | 50 | Internal | works without anybody touching it |  |
| `file_stash.max_mcp_read_bytes` | Largest file an agent may read in one go. | 10 MB | Advanced |  |  |
| `file_stash.queue_capacity` | File jobs that may wait. | 64 | Internal | works without anybody touching it |  |
| `file_stash.database_deadline_ms` | How long one lookup may take. | 0.1 seconds | Internal | works without anybody touching it |  |
| `file_stash.max_concurrent_uploads_per_principal` | Uploads at once for each person. | 2 | Internal | works without anybody touching it |  |
| `file_stash.max_concurrent_uploads_per_instance` | Uploads at once for everybody. | 8 | Internal | works without anybody touching it |  |
| `file_stash.max_concurrent_downloads` | Downloads at once. | 16 | Internal | works without anybody touching it |  |
| `file_stash.max_concurrent_mcp_reads` | Reads by agents at once. | 4 | Internal | works without anybody touching it |  |
| `file_stash.upload_idle_seconds` | Gives up on an upload that stalls. | 30 seconds | Internal | works without anybody touching it |  |
| `file_stash.upload_total_seconds` | Longest upload. | 10 minutes | Internal | works without anybody touching it |  |
| `file_stash.download_idle_seconds` | Gives up on a download that stalls. | 30 seconds | Internal | works without anybody touching it |  |
| `file_stash.download_total_seconds` | Longest download. | 10 minutes | Internal | works without anybody touching it |  |
| `file_stash.pending_ttl_seconds` | Forgets a half-done upload. | 30 minutes | Internal | works without anybody touching it |  |
| `file_stash.janitor_batch_size` | Files cleaned up at once. | 100 | Internal | works without anybody touching it |  |
| `file_stash.janitor_backoff_max_seconds` | Longest wait after a failed clean-up. | 5 minutes | Internal | works without anybody touching it |  |
| `file_stash.janitor_interval_seconds` | Time between clean-ups. | 1 minute | Internal | works without anybody touching it |  |
| `admin.enabled` | Shows the internal audit tool to agents. | off | Advanced | LABBY_ADMIN_ENABLED | shown only |
| `services.built_in_upstream_apis_enabled` | Switches off built-in links to other services. Labby has none left. | on | Does nothing | a switch with nothing behind it | can be changed |
| `services.tailscale.tailnet` | Nothing reads it any more. | - | Does nothing | TAILSCALE_TAILNET, never read | can be changed |
| `setup.install_android_sdk` | Installs the Android tools during setup. | off | Advanced | LABBY_ENABLE_ANDROID_SDK | can be changed |
| `code_mode.enabled` | Lets agents run small programs that call your tools. | on | Shown |  | shown only |
| `code_mode.read_tool_enabled` | Also offers the version that can only look. | on | Advanced |  |  |
| `code_mode.mcp_ui_enabled` | Shows the page that inspects Code Mode runs in chats. | off | Folds in | mcp_apps: one checklist "Pages chats can open" |  |
| `code_mode.timeout_ms` | Longest one program may run. | 5 minutes | Advanced |  | can be changed |
| `code_mode.input_wait_ms` | How long a program waits for a person's answer. | 30 minutes | Advanced |  |  |
| `code_mode.task_promotion` | Moves long runs to the background, for clients that can. | on | Advanced |  |  |
| `code_mode.task_after_ms` | When a run counts as long. | 2 seconds | Advanced |  |  |
| `code_mode.max_response_tokens` | Longest answer a program may give, in tokens. | 6,000 | Advanced | one control "Longest answer" with the next two | can be changed |
| `code_mode.max_response_bytes` | The same limit, in bytes. | 24 KB | Advanced | the same control | can be changed |
| `code_mode.token_estimate_divisor` | How bytes are turned into tokens. | 4 | Advanced | the same control | can be changed |
| `code_mode.max_programmatic_response_bytes` | Longest answer another program may ask for. | 1 MB | Advanced |  | can be changed |
| `code_mode.max_source_bytes` | Largest program. | 1 MB | Advanced |  | can be changed |
| `code_mode.max_log_entries` | Log lines kept for one run. | 1,000 | Advanced |  | can be changed |
| `code_mode.max_log_bytes` | Log size kept for one run. | 64 KB | Advanced |  | can be changed |
| `code_mode.trace_params` | Keeps what was asked in the run history, secrets hidden. | on | Advanced |  | can be changed |
| `code_mode.result_shape_policy` | Shortens long results for agents. | off | Advanced |  |  |
| `code_mode.widget_callbacks` | Lets a widget call a hidden tool by name. | off | Advanced | LABBY_CODE_MODE_WIDGET_CALLBACKS |  |
| `code_mode.artifact_retention_runs` | Runs whose files are kept. | 200 | Advanced | LABBY_CODE_MODE_ARTIFACT_RETENTION_RUNS |  |
| `code_mode.artifact_max_mib` | Largest single file a program may save. | 8 MB | Advanced | LABBY_CODE_MODE_ARTIFACT_MAX_MIB |  |
| `code_mode.artifact_max_store_mib` | Space for all saved files. | 4 GB | Advanced | LABBY_CODE_MODE_ARTIFACT_MAX_STORE_MIB |  |
| `code_mode.max_calls_per_run` | Tool calls one program may make. | 512 | Advanced | LABBY_CODE_MODE_MAX_CALLS_PER_RUN |  |
| `code_mode.calltool_result_max_mib` | Largest result one call may bring back. | 8 MB | Advanced | LABBY_CODE_MODE_CALLTOOL_RESULT_MAX_MIB |  |
| `code_mode.semantic_search.tei_url` | Server that lets search understand meaning. | none | Advanced |  |  |
| `code_mode.semantic_search.blend_weight` | How much meaning counts against exact words. | 0.5 | Advanced |  |  |
| `code_mode.search.sources` | Where search looks. | this Labby | Advanced |  |  |
| `code_mode.search.kinds` | What search finds. | everything | Advanced |  |  |
| `code_mode.trusted_read_only_tools` | Nothing reads it any more. | none | Does nothing | accepted and ignored |  |
| `mcp_apps.manager` | Page to switch the other pages on. | off | Shown | one checklist "Pages chats can open" |  |
| `mcp_apps.skill_library` | Skill library page. | off | Folds in | the same checklist |  |
| `mcp_apps.add_server` | Add a server page. | off | Folds in | the same checklist |  |
| `mcp_apps.server_logs` | Logs page. | off | Folds in | the same checklist |  |
| `mcp_apps.gateway_status` | Status page. | off | Folds in | the same checklist |  |
| `mcp_apps.settings` | Settings page. | off | Folds in | the same checklist |  |
| `gateway.auto_reconnect` | Brings lost servers back by itself. | off | Shown |  | can be changed |
| `gateway.extra_stdio_commands` | More programs that Labby may start as servers. | none | Advanced |  | shown only |
| `gateway.disable_spawn_guard` | Lets Labby start any program as a server. | off | Advanced |  | shown only |
| `gateway.upstream_discovery_concurrency` | Servers contacted at the same time at start. | 3 | Advanced | LABBY_UPSTREAM_DISCOVERY_CONCURRENCY |  |
| `gateway.upstream_max_response_bytes` | Largest answer accepted from a server. | 10 MB, 24 MB for skills | Advanced | LABBY_UPSTREAM_MAX_RESPONSE_BYTES |  |
| `gateway.mcp_list_warm_timeout_ms` | How long to wait for servers when a client asks for the tool list. | 5 seconds | Advanced | LABBY_GATEWAY_MCP_LIST_WARM_TIMEOUT_MS |  |
| `gateway.upstream_stderr_level` | How loudly the error output of local servers is logged. | debug | Advanced | LABBY_GW_UPSTREAM_STDERR |  |
| `gateway_import_mode` | Looks for servers set up in your other apps. | off | Advanced |  | shown only |
| `upstream_request_timeout_ms` | How long to wait for a server's answer. | 30 seconds | Shown |  | can be changed |
| `upstream_relay_timeout_ms` | How long to wait when a server asks a person something. | 5 minutes | Advanced |  | can be changed |
| `proxy.exposure` | Shares a server over Tailscale or only on this computer. | tailscale | Advanced | only for `labby proxy` |  |
| `proxy.auth` | Who may use the shared server. | tailnet | Advanced | only for `labby proxy` |  |
| `proxy.path` | Last part of the shared address. | /mcp | Advanced | only for `labby proxy` |  |
| `proxy.port` | Port of the shared address. | random | Advanced | only for `labby proxy` |  |
| `proxy.port_range_start` | Lowest random port. | 49152 | Advanced | only for `labby proxy` |  |
| `proxy.port_range_end` | Highest random port. | 65535 | Advanced | only for `labby proxy` |  |
| `proxy.bearer_token_env` | Name of the variable with the shared server's token. | LABBY_PROXY_BEARER_TOKEN | Advanced | only for `labby proxy` |  |
| `proxy.oauth_scopes` | Permission names of the shared server. | mcp:read, mcp:write | Advanced | only for `labby proxy` |  |
| `proxy.inherit_env` | Variables handed on to the shared server. | none | Advanced | only for `labby proxy` |  |
| `proxy.shutdown_grace_ms` | How long the shared server gets to stop. | 3 seconds | Advanced | only for `labby proxy` |  |

## Lists of things you add

| In config.toml | What it holds | Where you edit it |
|---|---|---|
| `[[upstream]]` | Servers you connected | Servers page |
| `[[upstream_pending]]` | Servers found, waiting for your yes | Servers page |
| `[[upstream_import_tombstones]]` | Found servers you removed | written by Labby |
| `[[loadouts]]` | Named sets of servers | Servers page |
| `[[protected_mcp_routes]]` | Extra addresses that need a sign-in | Servers page |
| `[oauth.machines]` | Computers that take part in a sign-in relay | OAuth relay page |
| `[[skills.sources]]` | Repositories with skills and agents | Skills page |
| `[[artifacts.sources]], [artifacts.private_hosts]` | Places to fetch exact skill versions from | Skills page |
| `[[openapi.specs]]` | APIs used through their description | Servers page |
| `[agent_host.agents]` | Other agents you added | Agents page |
| `[cli.contexts]` | Labbys that commands can talk to | `labby context` |
| `[[auth.machine_clients]], [[auth.enterprise_issuers]]` | Programs and companies allowed to sign in | Sign-in page, Advanced |

## Flags that repeat a setting

| Flag | Same as | Notes |
|---|---|---|
| `labby serve --host`, `labby setup --host` | `mcp.host` | for one start; setup saves it |
| `labby serve --port`, `labby setup --port` | `mcp.port` | for one start; setup saves it |
| `labby setup --public-url` | `public_urls.app` | setup saves it |
| `labby setup --auth`, `--oauth` | `auth.provider` | become one question "How people sign in"; both flags stay |
| `labby serve --log-level`, `-v`, `-q` | `log.filter` | for one start |
| `--color` | `log.color` | for one command |
| `--json` | `output.format` | for one command |
| `--server`, `--context`, `--team-id` | `cli.current_context` | for one command |
| `labby proxy --port`, `--auth`, `--local`, `--inherit-env`, `--bearer-token` | `[proxy]` | for one run |

Flags with no setting behind them, and none planned: `--services`, `--agent-messages`, `--mcp-events`, `--auto-update`, `--claude-channel`, `--no-bundled-skills`.

## The Settings page today

37 rows can be changed and 13 are only shown.

- **Twice on the page:** `LABBY_MCP_HTTP_HOST` and `mcp.host`, `LABBY_MCP_HTTP_PORT` and `mcp.port`, `LABBY_LOG` and `log.filter`, `LABBY_LOG_FORMAT` and `log.format`, `LABBY_PUBLIC_URL` and `public_urls.app`, `LABBY_MCP_GATEWAY_URL` and `public_urls.mcp_gateway`. The first saves to .env, the second to config.toml, and the first wins.
- **Can be changed but do nothing:** `local_logs.retention_days`, `local_logs.max_bytes`, `local_logs.queue_capacity`, `local_logs.subscriber_capacity`, `services.tailscale.tailnet`, `services.built_in_upstream_apis_enabled`.
- **Shown but always empty:** `deploy`. Labby has no such setting any more.

## Where the code disagrees with itself

| What | Today | Where |
|---|---|---|
| Public address, most of Labby | variable, then `public_urls.app`, then `auth.public_url` | `labby/config.rs` `public_urls()` |
| Public address, sign-in | variable, then `auth.public_url`, then `public_urls.app` | `labby/config.rs` `resolve_auth_for_config_with_env()` |
| Public address, setup page | variable, then `auth.public_url`; never `public_urls.app` | `labby/dispatch/setup/dispatch.rs` `settings_surfaces_json()` |
| Public address, host name check of the Settings, Doctor and browser pages | variable only | `labby/api/host_validation.rs` |
| Allowed host names | the Settings page says the variable replaces the list; it is added to it. The host name check reads the variable only | `labby/cli/serve.rs` `allowed_hosts()`, `labby/api/host_validation.rs` |
| Switches that only know `1` | `LABBY_ADMIN_ENABLED`, `LABBY_DEV_MODE`, `LABBY_GATEWAY_USAGE_DISABLED`, `LABBY_CODE_MODE_JOURNAL_DISABLED`, `LABBY_HOST_VALIDATION_DISABLED`, `LABBY_STDIO_SANDBOX_REQUIRED` | `true` is read as off, without a word |
| Switches that can only turn on | `LABBY_DEV_MODE`, `LABBY_CODE_MODE_WIDGET_CALLBACKS`, `LABBY_ENABLE_ANDROID_SDK` | `0` does not beat `true` in config.toml |
| A number Labby can't read | stops Labby, is skipped, falls to the built-in value past config.toml, or becomes 1 byte, depending on the setting | several |
| The first-owner command | always tries port 8765 unless `LABBY_API_BASE_URL` is set, whatever port Labby uses | `labby/dispatch/setup/access_bootstrap.rs` |
