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
    assert!(router.status().await.pins.is_empty());
}

#[tokio::test]
async fn off_mode_never_engages_even_after_failures() {
    let router = router(GithubIpRouting::Off);
    assert!(!router.is_engaged());
    router.engage();
    router.invalidate("github.com").await;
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
    assert_eq!(router.status().await.pins.len(), 1);

    router.invalidate("github.com").await;
    assert!(router.status().await.pins.is_empty());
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

#[test]
fn merge_keeps_seeds_and_prefers_more_authoritative_labels() {
    let seed: IpAddr = "140.82.112.3".parse().unwrap();
    let resolved: IpAddr = "140.82.113.3".parse().unwrap();
    let local = local_candidates("github.com");
    assert!(local.iter().any(|(ip, _)| *ip == seed));

    // 同一 IP 同时来自种子与系统 DNS 时，标注升级为系统 DNS
    let network = vec![(seed, IpSource::SystemDns), (resolved, IpSource::Doh)];
    let merged = merge_candidates(network, local);
    let label = |ip: IpAddr| {
        merged
            .iter()
            .find(|(candidate, _)| *candidate == ip)
            .map(|(_, source)| *source)
    };
    assert_eq!(label(seed), Some(IpSource::SystemDns));
    assert_eq!(label(resolved), Some(IpSource::Doh));

    // 私有/保留地址不进入候选，即便来源声称可用
    let private = vec![("127.0.0.1".parse().unwrap(), IpSource::SystemDns)];
    let merged = merge_candidates(private, Vec::new());
    assert!(merged.is_empty());
}

#[test]
fn local_candidates_cover_every_whitelisted_host() {
    for host in crate::gateway::github::GITHUB_WHITELIST_HOSTS {
        let local = local_candidates(host);
        if seed_ips(host).is_empty() {
            continue;
        }
        assert!(
            !local.is_empty(),
            "{host} has seeds but produced no local candidate"
        );
        assert!(local
            .iter()
            .all(|(ip, source)| is_public(*ip) && *source == IpSource::Seed));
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
    let status = router.status().await;
    assert_eq!(status.mode, "always");
    assert!(status.engaged);
    assert_eq!(status.pins.len(), 1);
    assert_eq!(status.pins[0].host, "github.com");
    assert_eq!(status.pins[0].source, "doh");
    assert!(status.pins[0].stale);
    assert!(status.pins[0].age_secs >= PIN_TTL.as_secs());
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

/// 固定 fixture：候选与实测都由测试决定，不碰真实网络
struct FakeProbe {
    candidates: Vec<IpAddr>,
    /// 每个 IP 对应的首包耗时；`None` 表示这个候选直接失败
    first_byte: Vec<(IpAddr, Option<u64>)>,
    measure_calls: std::sync::atomic::AtomicUsize,
    /// 第 N 次之后的实测全部失败，用来验证"重测失败保留旧 pin"
    fail_from_call: std::sync::atomic::AtomicUsize,
}

impl FakeProbe {
    fn fail_after(&self, limit: usize) {
        self.fail_from_call
            .store(limit, std::sync::atomic::Ordering::Relaxed);
    }

    fn new(candidates: Vec<&str>, first_byte: Vec<(&str, Option<u64>)>) -> Arc<Self> {
        Arc::new(Self {
            candidates: candidates.iter().map(|ip| ip.parse().unwrap()).collect(),
            first_byte: first_byte
                .into_iter()
                .map(|(ip, ms)| (ip.parse().unwrap(), ms))
                .collect(),
            measure_calls: std::sync::atomic::AtomicUsize::new(0),
            fail_from_call: std::sync::atomic::AtomicUsize::new(usize::MAX),
        })
    }
}

impl RouteProbe for FakeProbe {
    fn candidates<'a>(&'a self, _host: &'a str) -> ProbeFuture<'a, Vec<(IpAddr, IpSource)>> {
        let list = self
            .candidates
            .iter()
            .map(|ip| (*ip, IpSource::Seed))
            .collect();
        Box::pin(async move { list })
    }

    fn measure<'a>(
        &'a self,
        _host: &'a str,
        ip: IpAddr,
        source: IpSource,
    ) -> ProbeFuture<'a, Option<Pin>> {
        let call = self
            .measure_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if call
            >= self
                .fail_from_call
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Box::pin(async move { None });
        }
        let first_byte = self
            .first_byte
            .iter()
            .find(|(candidate, _)| *candidate == ip)
            .and_then(|(_, ms)| *ms);
        Box::pin(async move {
            // 失败候选永久挂起：只有截止时间能让它退出
            if first_byte.is_none() {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            first_byte.map(|first_byte_ms| Pin {
                ip,
                source,
                connect_ms: first_byte_ms / 2,
                first_byte_ms,
                throughput_bps: None,
                measured_at: Instant::now(),
            })
        })
    }
}

#[tokio::test(start_paused = true)]
async fn deadline_keeps_candidates_that_finished_in_time() {
    // 三个候选：50ms 与 90ms 能在预算内回来，第三个永远不回来
    let probe = FakeProbe::new(
        vec!["140.82.112.3", "140.82.113.3", "140.82.114.3"],
        vec![
            ("140.82.112.3", Some(50)),
            ("140.82.113.3", Some(90)),
            ("140.82.114.3", None),
        ],
    );
    let router = IpRouter::with_probe(GithubIpRouting::Always, probe.clone());
    let pin = router
        .ensure_fresh("github.com")
        .await
        .expect("fast candidates must not be discarded when one hangs");
    assert_eq!(pin.ip.to_string(), "140.82.112.3");
    assert_eq!(pin.first_byte_ms, 50);
}

#[tokio::test(start_paused = true)]
async fn single_flight_measures_a_host_once() {
    let probe = FakeProbe::new(vec!["140.82.112.3"], vec![("140.82.112.3", Some(40))]);
    let router = IpRouter::with_probe(GithubIpRouting::Always, probe.clone());
    let (a, b) = tokio::join!(router.pin("github.com"), router.pin("github.com"));
    assert!(a.is_some() && b.is_some());
    assert_eq!(
        probe
            .measure_calls
            .load(std::sync::atomic::Ordering::Relaxed),
        1,
        "并发 pin 只应触发一次实测"
    );
}

#[tokio::test(start_paused = true)]
async fn failed_measure_falls_back_and_keeps_stale_pin() {
    // 第一次测得可用 IP，之后的实测全部失败：应保留旧 pin 而不是返回 None
    let probe = FakeProbe::new(vec!["140.82.112.3"], vec![("140.82.112.3", Some(60))]);
    let router = IpRouter::with_probe(GithubIpRouting::Always, probe.clone());
    assert!(router.pin("github.com").await.is_some());

    // 让 pin 过期，下一次 pin() 会重测；重测全灭
    {
        let mut pins = router.pins.write().await;
        if let Some(pin) = pins.get_mut("github.com") {
            pin.measured_at = Instant::now() - PIN_TTL - Duration::from_secs(1);
        }
    }
    probe.fail_after(1);
    let stale = router.ensure_fresh("github.com").await;
    assert!(
        stale.is_some(),
        "重测失败时必须保留旧 pin，避免抖动期掉到不可信解析"
    );
}
