use super::*;

fn exchange(email: &str, verified: Option<bool>, hosted: Option<&str>) -> ProviderExchange {
    ProviderExchange {
        subject: "visitor".into(),
        email: Some(email.into()),
        email_verified: verified,
        hosted_domain: hosted.map(Into::into),
        access_token: String::new(),
        refresh_token: None,
        expires_in: None,
        granted_scopes: Vec::new(),
        id_token: None,
        upstream_grant: None,
    }
}

#[test]
fn google_vouches_only_for_accounts_an_organization_runs() {
    let google = |email, verified, hosted| {
        vouched_domain(
            InboundProviderKind::Google,
            &exchange(email, verified, hosted),
        )
    };
    let corp = Some("corp.example");
    assert_eq!(
        google("Ann@Corp.example", Some(true), corp).as_deref(),
        Some("corp.example")
    );
    // A personal account with a company address, an unverified one, and an
    // address that could be read two ways.
    assert_eq!(google("ann@corp.example", Some(true), None), None);
    assert_eq!(google("ann@corp.example", Some(false), corp), None);
    assert_eq!(google("ann@corp.example", None, corp), None);
    assert_eq!(
        google("a@evil.example@corp.example", Some(true), corp),
        None
    );
}

#[test]
fn other_providers_need_a_verified_address_or_vouch_for_nothing() {
    let verified = exchange("ann@corp.example", Some(true), None);
    for (kind, vouches) in [
        (InboundProviderKind::Oidc, true),
        (InboundProviderKind::Authelia, true),
        (InboundProviderKind::Linear, false),
        (InboundProviderKind::McpTeam, false),
    ] {
        assert_eq!(vouched_domain(kind, &verified).is_some(), vouches);
        let unverified = exchange("ann@corp.example", Some(false), None);
        assert_eq!(vouched_domain(kind, &unverified), None);
    }
}
