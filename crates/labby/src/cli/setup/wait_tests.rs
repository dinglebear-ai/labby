use clap::Parser as _;

use super::*;

#[test]
fn host_service_restart_takes_either_a_wait_or_now() {
    let parse = |flags: &[&str]| {
        let args = ["labby", "host", "service", "restart"];
        crate::cli::Cli::try_parse_from(args.iter().chain(flags)).map(|cli| {
            let crate::cli::Command::Setup(SetupArgs {
                command:
                    Some(SetupCommand::HostService(HostServiceArgs {
                        command: HostServiceCommand::Restart { wait, .. },
                    })),
                ..
            }) = cli.command.into_operation()
            else {
                panic!("expected host service restart");
            };
            wait.choice()
        })
    };
    use crate::dispatch::setup::host_service::Wait;
    let minutes = |minutes| Wait::UpTo(std::time::Duration::from_mins(minutes));
    assert_eq!(parse(&[]).unwrap(), minutes(30));
    assert_eq!(parse(&["--wait", "5"]).unwrap(), minutes(5));
    assert_eq!(parse(&["--now"]).unwrap(), Wait::Not);
    parse(&["--now", "--wait", "5"]).unwrap_err();
}
