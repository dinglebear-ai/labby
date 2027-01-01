use super::*;
use rmcp::ErrorData;

type Page = Result<(Vec<&'static str>, Option<String>), ServiceError>;

/// Walk a catalog whose server answers each cursor with `answer`.
async fn walk(
    answer: fn(Option<&str>) -> Page,
) -> Result<Vec<&'static str>, CatalogPaginationError> {
    collect_bounded(Duration::from_secs(1), 10, |params| {
        let page = answer(params.and_then(|params| params.cursor).as_deref());
        async move { page }
    })
    .await
}

fn page(rows: &[&'static str], next: Option<&str>) -> Page {
    Ok((rows.to_vec(), next.map(str::to_owned)))
}

/// MCP 2026-07-28: clients must not treat an empty cursor as the end of results.
#[tokio::test]
async fn an_empty_cursor_leads_to_the_next_page() {
    let result = walk(|cursor| match cursor {
        None => page(&["first"], Some("")),
        Some("") => page(&["second"], Some("3")),
        _ => page(&["third"], None),
    })
    .await;

    assert_eq!(
        result.expect("the catalog is complete"),
        ["first", "second", "third"]
    );
}

/// Some servers send an empty cursor instead of leaving it out. Asked for it,
/// they start over.
#[tokio::test]
async fn a_server_that_starts_over_has_no_more_rows() {
    let one_page = walk(|_| page(&["only"], Some(""))).await;
    assert_eq!(one_page.expect("the catalog is complete"), ["only"]);

    let two_pages = walk(|cursor| match cursor {
        Some("2") => page(&["second"], Some("")),
        _ => page(&["first"], Some("2")),
    })
    .await;
    assert_eq!(
        two_pages.expect("the catalog is complete"),
        ["first", "second"]
    );

    let no_rows = walk(|_| page(&[], Some(""))).await;
    assert_eq!(no_rows.expect("the catalog is complete"), [""; 0]);

    let then_empty =
        walk(|cursor| page(if cursor.is_none() { &["only"] } else { &[] }, Some(""))).await;
    assert_eq!(then_empty.expect("the catalog is complete"), ["only"]);
}

#[tokio::test]
async fn a_server_that_refuses_its_empty_cursor_has_no_more_rows() {
    let result = walk(|cursor| match cursor {
        None => page(&["only"], Some("")),
        _ => Err(ServiceError::McpError(ErrorData::invalid_params(
            "bad cursor",
            None,
        ))),
    })
    .await;

    assert_eq!(result.expect("the catalog is complete"), ["only"]);
}

#[tokio::test]
async fn a_server_that_starts_over_in_another_order_lists_each_row_once() {
    let result = walk(|cursor| {
        let rows: &[&str] = if cursor.is_none() {
            &["a", "b"]
        } else {
            &["b", "c", "a"]
        };
        page(rows, Some(""))
    })
    .await;

    assert_eq!(result.expect("the catalog is complete"), ["a", "b", "c"]);
}

#[tokio::test]
async fn a_server_that_starts_over_with_new_cursors_lists_each_row_once() {
    let mut requests = 0;
    let result = collect_bounded(Duration::from_secs(1), 10, |params| {
        requests += 1;
        let answer = match params.and_then(|params| params.cursor).as_deref() {
            None | Some("") => page(&["first"], Some(&format!("listing-{requests}"))),
            _ => page(&["second"], Some("")),
        };
        async move { answer }
    })
    .await;
    assert_eq!(
        result.expect("the catalog is complete"),
        ["first", "second"]
    );

    let then_none = walk(|cursor| page(&["only"], cursor.is_none().then_some(""))).await;
    assert_eq!(then_none.expect("the catalog is complete"), ["only"]);
}

/// Only going back to where the empty cursor led from looks like starting over.
#[tokio::test]
async fn a_later_cursor_that_repeats_is_still_an_error() {
    let result = walk(|cursor| match cursor {
        None => page(&["first"], Some("")),
        Some("") => page(&["second"], Some("next")),
        _ => page(&["third"], Some("next")),
    })
    .await;

    assert!(matches!(
        result,
        Err(CatalogPaginationError::RepeatedCursor)
    ));
}

/// A server that filters after it pages can send several pages without rows.
#[tokio::test]
async fn empty_pages_do_not_hide_what_follows_them() {
    let result = walk(|cursor| match cursor {
        None => page(&[], Some("")),
        Some("") => page(&[], Some("3")),
        _ => page(&["late"], None),
    })
    .await;

    assert_eq!(result.expect("the catalog is complete"), ["late"]);
}

#[tokio::test]
async fn a_failure_after_an_empty_cursor_is_not_the_end_of_the_catalog() {
    let result = walk(|cursor| match cursor {
        None => page(&["first"], Some("")),
        _ => Err(ServiceError::McpError(ErrorData::internal_error(
            "try again",
            None,
        ))),
    })
    .await;

    assert!(result.is_err());
}

/// A catalog of the most pages allowed, and then `extra` after an empty cursor.
async fn walk_most_pages(
    extra: &'static [&'static str],
) -> Result<Vec<&'static str>, CatalogPaginationError> {
    collect_bounded(Duration::from_secs(1), 10, |params| {
        let cursor = params.and_then(|params| params.cursor);
        let answer = if cursor.as_deref() == Some("") {
            page(extra, None)
        } else {
            let number = cursor.map_or(1, |cursor| cursor.parse().expect("a page number"));
            let next = (number < MAX_CATALOG_PAGES).then(|| (number + 1).to_string());
            page(&[], Some(&next.unwrap_or_default()))
        };
        async move { answer }
    })
    .await
}

#[tokio::test]
async fn a_catalog_of_the_most_pages_may_end_in_an_empty_cursor() {
    let result = walk_most_pages(&[]).await;
    assert_eq!(result.expect("the catalog is complete"), [""; 0]);

    let result = walk_most_pages(&["one page too many"]).await;
    assert!(matches!(
        result,
        Err(CatalogPaginationError::PageLimit { .. })
    ));
}

/// Dropping repeated rows must not bring a page back under its limit.
#[tokio::test]
async fn an_oversized_page_after_an_empty_cursor_is_still_refused() {
    let result = walk(|cursor| match cursor {
        None => page(&["only"], Some("")),
        _ => page(&["only"; MAX_ITEMS_PER_PAGE + 1], Some("")),
    })
    .await;

    assert!(matches!(
        result,
        Err(CatalogPaginationError::PageItemLimit { .. })
    ));
}

/// Walk a catalog of one row, more than half the byte limit, that the server
/// sends again after the empty cursor, `repeats` times in all.
async fn walk_large_repeats(repeats: usize) -> Result<Vec<String>, CatalogPaginationError> {
    let row = "x".repeat(max_response_bytes() / 2 + 1);
    let mut requests = 0;
    collect_bounded(Duration::from_secs(30), 10, |_| {
        let next = match requests {
            0 => Some(String::new()),
            sent if sent < repeats => Some(format!("listing-{sent}")),
            _ => None,
        };
        requests += 1;
        let answer = Ok((vec![row.clone()], next));
        async move { answer }
    })
    .await
}

/// A large catalog may be sent twice, but not over and over.
#[tokio::test]
async fn rows_sent_again_have_a_byte_limit_too() {
    let once = walk_large_repeats(1).await;
    assert_eq!(once.expect("the catalog is complete").len(), 1);

    let twice = walk_large_repeats(2).await;
    assert!(matches!(
        twice,
        Err(CatalogPaginationError::ByteLimit { .. })
    ));
}

/// Only the empty cursor is forgiven.
#[tokio::test]
async fn a_server_that_refuses_another_cursor_still_fails() {
    let result = walk(|cursor| match cursor {
        None => page(&["first"], Some("2")),
        _ => Err(ServiceError::McpError(ErrorData::invalid_params(
            "bad cursor",
            None,
        ))),
    })
    .await;

    assert!(result.is_err());
}
