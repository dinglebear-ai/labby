use super::*;

/// What the sandbox is told to call must be there: two names that make one
/// helper key leave no helper, so their rows name the call by id.
#[test]
fn discovery_rows_name_only_helpers_the_proxy_defines() {
    let tool = |namespace, name| CatalogDescriptor::tool(namespace, name, "", None, None);
    let tools = [
        tool("mail", "发送邮件"),
        tool("mail", "读取邮件"),
        tool("mail", "archive"),
        tool("my-srv", "ping"),
        tool("my_srv", "ping"),
    ];
    let catalog = tools.iter().collect::<Vec<_>>();
    let sources = render_catalog_sources(&catalog, MAX_CATALOG_PROXY_BYTES).unwrap();
    let rows: Vec<Value> = serde_json::from_str(&sources.discovery_json).unwrap();
    let helpers = rows
        .iter()
        .map(|row| row["helper"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        helpers,
        [
            "callTool(\"mail::发送邮件\", params)",
            "callTool(\"mail::读取邮件\", params)",
            "codemode.mail.archive",
            "callTool(\"my-srv::ping\", params)",
            "callTool(\"my_srv::ping\", params)",
        ]
    );
}
