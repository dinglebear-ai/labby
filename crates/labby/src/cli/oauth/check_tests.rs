use clap::Parser as _;

use super::*;
use crate::cli::Cli;

#[test]
fn check_names_a_machine_and_defaults_to_the_registry() {
    let parse = |extra: &[&str]| {
        let argv = ["labby", "auth", "relay", "registry", "check"];
        Cli::try_parse_from(argv.iter().chain(extra))
            .ok()
            .map(|cli| cli.command.into_operation())
    };
    for (extra, from_config) in [
        (&["--machine", "devhost"][..], false),
        (&["--machine", "devhost", "--config"][..], true),
    ] {
        let Some(crate::cli::Command::Oauth(OauthArgs {
            command:
                OauthCommand::RelayRegistry(RelayRegistryArgs {
                    command: RelayRegistryCommand::Check { machine, config },
                }),
        })) = parse(extra)
        else {
            unreachable!("{extra:?} parses as a check")
        };
        assert_eq!((machine.as_str(), config), ("devhost", from_config));
    }
    assert!(parse(&[]).is_none(), "a check needs a machine");
}
