use super::*;

#[test]
fn only_a_closed_pipe_counts_as_delivered_enough() {
    assert!(settle(Ok(())).unwrap());
    assert!(!settle(Err(ErrorKind::BrokenPipe.into())).unwrap());
    let error = settle(Err(ErrorKind::StorageFull.into())).unwrap_err();
    assert!(error.to_string().contains("may already have completed"));
}
