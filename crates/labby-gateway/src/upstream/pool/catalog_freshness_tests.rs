use super::super::testsupport::{move_connection_to_subject_cache_with_tools, static_catalog_pool};
use super::*;

fn pages(ttls: &[Option<u64>]) -> PageFreshness {
    let pages = PageFreshness::default();
    for ttl in ttls {
        pages.note(*ttl);
    }
    pages
}

fn source(upstream: &str, subject: Option<&str>) -> (String, Option<String>) {
    (upstream.to_owned(), subject.map(str::to_owned))
}

#[test]
fn a_listing_is_as_fresh_as_its_shortest_page_and_needs_every_page_to_say() {
    assert!(pages(&[]).until().is_none());
    assert!(pages(&[Some(60_000), None]).until().is_none());
    assert!(pages(&[None, Some(60_000)]).until().is_none());
    let until = pages(&[Some(u64::MAX), Some(5_000)]).until().unwrap();
    assert!(until <= Instant::now() + Duration::from_secs(5));
}

/// A pool with these servers connected.
async fn pool_with(upstreams: &[&str]) -> Arc<UpstreamPool> {
    let pool = static_catalog_pool(upstreams[0]).await;
    for upstream in &upstreams[1..] {
        connect(&pool, upstream).await;
    }
    pool
}

/// Connect UPSTREAM, in place of any connection it has.
async fn connect(pool: &UpstreamPool, upstream: &str) {
    let other = static_catalog_pool(upstream).await;
    let (connection, entry) = other.remove_connection_catalog_entry(upstream).await;
    drop(
        pool.install_connection_catalog_entry(
            upstream.to_owned(),
            connection.unwrap(),
            entry.unwrap(),
        )
        .await
        .unwrap(),
    );
}

async fn peer(pool: &UpstreamPool, upstream: &str) -> Peer<RoleClient> {
    pool.connections.read().await[upstream].peer.clone()
}

const TOOLS: UpstreamListing = UpstreamListing::Tools;

#[tokio::test]
async fn a_merged_list_takes_the_shortest_time_and_needs_every_server() {
    let pool = pool_with(&["long", "short", "none", "unheard"]).await;
    let (long, short) = (peer(&pool, "long").await, peer(&pool, "short").await);
    pool.record_list_freshness("long", None, &long, TOOLS, &pages(&[Some(600_000)]));
    pool.record_list_freshness("short", None, &short, TOOLS, &pages(&[Some(5_000)]));
    // A server without the capability does not stop the others from counting.
    pool.record_list_absent("none", None, &peer(&pool, "none").await, TOOLS);

    let ttl = async |names: &[&str]| {
        let sources = names
            .iter()
            .map(|name| source(name, None))
            .collect::<Vec<_>>();
        pool.merged_list_ttl_ms(TOOLS, &sources).await
    };
    assert_eq!(ttl(&[]).await, 0);
    assert_eq!(ttl(&["long"]).await, MAX_LIST_TTL_MS);
    assert_eq!(ttl(&["long", "none"]).await, MAX_LIST_TTL_MS);
    let both = ttl(&["long", "short"]).await;
    assert!((1..=5_000).contains(&both), "{both}");
    assert_eq!(ttl(&["long", "unheard"]).await, 0);
    let prompts = pool
        .merged_list_ttl_ms(UpstreamListing::Prompts, &[source("long", None)])
        .await;
    assert_eq!(prompts, 0);

    // A later listing that did not say, or that did not finish, ends it.
    pool.record_list_freshness("long", None, &long, TOOLS, &pages(&[None]));
    assert_eq!(ttl(&["long"]).await, 0);
    pool.forget_list_freshness("none", None, TOOLS);
    assert_eq!(ttl(&["none"]).await, 0);
}

#[tokio::test]
async fn a_server_that_reconnected_or_fails_no_longer_counts_as_fresh() {
    let pool = pool_with(&["github"]).await;
    let ttl = async || {
        pool.merged_list_ttl_ms(TOOLS, &[source("github", None)])
            .await
    };
    let say = async || {
        let peer = peer(&pool, "github").await;
        pool.record_list_freshness("github", None, &peer, TOOLS, &pages(&[Some(60_000)]));
    };
    say().await;
    assert_eq!(ttl().await, MAX_LIST_TTL_MS);

    let before = peer(&pool, "github").await;
    connect(&pool, "github").await;
    assert_eq!(ttl().await, 0, "the new connection said nothing");
    // An answer that arrives late is not about the new connection.
    pool.record_list_freshness("github", None, &before, TOOLS, &pages(&[Some(60_000)]));
    assert_eq!(ttl().await, 0);

    say().await;
    assert_eq!(ttl().await, MAX_LIST_TTL_MS);
    for _ in 0..crate::upstream::types::CIRCUIT_BREAKER_THRESHOLD {
        pool.record_failure_for("github", UpstreamCapability::Tools, "down")
            .await;
    }
    assert_eq!(ttl().await, 0, "its tools are left out now");
}

#[tokio::test]
async fn people_are_kept_apart() {
    let pool = pool_with(&["own"]).await;
    move_connection_to_subject_cache_with_tools(&pool, "own", "alice", Vec::new()).await;
    let key = ("own".to_owned(), "alice".to_owned());
    let peer = pool.subject_connections.read().await[&key].peer.clone();
    pool.record_list_freshness("own", Some("alice"), &peer, TOOLS, &pages(&[Some(600_000)]));

    for (subject, expected) in [
        (Some("alice"), MAX_LIST_TTL_MS),
        (Some("bob"), 0),
        (None, 0),
    ] {
        let ttl = pool
            .merged_list_ttl_ms(TOOLS, &[source("own", subject)])
            .await;
        assert_eq!(ttl, expected, "{subject:?}");
    }
    pool.subject_connections
        .write()
        .await
        .get_mut(&key)
        .unwrap()
        .last_used = Instant::now().checked_sub(SUBJECT_CONN_IDLE_TTL).unwrap();
    let ttl = pool
        .merged_list_ttl_ms(TOOLS, &[source("own", Some("alice"))])
        .await;
    assert_eq!(ttl, 0, "an idle connection's tools are left out");
}
