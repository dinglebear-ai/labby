use super::host_service_status_exit;
use std::process::ExitCode;

#[test]
fn status_exit_distinguishes_ready_from_missing_unready_and_unknown() {
    for installed in [false, true] {
        for ready in [None, Some(false), Some(true)] {
            let expected = if installed && ready == Some(true) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            };
            assert_eq!(host_service_status_exit(installed, ready), expected);
        }
    }
}
