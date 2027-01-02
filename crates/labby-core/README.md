# labby-core

`labby-core` holds what the rest of Labby stands on: its settings, where an
installation keeps its files, and the small helpers that every service uses. It
is an internal library (`publish = false`) and knows nothing of the services or
of the command line, MCP and HTTP surfaces.

| Start here | For |
| --- | --- |
| [config.rs](src/config.rs) | `LabConfig`, and how flags, environment, `.env` and `config.toml` combine |
| [config/env_merge.rs](src/config/env_merge.rs) | Changing `.env` without losing what else is in it |
| [config/host_write.rs](src/config/host_write.rs) | Changing `config.toml` the same way |
| [installation.rs](src/installation.rs) | `InstallationPaths`, and the lock that one running Labby holds |
| [built_in_services.rs](src/built_in_services.rs) | Names of Labby's own services that settings may use |
| [helpers.rs](src/helpers.rs) | Reading parameters, `lab_home`, token estimates |

The features `gateway`, `skills` and `lab-admin` follow those of `labby`. They
decide which services exist. `testkit` adds test fixtures, such as a home folder
for one test, and only dev-dependencies may turn it on.

Following changes to the settings while Labby runs is in
[crates/labby/src/config/watch.rs](../labby/src/config/watch.rs).
