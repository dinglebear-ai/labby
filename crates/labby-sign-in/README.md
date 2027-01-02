# labby-sign-in

`labby-sign-in` is how someone at a terminal signs in. It is an internal library
(`publish = false`). The OAuth work itself is in
[labby-auth](../labby-auth/README.md); this crate adds what needs an
installation and a person: where a session is kept, the browser, the local
callback, and errors that say what to do next.

| Start here | For |
| --- | --- |
| [cli_session.rs](src/cli_session.rs) | `labby auth login`: signing in to a Labby on another machine, and the saved session |
| [cli_session/failure.rs](src/cli_session/failure.rs) | What someone reads when signing in fails |
| [cli_session/native_login.rs](src/cli_session/native_login.rs) | The browser round trip of `labby auth login` |
| [upstream_stdio.rs](src/upstream_stdio.rs) | Signing in to MCP servers when Labby runs over stdio |

The feature `testkit` saves a made-up session for tests, and only
dev-dependencies may turn it on.
