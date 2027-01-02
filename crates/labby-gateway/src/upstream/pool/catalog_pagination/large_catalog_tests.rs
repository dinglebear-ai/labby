use super::*;

#[tokio::test]
async fn large_operation_catalogs_cross_the_old_boundary_and_still_stop() {
    use super::super::tools::MAX_UPSTREAM_TOOLS;
    for total in [1_279, 1_664, 2_049] {
        let mut offset = 0;
        let rows = collect_bounded(Duration::from_secs(2), MAX_UPSTREAM_TOOLS, |_| {
            let start = offset;
            offset = (offset + 100).min(total);
            let end = offset;
            async move {
                Ok::<_, ServiceError>((
                    (start..end).collect::<Vec<usize>>(),
                    (end < total).then(|| format!("page-{end}")),
                ))
            }
        })
        .await
        .unwrap();
        assert_eq!(rows.len(), total.min(2_048));
        assert_eq!(rows[1_000], 1_000);
        assert_eq!(rows.last().copied(), Some(total.min(2_048) - 1));
    }
}
