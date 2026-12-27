use super::*;

#[test]
fn a_group_signal_never_reaches_every_process() {
    // Signal 0 is not expressible here, so use one whose default action is to
    // do nothing should the guard ever be lost.
    for pgid in [0, 1] {
        assert_eq!(
            send_signal_process_group(pgid, Signal::SIGURG),
            Err(Errno::EINVAL)
        );
    }
}
