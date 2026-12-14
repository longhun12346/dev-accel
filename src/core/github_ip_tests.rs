use super::*;
use crate::env::config::GithubIpRouting;

fn router(mode: GithubIpRouting) -> Arc<IpRouter> {
    IpRouter::new(mode)
}

#[tokio::test]
async fn non_whitelisted_hosts_never_get_a_pin() {
    let router = router(GithubIpRouting::Always);
    assert!(router.pin("example.com").await.is_none());
    assert!(router.pin("github.com.evil.test").await.is_none());
    assert!(router.pin("api.github.com").await.is_none());
    assert!(router.status().await.is_empty());
}

#[tokio::test]
async fn off_mode_never_engages_even_after_failures() {
    let router = router(GithubIpRouting::Off);
    assert!(!router.is_engaged());
    router.engage();
    router.invalidate("github.com");
    assert!(!router.is_engaged());
    assert!(router.pin("github.com").await.is_none());
}

#[tokio::test]
async fn auto_mode_only_engages_after_a_direct_failure() {
    let router = router(GithubIpRouting::Auto);
    assert!(!router.is_engaged());
    assert!(router.pin("github.com").await.is_none());
    router.engage();
    assert!(router.is_engaged());
    router.disengage();
    assert!(!router.is_engaged());
}

#[tokio::test]
async fn always_mode_is_engaged_from_the_start_and_ignores_disengage() {
    let router = router(GithubIpRouting::Always);
    assert!(router.is_engaged());
    router.disengage();
    assert!(router.is_engaged());
}

#[tokio::test]
async fn invalidate_drops_the_cached_pin() {
    let router = router(GithubIpRouting::Auto);
    let pin = Pin {
        ip: "140.82.112.3".parse().unwrap(),
        source: IpSource::Seed,
        connect_ms: 30,
        first_byte_ms: 90,
        throughput_bps: Some(2 * 1024 * 1024),
        measured_at: Instant::now(),
    };
    router.pins.write().await.insert("github.com".into(), pin);
    assert_eq!(router.status().await.len(), 1);

    router.invalidate("github.com");
    assert!(router.status().await.is_empty());
    assert!(router.is_engaged());
}

#[test]
fn seeds_only_cover_whitelisted_hosts_and_are_public() {
    for (host, ips) in SEED_IPS {
        assert!(
            allowed_host(host),
            "seed host {host} must be in the github whitelist"
        );
        assert!(!ips.is_empty(), "seed host {host} has no addresses");
        for ip in *ips {
            let parsed: IpAddr = ip.parse().unwrap_or_else(|_| panic!("bad seed ip {ip}"));
            assert!(is_public(parsed), "seed ip {ip} must be globally routable");
        }
    }
}

#[tokio::test]
async fn candidates_always_include_seeds_and_stay_public() {
    let found = candidates("github.com").await;
    assert!(!found.is_empty());
    for (ip, _) in &found {
        assert!(is_public(*ip));
    }
    // 同一 IP 只能出现一次，来源按 系统 DNS > DoH > 种子 的顺序保留
    let unique: std::collections::BTreeSet<IpAddr> = found.iter().map(|(ip, _)| *ip).collect();
    assert_eq!(unique.len(), found.len());
    // 种子必须原样出现在候选里，否则"DNS 全灭"时无兜底
    for ip in seed_ips("github.com") {
        assert!(
            found.iter().any(|(candidate, _)| *candidate == ip),
            "seed ip {ip} missing from candidates"
        );
    }
}

#[test]
fn unknown_hosts_have_no_seed() {
    assert!(seed_ips("example.com").is_empty());
    assert!(seed_ips("api.github.com").is_empty());
}

#[test]
fn doh_answers_only_keep_a_records() {
    let body = r#"{"Status":0,"Answer":[
        {"name":"github.com","type":1,"data":"140.82.112.3"},
        {"name":"github.com","type":28,"data":"2606:50c0:8000::153"},
        {"name":"github.com","type":5,"data":"alias.github.com"},
        {"name":"github.com","type":1,"data":"not-an-ip"}
    ]}"#;
    assert_eq!(
        parse_doh_answers(body),
        vec!["140.82.112.3".parse::<IpAddr>().unwrap()]
    );
    assert!(parse_doh_answers("not json").is_empty());
    assert!(parse_doh_answers("{}").is_empty());
}

#[test]
fn ranking_prefers_first_byte_over_connect() {
    let fast_first_byte = Pin {
        ip: "140.82.112.3".parse().unwrap(),
        source: IpSource::Seed,
        connect_ms: 60,
        first_byte_ms: 80,
        throughput_bps: None,
        measured_at: Instant::now(),
    };
    let slow_first_byte = Pin {
        ip: "140.82.113.3".parse().unwrap(),
        source: IpSource::Seed,
        connect_ms: 20,
        first_byte_ms: 400,
        throughput_bps: None,
        measured_at: Instant::now(),
    };
    assert!(fast_first_byte.score_ms() < slow_first_byte.score_ms());
}

#[tokio::test]
async fn status_reports_age_and_staleness() {
    let router = router(GithubIpRouting::Always);
    let stale = Pin {
        ip: "140.82.114.3".parse().unwrap(),
        source: IpSource::Doh,
        connect_ms: 40,
        first_byte_ms: 120,
        throughput_bps: None,
        measured_at: Instant::now() - PIN_TTL - Duration::from_secs(5),
    };
    router.pins.write().await.insert("github.com".into(), stale);
    let views = router.status().await;
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].host, "github.com");
    assert_eq!(views[0].source, "doh");
    assert!(views[0].stale);
    assert!(views[0].age_secs >= PIN_TTL.as_secs());
}

#[test]
fn routing_failures_are_recognised_from_forward_reasons() {
    assert!(is_routing_failure("tcp-reset: connection reset by peer"));
    assert!(is_routing_failure("tls-fail: invalid peer certificate"));
    assert!(is_routing_failure("dns-fail: failed to lookup address"));
    assert!(is_routing_failure("tcp-timeout: timed out"));
    assert!(!is_routing_failure("http-404"));
    assert!(!is_routing_failure("direct-and-mirrors-failed"));
}
