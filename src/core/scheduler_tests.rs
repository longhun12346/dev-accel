use super::*;
use std::time::Duration;

#[tokio::test]
async fn direct_preference_uses_its_own_probe_and_release_bandwidth() {
    let scheduler = Scheduler::new(vec![], Prober::new(Duration::from_secs(1)).unwrap());
    let raw = ProbeOutcome {
        node_id: "DIRECT".into(),
        capability: Capability::GithubRaw,
        ok: true,
        latency_ms: 100,
        throughput_bps: None,
        status_code: Some(200),
        reason: None,
    };
    let mut release = ProbeOutcome {
        capability: Capability::GithubRelease,
        throughput_bps: Some(1024),
        ..raw.clone()
    };
    scheduler.record_direct_probes([raw, release.clone()]).await;
    assert!(
        scheduler
            .should_prefer_direct_github(Capability::GithubRaw)
            .await
    );
    assert!(
        !scheduler
            .should_prefer_direct_github(Capability::GitClone)
            .await
    );
    assert!(
        !scheduler
            .should_prefer_direct_github(Capability::GithubRelease)
            .await
    );
    release.throughput_bps = Some(DIRECT_RELEASE_MIN_BPS);
    scheduler.record_direct_probes([release]).await;
    assert!(
        scheduler
            .should_prefer_direct_github(Capability::GithubRelease)
            .await
    );
    scheduler
        .mark_direct_unavailable(Capability::GithubRelease)
        .await;
    assert!(
        !scheduler
            .should_prefer_direct_github(Capability::GithubRelease)
            .await
    );
    assert!(
        scheduler
            .should_prefer_direct_github(Capability::GithubRaw)
            .await
    );
}

#[tokio::test]
async fn status_snapshot_includes_direct_probe_results() {
    let scheduler = Scheduler::new(vec![], Prober::new(Duration::from_secs(1)).unwrap());
    scheduler
        .record_direct_probes([
            ProbeOutcome {
                node_id: "DIRECT".into(),
                capability: Capability::GithubRelease,
                ok: true,
                latency_ms: 120,
                throughput_bps: Some(DIRECT_RELEASE_MIN_BPS),
                status_code: Some(206),
                reason: None,
            },
            ProbeOutcome {
                node_id: "DIRECT".into(),
                capability: Capability::GithubRaw,
                ok: false,
                latency_ms: 80,
                throughput_bps: None,
                status_code: Some(429),
                reason: Some("rate-limited-429".into()),
            },
        ])
        .await;

    let snapshot = scheduler.status_snapshot().await;
    let release = snapshot
        .iter()
        .find(|view| view.capability == "github-release")
        .unwrap();
    let direct = release.direct.as_ref().unwrap();
    assert!(direct.ok);
    assert!(direct.preferred);
    assert_eq!(direct.latency_ms, 120);
    assert_eq!(direct.throughput_bps, Some(DIRECT_RELEASE_MIN_BPS));
    assert_eq!(direct.status_code, Some(206));

    let raw = snapshot
        .iter()
        .find(|view| view.capability == "github-raw")
        .unwrap();
    let direct = raw.direct.as_ref().unwrap();
    assert!(!direct.ok);
    assert!(!direct.preferred);
    assert_eq!(direct.reason.as_deref(), Some("rate-limited-429"));

    let docker = snapshot
        .iter()
        .find(|view| view.capability == "docker-registry")
        .unwrap();
    assert!(docker.direct.is_none());
}

#[tokio::test]
async fn test_group_diversity_and_cooldown() {
    let nodes = vec![
        MirrorNode::new(
            "gh-1",
            "https://a.example/",
            "grp-a",
            [Capability::GitClone],
        ),
        MirrorNode::new(
            "gh-2",
            "https://b.example/",
            "grp-a",
            [Capability::GitClone],
        ),
        MirrorNode::new(
            "gh-3",
            "https://c.example/",
            "grp-b",
            [Capability::GitClone],
        ),
    ];
    let prober = Prober::new(Duration::from_secs(3)).unwrap();
    let sched = Scheduler::new(nodes, prober);

    let now = Instant::now();
    {
        let mut h = sched.health.write().await;
        for (id, lat) in [("gh-1", 100), ("gh-2", 120), ("gh-3", 200)] {
            let mut nh = NodeHealth::default();
            nh.record_probe(
                &ProbeOutcome {
                    node_id: id.into(),
                    capability: Capability::GitClone,
                    ok: true,
                    latency_ms: lat,
                    throughput_bps: None,
                    status_code: Some(200),
                    reason: None,
                },
                0,
                now,
            );
            h.insert((id.into(), Capability::GitClone), nh);
        }
    }

    // 前 2 名应当分散为 grp-a (gh-1) 与 grp-b (gh-3)，而不是两个 grp-a
    let top2 = sched.select_candidates(Capability::GitClone, 2).await;
    assert_eq!(top2.len(), 2);
    assert_eq!(top2[0].node.id, "gh-1");
    assert_eq!(top2[1].node.id, "gh-3");

    // 触发 gh-1 失败冷却后，应自动补位 gh-3 与 gh-2
    sched
        .report_failure("gh-1", Capability::GitClone, Some(429), "rate-limited")
        .await;
    let after = sched.select_candidates(Capability::GitClone, 2).await;
    assert_eq!(after.len(), 2);
    assert_eq!(after[0].node.id, "gh-2");
    assert_eq!(after[1].node.id, "gh-3");
}
