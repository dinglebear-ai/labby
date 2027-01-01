use super::*;

#[test]
fn plain_http_never_leaves_this_computer() {
    let local = Url::parse("http://localhost:8765/").unwrap();
    let web = Url::parse("https://labby.example/").unwrap();
    for ip in ["127.0.0.1", "127.8.8.8", "::1"] {
        assert!(check_plain_http_stays_here(&local, ip.parse().unwrap()).is_ok());
    }
    for ip in ["192.168.1.10", "100.100.10.10", "192.0.2.1", "fd00::1"] {
        let ip: IpAddr = ip.parse().unwrap();
        let refused = check_plain_http_stays_here(&local, ip).unwrap_err();
        assert_eq!(refused.kind(), OAuthEgressKind::SsrfBlocked);
        assert!(check_plain_http_stays_here(&web, ip).is_ok());
    }
}
