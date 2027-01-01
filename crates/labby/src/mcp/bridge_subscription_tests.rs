use super::*;
use serde_json::json;

#[test]
fn bridge_does_not_acknowledge_what_no_labby_follows() {
    let status = "lab://gateway/status";
    let asked = |uris: &[&str]| {
        SubscriptionFilter::builder()
            .resource_subscriptions(uris.iter().copied())
            .build()
    };
    assert_eq!(
        passed_on(&asked(&["lab://catalog", status])),
        asked(&[status])
    );
    // The daemon gives the reasons where nothing is left.
    let nothing = asked(&["lab://catalog"]);
    assert_eq!(passed_on(&nothing), nothing);
    // The bridge does not relay what other extensions send.
    let mut more = asked(&[status]);
    for field in [
        crate::mcp::agent_events::EVENTS_LIST_CHANGED_FILTER,
        "fooListChanged",
    ] {
        more.extensions.insert(field.to_owned(), json!(true));
    }
    let fields: Vec<_> = passed_on(&more).extensions.into_iter().collect();
    assert_eq!(
        fields,
        [(
            crate::mcp::agent_events::EVENTS_LIST_CHANGED_FILTER.to_owned(),
            json!(true)
        )]
    );
}
