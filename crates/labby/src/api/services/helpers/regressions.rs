use super::*;

#[tokio::test]
async fn params_must_be_an_object_or_absent() {
    let action = ACTIONS[0].name;
    for params in [
        json!("{\"limit\":1}"),
        json!(""),
        json!([]),
        json!(1),
        json!(false),
    ] {
        let req = make_req(action, params.clone());
        let error = handle_action("testsvc", test_surface(), None, req, ACTIONS, ok_dispatch)
            .await
            .expect_err(&format!("accepted params {params}"))
            .error;
        assert_eq!(error.kind(), "invalid_param");
        assert_eq!(error.user_message(), "params must be an object");
    }
    for params in [Value::Null, json!({}), json!({ "params": "text" })] {
        let req = make_req(action, params.clone());
        let result =
            handle_action("testsvc", test_surface(), None, req, ACTIONS, ok_dispatch).await;
        assert!(result.is_ok(), "refused params {params}");
    }
}

#[tokio::test]
async fn an_action_the_caller_may_not_run_is_refused_before_its_params() {
    const ADMIN_ACTIONS: &[ActionSpec] = &[ActionSpec {
        name: "admin.run",
        description: "Admin only",
        destructive: false,
        requires_admin: true,
        returns: "object",
        output_schema: None,
        params: &[],
    }];
    for (action, kind) in [
        ("admin.run", "auth_failed"),
        ("no.such.action", "unknown_action"),
    ] {
        let req = make_req(action, json!("text"));
        let refused = handle_action(
            "testsvc",
            test_surface(),
            None,
            req,
            ADMIN_ACTIONS,
            ok_dispatch,
        )
        .await
        .expect_err("refused");
        assert_eq!(refused.error.kind(), kind);
    }
}
