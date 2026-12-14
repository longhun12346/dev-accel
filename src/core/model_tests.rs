use super::*;

fn ok_outcome(cap: Capability, latency_ms: u64, bps: Option<u64>) -> ProbeOutcome {
    ProbeOutcome {
        node_id: "n1".into(),
        capability: cap,
        ok: true,
        latency_ms,
        throughput_bps: bps,
        status_code: Some(200),
        reason: None,
        detail: None,
    }
}

#[test]
fn test_compute_score_latency_only_and_floor() {
    // 极慢的节点分数仍必须为正（下限 0.1），避免除零或负分
    let slow = NodeHealth::compute_score(Capability::GitClone, 60_000, None, 0);
    assert!(slow > 0.0);
    assert_eq!(
        NodeHealth::compute_score(Capability::GitClone, 1_000_000, None, 0),
        0.1,
        "extremely slow node must hit the 0.1 floor"
    );

    // 非下载能力即使给了吞吐也不加分
    let meta = NodeHealth::compute_score(Capability::GitClone, 100, Some(10_000_000), 0);
    let meta_no_bps = NodeHealth::compute_score(Capability::GitClone, 100, None, 0);
    assert!((meta - meta_no_bps).abs() < 1e-6);
}

#[test]
fn test_compute_score_throughput_cap_and_bias() {
    // github-release 吞吐加分上限 200 分
    let huge = NodeHealth::compute_score(Capability::GithubRelease, 100, Some(1_000_000_000), 0);
    let latency_part = 10_000.0 / 100.0;
    assert!((huge - (latency_part + 200.0)).abs() < 1e-6, "got {huge}");

    // priority_bias 直接线性加成
    let biased = NodeHealth::compute_score(Capability::GithubRelease, 100, None, 50);
    let plain = NodeHealth::compute_score(Capability::GithubRelease, 100, None, 0);
    assert!((biased - plain - 50.0).abs() < 1e-6);
}

#[test]
fn test_failure_cooldown_exponential_backoff_and_cap() {
    let now = Instant::now();
    let mut h = NodeHealth::default();

    // 普通失败：30s 起，backoff_mult = 2^(min(failures-1, 4))
    // 序列：30, 60, 120, 240, 480 后因 min(...,4) 而停止增长（稳定在 480s）
    let expected = [30u64, 60, 120, 240, 480, 480, 480, 480, 480];
    for (i, want) in expected.iter().enumerate() {
        h.record_failure(Some(500), Some("boom".into()), now);
        let secs = h
            .cooldown_until
            .expect("cooldown set")
            .duration_since(now)
            .as_secs();
        assert_eq!(
            secs,
            *want,
            "failure #{} expected {}s, got {}s",
            i + 1,
            want,
            secs
        );
        assert_eq!(h.consecutive_failures as usize, i + 1);
        assert!(!h.last_ok);
        assert_eq!(h.score, 0.0);
    }
}

#[test]
fn test_failure_429_uses_longer_base_and_hard_cap() {
    let now = Instant::now();
    let mut h = NodeHealth::default();
    h.record_failure(Some(429), Some("rate-limited".into()), now);
    assert_eq!(
        h.cooldown_until.unwrap().duration_since(now).as_secs(),
        120,
        "429 should start at 120s"
    );

    // 连续失败必须被 1800s 硬上限约束
    for _ in 0..10 {
        h.record_failure(Some(429), None, now);
    }
    assert_eq!(
        h.cooldown_until.unwrap().duration_since(now).as_secs(),
        1800
    );
}

#[test]
fn test_record_probe_success_resets_failures_and_cooldown() {
    let now = Instant::now();
    let mut h = NodeHealth::default();
    h.record_failure(Some(500), Some("boom".into()), now);
    assert_eq!(h.consecutive_failures, 1);
    assert!(h.cooldown_until.is_some());

    h.record_probe(
        &ok_outcome(Capability::GithubRelease, 120, Some(512_000)),
        0,
        now,
    );
    assert!(h.last_ok);
    assert_eq!(h.consecutive_failures, 0);
    assert!(h.cooldown_until.is_none());
    assert!(h.score > 0.0);
    assert_eq!(h.throughput_bps, Some(512_000));
    assert!(h.last_reason.is_none());
}

#[test]
fn test_is_in_cooldown_boundary() {
    let now = Instant::now();
    let h = NodeHealth {
        cooldown_until: Some(now + Duration::from_secs(10)),
        ..Default::default()
    };
    assert!(h.is_in_cooldown(now));
    assert!(h.is_in_cooldown(now + Duration::from_secs(9)));
    // 到期后不再处于冷却
    assert!(!h.is_in_cooldown(now + Duration::from_secs(10)));
    assert!(!h.is_in_cooldown(now + Duration::from_secs(11)));
}
