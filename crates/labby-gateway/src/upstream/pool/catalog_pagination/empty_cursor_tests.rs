use super::*;

/// Some servers send an empty cursor instead of leaving it out.
#[tokio::test]
async fn an_empty_cursor_ends_the_catalog() {
    let result = collect_bounded(Duration::from_secs(1), 10, |_| async {
        Ok::<_, ServiceError>((vec!["only"], Some(String::new())))
    })
    .await;

    assert_eq!(result.expect("the catalog is complete"), ["only"]);
}
