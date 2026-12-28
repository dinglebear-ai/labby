use super::{UsageStore, sample_record};
use crate::usage::query::TOP_N;

#[tokio::test]
async fn metrics_rankings_break_ties_at_the_cutoff() {
    let dir = tempfile::tempdir().unwrap();
    let store = UsageStore::open(dir.path().join("usage.db")).await.unwrap();
    for index in 0..=TOP_N {
        let mut call = sample_record(1_000);
        call.tool_name = format!("item-{index:02}");
        if index == TOP_N {
            call.elapsed_ms = 100;
            store.record_call(call.clone()).await.unwrap();
            call.elapsed_ms = 0;
        }
        store.record_call(call).await.unwrap();
    }
    let metrics = store.metrics(Default::default()).await.unwrap();
    assert_eq!(metrics.distinct_tools, 11);
    assert_eq!(metrics.top_tools.len(), TOP_N);
    assert_eq!(metrics.least_tools.len(), TOP_N);
    assert_eq!(metrics.slowest_tools.len(), TOP_N);
    assert_eq!(metrics.top_tools[0].tool, "item-10");
    assert_eq!(metrics.top_tools[TOP_N - 1].tool, "item-08");
    assert_eq!(metrics.least_tools[TOP_N - 1].tool, "item-09");
    assert_eq!(metrics.slowest_tools[0].tool, "item-10");
    assert!((metrics.slowest_tools[0].avg_elapsed_ms - 50.0).abs() < f64::EPSILON);
    assert_eq!(metrics.slowest_tools[TOP_N - 1].tool, "item-08");
}
