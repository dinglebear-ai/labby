use clap::Parser;
use serde_json::json;

use super::*;
use crate::cli::{Cli, Command};

fn parsed(args: &[&str]) -> GatewayLoadoutCommand {
    let cli = Cli::try_parse_from([&["labby", "loadout"], args].concat()).unwrap();
    let Command::Gateway(gateway) = cli.command.into_operation() else {
        panic!("expected gateway command");
    };
    let GatewayCommand::Loadout(loadout) = gateway.command else {
        panic!("expected loadout command");
    };
    loadout.command
}

#[test]
fn a_new_loadout_lists_only_the_kinds_that_are_named() {
    let args = ["add", "one", "--snippet", "a,b", "--file", "x"];
    let GatewayLoadoutCommand::Add(args) = parsed(&args) else {
        panic!("expected add");
    };
    let loadout = loadout_from_create_args(args);
    assert_eq!(loadout.snippets, Some(vec!["a".into(), "b".into()]));
    assert_eq!(loadout.files, Some(vec!["x".into()]));
    assert_eq!(loadout.skills, None);
}

#[test]
fn a_change_touches_only_the_lists_that_are_named() {
    let args = ["set", "one", "--snippet", "a", "--clear-file-list"];
    let GatewayLoadoutCommand::Update(args) = parsed(&args) else {
        panic!("expected set");
    };
    assert_eq!(
        loadout_patch_from_args(args),
        json!({"snippets": ["a"], "files": null})
    );
}
