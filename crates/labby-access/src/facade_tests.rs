#[test]
fn bootstrap_facade_is_crate_private_callable() {
    fn accepts(_: super::BootstrapOwnerInput) {}
    fn returns(_: super::BootstrapOutcome) {}
    fn workflow_errors(_: super::OwnerBootstrapError) {}
    let _ = (accepts, returns, workflow_errors);
}
