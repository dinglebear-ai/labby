# labby-output

`labby-output` is how Labby's command line writes to a terminal: results on
standard output, the Aurora colors, symbols, tables and progress. It is an
internal library (`publish = false`) and knows nothing about the product. The
product tells it which symbols the configuration asks for, through
`theme::set_configured_symbols`.

| Start here | For |
| --- | --- |
| [stdout.rs](src/stdout.rs) | The one place where commands write results, and what a closed pipe means |
| [theme.rs](src/theme.rs) | The palette, and what the terminal can show |
| [render.rs](src/render.rs) | A value as JSON or as text for a person |
| [progress.rs](src/progress.rs) | Spinners |

The design contract is [CLI_DESIGN_SYSTEM.md](../../docs/design/CLI_DESIGN_SYSTEM.md).
Clap's own styling stays in [crates/labby/src/cli/style.rs](../labby/src/cli/style.rs).
