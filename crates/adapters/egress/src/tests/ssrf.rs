//! Refusals before any connection: resolved private addresses, IP literals, rebinding, the
//! allowlist, unresolvable hosts and plain HTTP.

use std::time::Duration;

use rustdrive_application::ports::{EgressClient, EgressError};
use rustdrive_domain::{BlockClass, EgressAllowlist, HostPattern};

use super::server::{self, Reply};
use super::{Scripted, Silent, get, reaching_loopback, settings, strict};

const PRIVATE: EgressError = EgressError::Blocked(BlockClass::PrivateAddress);

#[tokio::test]
async fn ssrf_a_host_resolving_to_loopback_is_refused_without_connecting() {
    let target = server::tls("egress.test", Reply::Status(200, Vec::new())).await;
    let guard = strict(Scripted::new(vec![vec!["127.0.0.1"]]));
    let url = format!("https://egress.test:{}/", target.addr.port());
    assert_eq!(guard.send(get(&url)).await.unwrap_err(), PRIVATE);
    assert_eq!(
        guard.check_target(&url, &EgressAllowlist::any()).await,
        Err(PRIVATE)
    );
    assert_eq!(target.connections(), 0);
}

#[tokio::test]
async fn ssrf_hosts_resolving_into_any_blocked_range_are_refused() {
    let addresses = [
        "10.0.0.5",
        "100.64.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "192.168.1.1",
        "198.18.0.1",
        "224.0.0.1",
        "0.0.0.0",
        "::1",
        "fc00::1",
        "fe80::1",
        "fd00:ec2::254",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "::127.0.0.1",
        "64:ff9b::a9fe:a9fe",
    ];
    for address in addresses {
        let guard = strict(Scripted::new(vec![vec![address]]));
        let refused = guard.send(get("https://hooks.example.com/")).await;
        assert_eq!(refused.unwrap_err(), PRIVATE, "{address}");
    }
}

#[tokio::test]
async fn ssrf_one_private_address_among_public_ones_refuses_the_host() {
    let guard = strict(Scripted::new(vec![vec!["203.0.113.7", "10.0.0.1"]]));
    let refused = guard.send(get("https://hooks.example.com/")).await;
    assert_eq!(refused.unwrap_err(), PRIVATE);
}

#[tokio::test]
async fn ssrf_ip_literals_are_checked_without_dns() {
    let resolver = Scripted::new(vec![vec!["203.0.113.7"]]);
    let guard = strict(resolver.clone());
    for url in [
        "https://127.0.0.1/",
        "https://169.254.169.254/latest/meta-data/",
        "https://[::1]/",
        "https://[fd00:ec2::254]/",
        "https://[::ffff:10.0.0.1]/",
        "https://0x7f000001/",
        "https://[64:ff9b::7f00:1]/",
    ] {
        assert_eq!(guard.send(get(url)).await.unwrap_err(), PRIVATE, "{url}");
    }
    assert_eq!(resolver.calls(), 0);
}

/// The guard resolves once and connects only to what it checked: a resolver that answers a
/// public address first and loopback next never gets the client to the loopback server, even
/// with loopback exempted.
#[tokio::test]
async fn ssrf_dns_rebinding_cannot_redirect_the_connection() {
    let target = server::tls("egress.test", Reply::Status(200, Vec::new())).await;
    let resolver = Scripted::new(vec![vec!["203.0.113.1"], vec!["127.0.0.1"]]);
    let short = super::super::EgressSettings {
        timeout: Duration::from_secs(1),
        ..settings()
    };
    let guard = reaching_loopback(resolver.clone(), short);
    let url = format!("https://egress.test:{}/", target.addr.port());
    let err = guard.send(get(&url)).await.unwrap_err();
    assert!(
        matches!(err, EgressError::Network | EgressError::Timeout),
        "{err:?}"
    );
    assert_eq!(resolver.calls(), 1, "resolved exactly once");
    assert_eq!(target.connections(), 0, "never reached the rebound address");
}

/// A target checked when a subscription is created and rebound before delivery is checked
/// again: each request resolves and checks afresh.
#[tokio::test]
async fn ssrf_rebinding_between_check_and_send_is_refused() {
    let target = server::tls("egress.test", Reply::Status(200, Vec::new())).await;
    let guard = strict(Scripted::new(vec![vec!["203.0.113.1"], vec!["127.0.0.1"]]));
    let url = format!("https://egress.test:{}/", target.addr.port());
    assert_eq!(
        guard.check_target(&url, &EgressAllowlist::any()).await,
        Ok(())
    );
    assert_eq!(guard.send(get(&url)).await.unwrap_err(), PRIVATE);
    assert_eq!(target.connections(), 0);
}

#[tokio::test]
async fn ssrf_hosts_outside_the_allowlist_are_refused_before_dns() {
    let resolver = Scripted::new(vec![vec!["203.0.113.7"]]);
    let guard = strict(resolver.clone());
    let only = EgressAllowlist::only(vec![HostPattern::parse("*.example.com").unwrap()]);
    let mut request = get("https://hooks.example.org/");
    request.allowlist = only.unwrap();
    let refused = guard.send(request.clone()).await.unwrap_err();
    assert_eq!(refused, EgressError::Blocked(BlockClass::NotAllowlisted));
    let checked = guard.check_target(&request.url, &request.allowlist).await;
    assert_eq!(
        checked,
        Err(EgressError::Blocked(BlockClass::NotAllowlisted))
    );
    request.allowlist = EgressAllowlist::only(Vec::new()).unwrap();
    request.url = "https://hooks.example.com/".into();
    let refused = guard.send(request).await.unwrap_err();
    assert_eq!(refused, EgressError::Blocked(BlockClass::NotAllowlisted));
    assert_eq!(resolver.calls(), 0, "no lookup for a refused host");
}

#[tokio::test]
async fn ssrf_unresolvable_hosts_are_refused() {
    let guard = strict(Scripted::failing());
    let refused = guard.send(get("https://nowhere.example.com/")).await;
    assert_eq!(
        refused.unwrap_err(),
        EgressError::Blocked(BlockClass::Unresolvable)
    );
    let guard = strict(Scripted::new(vec![Vec::new()]));
    let any = EgressAllowlist::any();
    let refused = guard.check_target("https://empty.example.com/", &any).await;
    assert_eq!(refused, Err(EgressError::Blocked(BlockClass::Unresolvable)));
}

/// The timeout covers resolution: a name server that never answers fails the request and the
/// target check at 10 s instead of holding them (paused clock).
#[tokio::test(start_paused = true)]
async fn ssrf_a_silent_name_server_times_out_at_ten_seconds() {
    let guard = crate::EgressGuard::new(settings())
        .unwrap()
        .with_resolver(std::sync::Arc::new(Silent));
    let started = tokio::time::Instant::now();
    let err = guard.send(get("https://slow.example.com/")).await;
    assert_eq!(err.unwrap_err(), EgressError::Timeout);
    assert_eq!(started.elapsed(), Duration::from_secs(10));
    let started = tokio::time::Instant::now();
    let any = EgressAllowlist::any();
    let checked = guard.check_target("https://slow.example.com/", &any).await;
    assert_eq!(checked, Err(EgressError::Timeout));
    assert_eq!(started.elapsed(), Duration::from_secs(10));
}

#[tokio::test]
async fn ssrf_plain_http_and_user_information_are_refused_before_dns() {
    let target = server::listener().await;
    let resolver = Scripted::new(vec![vec!["127.0.0.1"]]);
    let guard = reaching_loopback(resolver.clone(), settings());
    let port = target.addr.port();
    let http = guard
        .send(get(&format!("http://egress.test:{port}/")))
        .await;
    assert_eq!(http.unwrap_err(), EgressError::Blocked(BlockClass::Scheme));
    let userinfo = guard
        .send(get(&format!("https://u:p@egress.test:{port}/")))
        .await;
    assert_eq!(userinfo.unwrap_err(), EgressError::Blocked(BlockClass::Url));
    assert_eq!((resolver.calls(), target.connections()), (0, 0));
}

#[tokio::test]
async fn ssrf_refusals_never_name_the_resolved_address() {
    let guard = strict(Scripted::new(vec![vec!["10.1.2.3"]]));
    let err = guard
        .send(get("https://hooks.example.com/"))
        .await
        .unwrap_err();
    for text in [err.to_string(), err.class().to_owned(), format!("{err:?}")] {
        assert!(!text.contains("10.1.2.3"), "{text}");
    }
}

/// The development overrides (off in the SSRF suite) let private and plain-HTTP targets
/// through; they are what local compose runs and Playwright receivers use.
#[tokio::test]
async fn the_development_overrides_relax_the_address_and_scheme_rules() {
    let target = server::tls("egress.test", Reply::Status(204, Vec::new())).await;
    let relaxed = super::super::EgressSettings {
        allow_private_targets: true,
        allow_http: true,
        ..settings()
    };
    let resolver = Scripted::new(vec![vec!["127.0.0.1"]]);
    let guard = crate::EgressGuard::new(relaxed)
        .unwrap()
        .with_resolver(resolver);
    let url = format!("https://egress.test:{}/", target.addr.port());
    assert_eq!(guard.send(get(&url)).await.unwrap().status, 204);
    let any = EgressAllowlist::any();
    let http = guard.check_target("http://egress.test/", &any).await;
    assert_eq!(http, Ok(()));
}
