use super::*;
use clap::Parser;
use labby_runtime::gateway_config::UpstreamConfig;

#[derive(Parser)]
struct Join {
    #[command(flatten)]
    args: JoinArgs,
}

#[test]
fn an_upstream_is_separate_from_chat_and_account_access() {
    for args in [vec!["join"], vec!["join", "--open-chats"]] {
        assert!(Join::parse_from(args).args.main_upstream.is_none());
    }
    let args = Join::parse_from(["join", "--main-upstream", "home"]).args;
    assert!(!args.open_chats);
    assert_eq!(args.main_upstream.as_deref(), Some("home"));
    let (_, request) = request(RelayCommand::Join(args), &Value::Null, &Value::Null, || {
        Ok("invite".into())
    })
    .unwrap();
    assert_eq!(request, json!({"code":"invite","accounts_only":true}));
}

#[test]
fn only_the_joined_address_goes_to_the_skill_and_tool_upstream() {
    let joined =
        json!({"joined":{"url":"https://lab.example/base","machine":"other","loans":[{}]}});
    let params = main_upstream_params(&joined, "home").unwrap();
    assert_eq!(
        params,
        json!({"spec":{
            "name":"home", "url":"https://lab.example/base/mcp", "proxy_skills":true,
            "oauth":{"mode":"authorization_code_pkce","scopes":["lab"],"registration":{"strategy":"dynamic"}}
        }})
    );
    let upstream: UpstreamConfig = serde_json::from_value(params["spec"].clone()).unwrap();
    upstream.validate().unwrap();
    assert!(main_upstream_params(&json!({"joined":null}), "home").is_err());
}
