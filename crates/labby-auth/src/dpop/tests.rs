use super::*;

const URI: &str = "https://lab.example.com/mcp";
const NOW: i64 = 1_800_000_000;

fn key() -> ProofKey {
    ProofKey::from_scalar(&[7; 32]).unwrap()
}

fn check(proof: &str, token: Option<&str>) -> Result<VerifiedProof, ProofError> {
    let uris = [URI.to_string()];
    let target = ProofTarget {
        method: "POST",
        uris: &uris,
        access_token: token,
    };
    verify_proof_at(proof, target, NOW)
}

fn proof_with(edit: impl FnOnce(&mut serde_json::Value, &mut serde_json::Value)) -> String {
    let key = key();
    let mut header = serde_json::json!({
        "typ": "dpop+jwt", "alg": "ES256",
        "jwk": {"kty": "EC", "crv": "P-256", "x": key.x, "y": key.y},
    });
    let mut claims = serde_json::json!({
        "jti": "one", "htm": "POST", "htu": URI, "iat": NOW,
        "ath": access_token_hash("token"),
    });
    edit(&mut header, &mut claims);
    key.sign(&header, &claims).unwrap()
}

#[test]
fn a_thumbprint_follows_rfc_7638() {
    // The example key and thumbprint of RFC 9449 sections 4.2 and 6.1.
    assert_eq!(
        thumbprint(
            "l8tFrhx-34tV3hRICRDY9zCkDlpBhF42UQUfWVAWBFs",
            "9VE4jf_Ok_o64zbTTlcuNJajHmt6v9TDVrU0CdvGRDA"
        ),
        "0ZcOCORZNYy-DWpqq30jZyJGHTN0d2HglBV3uiguA4I"
    );
}

#[test]
fn a_proof_from_labbys_own_key_passes() {
    let key = key();
    let proof = key
        .prove_at("POST", &format!("{URI}?a=b#c"), Some("token"), None, NOW)
        .unwrap();
    assert_eq!(
        check(&proof, Some("token")).unwrap().thumbprint,
        key.thumbprint()
    );
    assert!(is_thumbprint(&key.thumbprint()));
    assert!(!is_thumbprint("short"));
}

#[test]
fn a_scalar_outside_the_curve_order_makes_no_key() {
    assert!(ProofKey::from_scalar(&[0; 32]).is_none());
    assert!(ProofKey::from_scalar(&[0xff; 32]).is_none());
}

#[test]
fn each_failed_check_is_refused() {
    type Edit = fn(&mut serde_json::Value, &mut serde_json::Value);
    let cases: [(Edit, ProofError); 18] = [
        (|h, _| h["typ"] = "JWT".into(), ProofError::Malformed),
        (|h, _| h["alg"] = "none".into(), ProofError::Algorithm),
        (|h, _| h["alg"] = "HS256".into(), ProofError::Algorithm),
        (|h, _| h["alg"] = "RS256".into(), ProofError::Algorithm),
        (
            |h, _| h["crit"] = serde_json::json!(["x"]),
            ProofError::Malformed,
        ),
        (|h, _| h["jwk"]["d"] = "AAAA".into(), ProofError::Malformed),
        (
            |h, _| h["jwk"]["crv"] = "P-384".into(),
            ProofError::Malformed,
        ),
        (|h, _| h["jwk"]["x"] = "AAAA".into(), ProofError::Malformed),
        (
            |h, _| {
                let other = ProofKey::from_scalar(&[8; 32]).unwrap();
                h["jwk"]["x"] = other.x.into();
                h["jwk"]["y"] = other.y.into();
            },
            ProofError::Signature,
        ),
        (|_, c| c["jti"] = "".into(), ProofError::Malformed),
        (
            |_, c| c["jti"] = "j".repeat(257).into(),
            ProofError::Malformed,
        ),
        (|_, c| c["htm"] = "GET".into(), ProofError::Method),
        (
            |_, c| c["htu"] = "https://other.example.com/mcp".into(),
            ProofError::Uri,
        ),
        (
            |_, c| c["htu"] = "https://lab.example.com/mcp/x".into(),
            ProofError::Uri,
        ),
        (|_, c| c["iat"] = (NOW - 301).into(), ProofError::Time),
        (|_, c| c["iat"] = (NOW + 301).into(), ProofError::Time),
        (|_, c| c["ath"] = "wrong".into(), ProofError::AccessToken),
        (
            |_, c| {
                c.as_object_mut().unwrap().remove("ath");
            },
            ProofError::AccessToken,
        ),
    ];
    assert!(check(&proof_with(|_, _| {}), Some("token")).is_ok());
    let fraction = proof_with(|_, c| c["iat"] = 1_800_000_000.5_f64.into());
    assert!(check(&fraction, Some("token")).is_ok());
    for (index, (edit, expected)) in cases.into_iter().enumerate() {
        assert_eq!(
            check(&proof_with(edit), Some("token")),
            Err(expected),
            "case {index}"
        );
    }
    for garbage in ["", "a", "a.b.c", &"a".repeat(MAX_PROOF_BYTES + 1)] {
        assert_eq!(check(garbage, None), Err(ProofError::Malformed));
    }
}

#[test]
fn a_proof_is_accepted_once() {
    let cache = ProofReplayCache::default();
    let first = check(&proof_with(|_, _| {}), Some("token")).unwrap();
    assert_eq!(cache.consume_at(&first, NOW, 8), Ok(()));
    assert_eq!(cache.consume_at(&first, NOW, 8), Err(ProofError::Replayed));
}

#[test]
fn remembered_proofs_are_bounded_and_forgotten_once_expired() {
    let cache = ProofReplayCache::default();
    let proof = |id: u8, expires_at| VerifiedProof {
        thumbprint: String::new(),
        replay_id: [id; 32],
        expires_at,
    };
    for id in 0..5 {
        cache.consume_at(&proof(id, NOW + 10), NOW, 3).unwrap();
    }
    assert_eq!(cache.seen.lock().unwrap().ids.len(), 3);
    assert_eq!(
        cache.consume_at(&proof(4, NOW + 10), NOW, 3),
        Err(ProofError::Replayed)
    );
    cache.consume_at(&proof(9, NOW + 90), NOW + 11, 3).unwrap();
    assert_eq!(cache.seen.lock().unwrap().order.len(), 1);
}
