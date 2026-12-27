use super::*;

#[tokio::test]
async fn a_token_that_only_resembles_a_reference_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let context = context(&dir);
    let add = |token: &str| {
        let params = json!({ "provider": "claude", "label": "x", "token": token });
        dispatch(&context, "agent_host.accounts.add", params)
    };
    // Read as a reference with the space around it gone, so its shape is
    // refused before `op` runs.
    for reference in [" op://Pool/item", "op://Pool/item\r\n"] {
        let error = add(reference).await.unwrap_err();
        let ToolError::InvalidParam { message, param } = &error else {
            panic!("{reference:?}: {error:?}");
        };
        assert_eq!(param, "token");
        assert!(message.starts_with("not a 1Password secret reference"));
    }
    for typo in [
        "OP://Pool/item/field",
        "op:/Pool",
        "\"op://Pool/item/field\"",
    ] {
        let error = add(typo).await.unwrap_err();
        assert_eq!(error.kind(), "invalid_param", "{typo}");
        assert!(!format!("{error:?}").contains("Pool"), "{error:?}");
    }
    let listed = dispatch(&context, "agent_host.accounts.list", json!({}))
        .await
        .unwrap();
    assert_eq!(listed, json!([]));
    add(&format!(" {NOT_A_REAL_TOKEN}\n")).await.unwrap();
}
