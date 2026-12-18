use super::live::{measure, FixedDns};
use super::*;
use crate::env::config::GithubIpRouting;
use reqwest::dns::{Name, Resolve};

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
fn doh_answers_keep_a_and_aaaa_records() {
    let body = r#"{"Status":0,"Answer":[
        {"name":"github.com","type":1,"data":"140.82.112.3"},
        {"name":"github.com","type":28,"data":"2606:50c0:8000::153"},
        {"name":"github.com","type":5,"data":"alias.github.com"},
        {"name":"github.com","type":1,"data":"not-an-ip"}
    ]}"#;
    assert_eq!(
        parse_doh_answers(body),
        vec![
            "140.82.112.3".parse::<IpAddr>().unwrap(),
            "2606:50c0:8000::153".parse::<IpAddr>().unwrap(),
        ]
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
    /// 每个 IP 对应的实测吞吐；列表里没有就是 `None`（样本不足）
    throughput: Vec<(IpAddr, Option<u64>)>,
    measure_calls: std::sync::atomic::AtomicUsize,
    /// 第二轮（吞吐实测）被调用的次数
    deep_calls: std::sync::atomic::AtomicUsize,
    /// 第 N 次之后的实测全部失败，用来验证"重测失败保留旧 pin"
    fail_from_call: std::sync::atomic::AtomicUsize,
}

impl FakeProbe {
    fn fail_after(&self, limit: usize) {
        self.fail_from_call
            .store(limit, std::sync::atomic::Ordering::Relaxed);
    }

    fn new(candidates: Vec<&str>, first_byte: Vec<(&str, Option<u64>)>) -> Arc<Self> {
        Self::with_throughput(candidates, first_byte, vec![])
    }

    fn with_throughput(
        candidates: Vec<&str>,
        first_byte: Vec<(&str, Option<u64>)>,
        throughput: Vec<(&str, Option<u64>)>,
    ) -> Arc<Self> {
        Arc::new(Self {
            candidates: candidates.iter().map(|ip| ip.parse().unwrap()).collect(),
            first_byte: first_byte
                .into_iter()
                .map(|(ip, ms)| (ip.parse().unwrap(), ms))
                .collect(),
            throughput: throughput
                .into_iter()
                .map(|(ip, bps)| (ip.parse().unwrap(), bps))
                .collect(),
            measure_calls: std::sync::atomic::AtomicUsize::new(0),
            deep_calls: std::sync::atomic::AtomicUsize::new(0),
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
        let throughput = self
            .throughput
            .iter()
            .find(|(candidate, _)| *candidate == ip)
            .and_then(|(_, bps)| *bps);
        Box::pin(async move {
            // 真实测量无论如何都要时间：成功候选要等首包，失败候选挂住
            // 直到截止时间把它砍掉（真机是 2s 连接超时）。
            let latency = first_byte.map_or(Duration::from_secs(30), Duration::from_millis);
            tokio::time::sleep(latency).await;
            // 粗筛（8KiB 样本）量不出吞吐：真实实现这一轮一律给 None
            let _ = throughput;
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

    fn measure_deep<'a>(&'a self, _host: &'a str, base: &'a Pin) -> ProbeFuture<'a, Option<Pin>> {
        self.deep_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let throughput = self
            .throughput
            .iter()
            .find(|(candidate, _)| *candidate == base.ip)
            .and_then(|(_, bps)| *bps);
        let base = base.clone();
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(400)).await;
            throughput.map(|bps| Pin {
                ip: base.ip,
                source: base.source,
                connect_ms: base.connect_ms,
                first_byte_ms: base.first_byte_ms,
                throughput_bps: Some(bps),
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

/// 真机 2026-12-17：`github.com` 的 6 个 IPv4 种子全被墙（各自挂满 2s），
/// 系统 DNS 返回的 IPv6 地址排在它们后面。测量并发只有 4 且总预算 2.5s，
/// 前 4 个死种子占满窗口，排最后的可用地址根本轮不到 → 面板永远没有
/// github.com 的 pin，请求只能回落系统 DNS 并 502。
#[tokio::test(start_paused = true)]
async fn dead_candidates_in_front_must_not_starve_a_working_one() {
    let probe = FakeProbe::new(
        vec![
            "20.205.243.166",
            "20.27.177.113",
            "140.82.112.3",
            "140.82.113.3",
            "140.82.114.3",
            "140.82.116.3",
            "2606:50c0:8003::154",
        ],
        vec![
            ("20.205.243.166", None),
            ("20.27.177.113", None),
            ("140.82.112.3", None),
            ("140.82.113.3", None),
            ("140.82.114.3", None),
            ("140.82.116.3", None),
            // 排在最后的 IPv6 才是通的（真机上 210ms 首包）
            ("2606:50c0:8003::154", Some(210)),
        ],
    );
    let router = IpRouter::with_probe(GithubIpRouting::Always, probe.clone());
    let pin = router
        .ensure_fresh("github.com")
        .await
        .expect("a working candidate behind dead ones must still be measured");
    assert_eq!(pin.ip.to_string(), "2606:50c0:8003::154");
    assert_eq!(
        probe
            .measure_calls
            .load(std::sync::atomic::Ordering::Relaxed),
        7,
        "every candidate must be given a slot in the same round"
    );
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

#[test]
fn source_labels_are_stable() {
    // 这三个字符串会直接出现在 /api/status 与控制台，改动等于改对外契约
    assert_eq!(IpSource::Seed.as_str(), "seed");
    assert_eq!(IpSource::SystemDns.as_str(), "system-dns");
    assert_eq!(IpSource::Doh.as_str(), "doh");
}

#[tokio::test]
async fn status_mode_label_covers_every_variant() {
    // 光有 `engaged=false` 分不清「关了」和「没触发」，mode 字段必须各自如实
    for (mode, label) in [
        (GithubIpRouting::Off, "off"),
        (GithubIpRouting::Auto, "auto"),
        (GithubIpRouting::Always, "always"),
    ] {
        let status = router(mode).status().await;
        assert_eq!(status.mode, label);
        assert!(status.pins.is_empty());
    }
}

#[test]
fn is_public_rejects_private_loopback_and_mapped_forms() {
    // 这个判断错了会把用户导到内网地址，属于安全边界而不是性能优化
    assert!(is_public("140.82.112.3".parse().unwrap()));
    assert!(is_public("2606:4700::1111".parse().unwrap()));
    assert!(
        is_public("::ffff:140.82.112.3".parse().unwrap()),
        "IPv4-mapped 的公网地址应还原成 V4 后判定为可用"
    );
    assert!(
        !is_public("::ffff:127.0.0.1".parse().unwrap()),
        "IPv4-mapped 的回环地址必须拒绝"
    );
    assert!(!is_public("127.0.0.1".parse().unwrap()));
    assert!(!is_public("10.0.0.1".parse().unwrap()));
    assert!(!is_public("192.168.1.1".parse().unwrap()));
    assert!(!is_public("::1".parse().unwrap()));
    assert!(!is_public("fd00::1".parse().unwrap()));
    assert!(!is_public("239.1.2.3".parse().unwrap()), "组播地址不可用");
}

#[tokio::test(start_paused = true)]
async fn empty_candidates_fall_back_to_system_dns() {
    // 采集全空（DNS/DoH 都没回来）时必须立刻交回系统 DNS，不能阻塞等预算耗尽
    let probe = FakeProbe::new(vec![], vec![]);
    let router = IpRouter::with_probe(GithubIpRouting::Always, probe);
    assert!(router.ensure_fresh("github.com").await.is_none());
    assert!(router.pin("github.com").await.is_none());
}

#[tokio::test(start_paused = true)]
async fn no_pin_and_no_usable_candidate_returns_none() {
    // 没有旧 pin 且实测全失败：回退系统 DNS，而不是塞一个不可用的 IP
    let probe = FakeProbe::new(vec!["140.82.112.3"], vec![("140.82.112.3", None)]);
    probe.fail_after(0);
    let router = IpRouter::with_probe(GithubIpRouting::Always, probe);
    assert!(router.ensure_fresh("github.com").await.is_none());
    assert!(router.status().await.pins.is_empty());
}

#[tokio::test]
async fn ensure_fresh_rejects_non_whitelisted_hosts() {
    // `pin()` 有 is_engaged 短路，这里直接打 ensure_fresh，确保白名单检查本身在
    let router = router(GithubIpRouting::Always);
    assert!(router.ensure_fresh("example.com").await.is_none());
    assert!(router
        .ensure_fresh("raw.githubusercontent.com.evil.test")
        .await
        .is_none());
}

#[tokio::test(start_paused = true)]
async fn low_throughput_candidates_lose_to_slower_but_fatter_pipes() {
    // 首包最快但带宽只有 64 KiB/s 的候选必须被刷掉：大文件下载看的是吞吐，
    // 只按首包选会挑出一握手就通、下载却卡死的 IP
    let probe = FakeProbe::with_throughput(
        vec!["140.82.112.3", "140.82.113.3"],
        vec![("140.82.112.3", Some(30)), ("140.82.113.3", Some(200))],
        vec![
            ("140.82.112.3", Some(64 * 1024)),
            ("140.82.113.3", Some(2 * 1024 * 1024)),
        ],
    );
    let router = IpRouter::with_probe(GithubIpRouting::Always, probe);
    let pin = router
        .ensure_fresh("github.com")
        .await
        .expect("带宽达标的候选必须被选中");
    assert_eq!(pin.ip.to_string(), "140.82.113.3");
}

#[tokio::test(start_paused = true)]
async fn faster_sustained_pipe_wins_even_with_a_slower_first_byte() {
    // 两条都通时按连续吞吐选，不再按首包：真机上首包 0.85s 的 IP 整页能跑
    // 32KB/s，首包 4.7s 的那个反而只有 9KB/s，按首包挑等于专挑慢的
    let probe = FakeProbe::with_throughput(
        vec!["140.82.112.3", "140.82.113.3"],
        vec![("140.82.112.3", Some(30)), ("140.82.113.3", Some(200))],
        vec![
            ("140.82.112.3", Some(512 * 1024)),
            ("140.82.113.3", Some(2 * 1024 * 1024)),
        ],
    );
    let router = IpRouter::with_probe(GithubIpRouting::Always, probe);
    let pin = router.ensure_fresh("github.com").await.expect("issue");
    assert_eq!(pin.ip.to_string(), "140.82.113.3");
}

#[tokio::test(start_paused = true)]
async fn candidate_with_no_measured_throughput_loses_to_a_measured_pipe() {
    // 吞吐未知 ≠ 快：样本没凑够说明它连 64KiB 都没拉完，手上有实测值的优先
    let probe = FakeProbe::with_throughput(
        vec!["140.82.112.3", "140.82.113.3"],
        vec![("140.82.112.3", Some(20)), ("140.82.113.3", Some(900))],
        vec![("140.82.113.3", Some(64 * 1024))],
    );
    let router = IpRouter::with_probe(GithubIpRouting::Always, probe);
    let pin = router.ensure_fresh("github.com").await.expect("issue");
    assert_eq!(pin.ip.to_string(), "140.82.113.3");
}

#[tokio::test(start_paused = true)]
async fn deep_measurement_stays_within_the_shortlist() {
    // 第二轮要为每个候选真拉 128KiB：只测粗筛前几名，否则选路自己就把流量吃光
    let candidates = vec![
        "140.82.112.1",
        "140.82.112.2",
        "140.82.112.3",
        "140.82.112.4",
        "140.82.112.5",
        "140.82.112.6",
    ];
    let first_byte: Vec<(&str, Option<u64>)> = candidates
        .iter()
        .enumerate()
        .map(|(index, ip)| (*ip, Some(10 * (index as u64 + 1))))
        .collect();
    let throughput: Vec<(&str, Option<u64>)> = candidates
        .iter()
        .map(|ip| (*ip, Some(300 * 1024)))
        .collect();
    let probe = FakeProbe::with_throughput(candidates.clone(), first_byte, throughput);
    let router = IpRouter::with_probe(
        GithubIpRouting::Always,
        Arc::clone(&probe) as Arc<FakeProbe>,
    );
    router.ensure_fresh("github.com").await.expect("issue");
    assert!(
        probe.deep_calls.load(std::sync::atomic::Ordering::Relaxed) <= MEASURE_SHORTLIST,
        "第二轮只该覆盖 {MEASURE_SHORTLIST} 个候选"
    );
}

#[tokio::test]
async fn shortlist_keeps_the_lowest_latency_candidates() {
    // 粗筛排名只看首包 / 建连：第二轮的名额必须给最可能可用的那几个
    let pins: Vec<Pin> = (1..=6u8)
        .map(|index| Pin {
            ip: format!("140.82.112.{index}").parse().unwrap(),
            source: IpSource::Seed,
            connect_ms: 10 * index as u64,
            first_byte_ms: 10 * index as u64,
            throughput_bps: None,
            measured_at: Instant::now(),
        })
        .collect();
    let picked = shortlist(&pins);
    assert_eq!(picked.len(), MEASURE_SHORTLIST);
    assert_eq!(picked[0].ip.to_string(), "140.82.112.1");
}

#[tokio::test]
async fn fixed_dns_pins_the_candidate_and_leaves_the_port_to_the_connector() {
    // 这条约定写错了会连到 :0：端口必须由 reqwest 的 connector 按 URL 补齐
    let dns = FixedDns("140.82.112.3".parse().unwrap());
    let name: Name = "github.com".parse().unwrap();
    let addrs = dns.resolve(name).await.expect("固定解析不会失败");
    let resolved: Vec<_> = addrs.collect();
    assert_eq!(resolved.len(), 1, "只应返回被钉住的那一个地址");
    assert_eq!(resolved[0].ip().to_string(), "140.82.112.3");
    assert_eq!(resolved[0].port(), 0, "端口交给 connector 补齐");
}

#[tokio::test]
async fn host_lock_survives_a_poisoned_registry() {
    let router = router(GithubIpRouting::Always);
    // 另起线程持锁后 panic，让注册表中毒：一次 panic 不该让选路永久卡死。
    // 这会往 stderr 打一行 panic 输出，属预期噪音。
    let shared = Arc::clone(&router);
    let _ = std::thread::spawn(move || {
        let _guard = shared.refreshing.lock().expect("首次加锁不会中毒");
        panic!("刻意让刷新注册表中毒");
    })
    .join();

    let lock = router.host_lock("github.com");
    let _guard = lock.lock().await;
    // 中毒后仍应是同一把锁，否则单飞会退化成每次新建锁
    assert!(Arc::ptr_eq(&lock, &router.host_lock("github.com")));
}

#[tokio::test(start_paused = true)]
async fn waiter_reuses_a_pin_written_while_it_waited_for_the_lock() {
    // 单飞的第二种命中路径：等锁期间别人已经写好 pin，醒来后不该再测一次
    let probe = FakeProbe::new(vec!["140.82.112.3"], vec![("140.82.112.3", Some(40))]);
    let router = IpRouter::with_probe(
        GithubIpRouting::Always,
        Arc::clone(&probe) as Arc<dyn RouteProbe>,
    );

    // 占住该域名的刷新锁，模拟"另一个调用者正在刷新"
    let lock = router.host_lock("github.com");
    let guard = lock.lock().await;

    let waiter = {
        let router = Arc::clone(&router);
        tokio::spawn(async move { router.ensure_fresh("github.com").await })
    };
    tokio::time::sleep(Duration::from_millis(1)).await;
    router.pins.write().await.insert(
        "github.com".into(),
        Pin {
            ip: "140.82.112.3".parse().unwrap(),
            source: IpSource::Seed,
            connect_ms: 20,
            first_byte_ms: 40,
            throughput_bps: None,
            measured_at: Instant::now(),
        },
    );
    drop(guard);

    let got = waiter.await.unwrap().expect("应复用等锁期间写入的 pin");
    assert_eq!(got.ip.to_string(), "140.82.112.3");
    assert_eq!(
        probe
            .measure_calls
            .load(std::sync::atomic::Ordering::Relaxed),
        0,
        "已有新鲜 pin 时不应再实测"
    );
}

#[tokio::test(start_paused = true)]
async fn measure_returns_none_for_an_unreachable_candidate() {
    // 候选 IP 连不上时必须干净地返回 None（由调用方决定保旧还是回退），
    // 不能 panic、也不能伪造一个 Pin 把坏 IP 钉住。
    // 用 240.0.0.0（保留地址，必不通）而不是 127.0.0.1，避免依赖"本机没监听 443"。
    let unreachable: IpAddr = "240.0.0.1".parse().unwrap();
    assert!(
        measure("github.com", unreachable, IpSource::Seed)
            .await
            .is_none(),
        "不可达候选必须返回 None"
    );
}

/// 面板「重测选路」：已选路时换一个新 IP，且不改变模式。
#[tokio::test(start_paused = true)]
async fn refresh_remeasures_an_engaged_pin() {
    let probe = FakeProbe::new(
        vec!["140.82.112.3", "140.82.113.3"],
        vec![("140.82.112.3", Some(20)), ("140.82.113.3", Some(80))],
    );
    let router = IpRouter::with_probe(GithubIpRouting::Auto, probe.clone());
    router.engage();
    let first = router.ensure_fresh("github.com").await.unwrap();
    assert_eq!(first.ip.to_string(), "140.82.112.3");
    assert_eq!(router.status().await.pins.len(), 1);

    let refreshed = router.refresh("github.com").await.unwrap();
    assert_eq!(refreshed.ip.to_string(), "140.82.112.3");
    assert!(router.is_engaged(), "refresh must not change the mode");
    assert_eq!(
        router.status().await.pins.len(),
        1,
        "refresh replaces the pin instead of accumulating"
    );
}

/// 未启用时点重测不能顺手把 auto 打开（那是请求失败的副作用，不是用户意图）。
#[tokio::test]
async fn refresh_never_engages_an_idle_router() {
    let probe = FakeProbe::new(vec!["140.82.112.3"], vec![("140.82.112.3", Some(20))]);
    let router = IpRouter::with_probe(GithubIpRouting::Auto, probe.clone());
    assert!(router.refresh("github.com").await.is_none());
    assert!(!router.is_engaged());
    assert!(router.status().await.pins.is_empty());
}

/// off 模式即使被要求重测也不做任何测量。
#[tokio::test]
async fn refresh_is_a_no_op_when_routing_is_off() {
    let probe = FakeProbe::new(vec!["140.82.112.3"], vec![("140.82.112.3", Some(20))]);
    let router = IpRouter::with_probe(GithubIpRouting::Off, probe.clone());
    assert!(router.refresh("github.com").await.is_none());
    assert!(router.status().await.pins.is_empty());
}

/// 预热必须覆盖全部白名单域名，且不能顺手打开 `auto`：
/// 面板「预选但未使用」正是靠这个区分。
#[tokio::test]
async fn warm_all_pins_every_whitelisted_host_without_engaging() {
    let probe = FakeProbe::new(vec!["140.82.112.3"], vec![("140.82.112.3", Some(20))]);
    let router = IpRouter::with_probe(GithubIpRouting::Auto, probe);
    assert!(!router.is_engaged());

    router.warm_all().await;

    let status = router.status().await;
    assert_eq!(
        status.pins.len(),
        crate::gateway::github::GITHUB_WHITELIST_HOSTS.len(),
        "every whitelisted host must be prewarmed"
    );
    assert!(
        !router.is_engaged(),
        "prewarming only prepares addresses; it must not enable routing"
    );
    assert!(
        router.pin("github.com").await.is_none(),
        "pins are unused while routing is idle"
    );
}

/// 已新鲜的 pin 不能因为再来一次预热就重测：启动与 engage 都会调用它。
#[tokio::test]
async fn warm_all_reuses_fresh_pins() {
    let probe = FakeProbe::new(vec!["140.82.112.3"], vec![("140.82.112.3", Some(20))]);
    let router = IpRouter::with_probe(GithubIpRouting::Always, probe.clone());
    router.warm_all().await;
    let first = probe
        .measure_calls
        .load(std::sync::atomic::Ordering::Relaxed);
    router.warm_all().await;
    assert_eq!(
        probe
            .measure_calls
            .load(std::sync::atomic::Ordering::Relaxed),
        first,
        "a second prewarm must not re-measure fresh pins"
    );
}

/// 真机 2026-12-18：请求层发现 pin 连不上后会 `invalidate` 再重测，但重测很可能
/// 又挑回同一个 IP（它只是那一瞬超时，其余候选更慢），于是"换 IP 重试"退化成
/// 原地重打同一个地址，用户看到「已重试，未能换到其他 IP」后继续 502。
/// 换点必须真的换到另一个能测通的 IP。
#[tokio::test(start_paused = true)]
async fn reroute_avoids_the_ip_that_just_failed() {
    let probe = FakeProbe::new(
        vec!["20.200.245.247", "20.207.73.82"],
        vec![("20.200.245.247", Some(40)), ("20.207.73.82", Some(300))],
    );
    let router = IpRouter::with_probe(GithubIpRouting::Always, probe);
    let first = router.ensure_fresh("github.com").await.expect("first pin");
    assert_eq!(first.ip.to_string(), "20.200.245.247");

    // 该 IP 此后连不上：请求层 invalidate，并要求换一个不同的地址
    router.invalidate("github.com").await;
    let avoid = Some(first.ip);
    let second = router
        .ensure_fresh_avoiding("github.com", avoid)
        .await
        .expect("the second candidate is still usable");
    assert_eq!(
        second.ip.to_string(),
        "20.207.73.82",
        "reroute must not hand back the address that just failed"
    );
}

/// 只有那个 IP 能测通时不能为了"不重复"而交白卷：宁可再用它，
/// 也不能把域名丢回系统 DNS——那才是 502 的来源。
#[tokio::test(start_paused = true)]
async fn avoid_falls_back_when_no_other_candidate_works() {
    let probe = FakeProbe::new(
        vec!["20.200.245.247", "20.207.73.82"],
        vec![("20.200.245.247", Some(40)), ("20.207.73.82", None)],
    );
    let router = IpRouter::with_probe(GithubIpRouting::Always, probe);
    let pin = router
        .ensure_fresh_avoiding("github.com", Some("20.200.245.247".parse().unwrap()))
        .await
        .expect("the only measurable candidate must still be used");
    assert_eq!(pin.ip.to_string(), "20.200.245.247");
}

/// 真机 2026-12-18：某解析商给出过一个秒回 400 的地址，旧逻辑只看"连上了、
/// 首包来了"，把它钉成可用 IP，页面直接 502。状态码必须参与判定。
#[test]
fn status_gate_rejects_wrong_site_and_allows_static_host_root() {
    // github.com / codeload 的根路径必然 2xx/3xx
    assert!(status_is_usable("github.com", 200));
    assert!(status_is_usable("github.com", 301));
    assert!(status_is_usable("github.com", 304));
    assert!(!status_is_usable("github.com", 400));
    assert!(!status_is_usable("github.com", 403));
    assert!(!status_is_usable("github.com", 404));
    assert!(!status_is_usable("github.com", 502));
    assert!(!status_is_usable("codeload.github.com", 400));

    // 静态资源域名对根路径本来就会回 400/403/404，只挡 5xx
    assert!(status_is_usable("raw.githubusercontent.com", 400));
    assert!(status_is_usable("objects.githubusercontent.com", 404));
    assert!(!status_is_usable(
        "release-assets.githubusercontent.com",
        503
    ));
}

/// 真机 2026-12-18：`140.82.x` 整段被墙、而 DoH 与系统 DNS 都只给出这一段里的地址，
/// 同时 Azure 边缘（`20.200.245.247` / `20.207.73.82`）是通的。候选池必须自带
/// 这些"解析不到但可用"的地址，否则选路永远选不出东西。
#[test]
fn github_seeds_cover_more_than_one_network() {
    let seeds = seed_ips("github.com");
    let text: Vec<String> = seeds.iter().map(|ip| ip.to_string()).collect();
    assert!(
        text.iter().any(|ip| ip.starts_with("140.82.")),
        "the Fastly-ish 140.82.x edges should stay in the pool"
    );
    let outside = text.iter().filter(|ip| !ip.starts_with("140.82.")).count();
    assert!(
        outside >= 8,
        "github.com seeds must also cover other edges, got {outside}"
    );
}
