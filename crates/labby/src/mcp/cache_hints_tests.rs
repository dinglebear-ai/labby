use super::*;

#[test]
fn labbys_own_resources_keep_labbys_cache_time() {
    let request = ReadResourceRequestParams::new("lab://catalog");
    let own = with_read_hints(ReadResourceResult::new(vec![]), &request, 60_000);
    assert_eq!(own.ttl_ms, Some(60_000));
    assert_eq!(own.cache_scope, Some(CacheScope::Private));
}
