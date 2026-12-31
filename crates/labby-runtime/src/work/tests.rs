use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

/// One test, since the counts belong to the whole process.
#[test]
fn work_counts_from_its_start_to_its_end() {
    assert!(running().is_empty());

    let script = begin(Kind::Script);
    let turns = [begin(Kind::Agent), begin(Kind::Agent)];
    assert_eq!(
        running(),
        BTreeMap::from([(Kind::Script, 1), (Kind::Agent, 2)])
    );
    drop(script);
    drop(turns);
    assert!(running().is_empty());

    let busy = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&busy);
    let terminal = watch(move || seen.load(Ordering::Relaxed));
    assert!(running().is_empty(), "an idle prompt is not work");
    busy.store(true, Ordering::Relaxed);
    assert_eq!(running(), BTreeMap::from([(Kind::Terminal, 1)]));
    drop(terminal);
    assert!(running().is_empty(), "a closed terminal is not looked at");
}
