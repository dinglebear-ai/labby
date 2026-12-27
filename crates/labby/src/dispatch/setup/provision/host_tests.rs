use super::super::{ProvisionOptions, provision_on, refuse_problems};
use super::Host;

pub(in crate::dispatch::setup::provision) fn supported() -> Host {
    Host {
        os: "linux",
        arch: "x86_64",
        os_release: "PRETTY_NAME=\"Ubuntu 26.04 LTS\"\nVERSION_ID=\"26.04\"\nID=ubuntu\n".into(),
        root: true,
        systemd: true,
    }
}

fn debian_on_arm() -> Host {
    Host {
        arch: "aarch64",
        os_release: "PRETTY_NAME=\"Debian GNU/Linux 13\"\nID=debian\nVERSION_ID=\"13\"\n".into(),
        ..supported()
    }
}

#[test]
fn each_missing_requirement_is_named() {
    assert_eq!(supported().problems(false), Vec::<String>::new());

    let mac = Host {
        os: "macos",
        root: false,
        ..supported()
    };
    assert_eq!(
        mac.problems(true),
        ["it runs macos; provisioning needs Linux with systemd"]
    );

    let problems = debian_on_arm().problems(false);
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems[0].starts_with("it runs Debian GNU/Linux 13;"));
    assert!(problems[1].starts_with("its CPU type is aarch64;"));
    // Only the package and runtime steps depend on those two.
    assert_eq!(debian_on_arm().problems(true), Vec::<String>::new());

    let unprivileged = Host {
        root: false,
        systemd: false,
        ..supported()
    };
    let problems = unprivileged.problems(true);
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems[0].contains("systemd"));
    assert!(problems[1].contains("sudo"));
}

#[tokio::test]
async fn a_preview_says_why_the_machine_is_refused() {
    let options = ProvisionOptions {
        dry_run: true,
        yes: false,
        skip_deps: false,
    };
    let outcome = provision_on(&debian_on_arm(), options).await.unwrap();
    assert!(!outcome.ok);
    assert_eq!(outcome.problems, debian_on_arm().problems(false));

    let outcome = provision_on(&supported(), options).await.unwrap();
    assert!(outcome.ok);
    assert_eq!(outcome.problems, Vec::<String>::new());
}

/// `provision_on` calls this before it takes the lock. The test does not go
/// through it: without the refusal it would provision the test machine.
#[test]
fn an_unsupported_machine_is_refused_with_every_reason() {
    assert!(refuse_problems(&supported().problems(false)).is_ok());
    let error = refuse_problems(&debian_on_arm().problems(false)).unwrap_err();
    assert_eq!(error.kind(), "validation_failed");
    let message = error.user_message();
    assert!(message.contains("nothing was changed"), "{message}");
    assert!(message.contains("it runs Debian GNU/Linux 13"), "{message}");
    assert!(message.contains("its CPU type is aarch64"), "{message}");
}
