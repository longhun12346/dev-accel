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
        detail: None,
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
                detail: None,
            },
            ProbeOutcome {
                node_id: "DIRECT".into(),
                capability: Capability::GithubRaw,
                ok: false,
                latency_ms: 80,
                throughput_bps: None,
                status_code: Some(429),
                reason: Some("rate-limited-429".into()),
                detail: None,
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
                    detail: None,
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

#[tokio::test]
async fn capability_probe_updates_health_and_hot_reload_removes_old_candidates() {
    if crate::test_support::process::isolated(concat!(
        module_path!(),
        "::capability_probe_updates_health_and_hot_reload_removes_old_candidates"
    )) {
        return;
    }
    use crate::test_support::http::{body, fixture};
    use bytes::Bytes;
    use hyper::Response;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    let endpoint = fixture(move |_| {
        seen.fetch_add(1, Ordering::SeqCst);
        Response::new(body(Bytes::from_static(b"Hello World!\n")))
    })
    .await;
    let mut good = MirrorNode::new("good", &endpoint.url, "local", [Capability::GithubRaw]);
    good.priority_bias = 10;
    let other = MirrorNode::new("other", &endpoint.url, "local", [Capability::GitClone]);
    let scheduler = Scheduler::new(
        vec![good.clone(), other],
        Prober::new(Duration::from_secs(2)).unwrap(),
    );
    assert!(scheduler
        .select_candidates(Capability::GithubRaw, 1)
        .await
        .is_empty());
    // Zero concurrency is normalized to one rather than stalling the stream.
    let outcomes = scheduler.probe_capability(Capability::GithubRaw, 0).await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].node_id, "good");
    assert!(outcomes[0].ok);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let candidates = scheduler.select_candidates(Capability::GithubRaw, 1).await;
    assert_eq!(candidates[0].node.id, "good");
    assert!(candidates[0].health.score > 0.0);
    let snapshot = scheduler.status_snapshot().await;
    let raw = snapshot
        .iter()
        .find(|view| view.capability == "github-raw")
        .unwrap();
    assert_eq!(raw.nodes.len(), 1);
    assert!(raw.nodes[0].ok);
    assert_eq!(raw.nodes[0].id, "good");

    scheduler
        .report_failure("good", Capability::GithubRaw, Some(429), "rate-limited")
        .await;
    let snapshot = scheduler.status_snapshot().await;
    let raw = snapshot
        .iter()
        .find(|view| view.capability == "github-raw")
        .unwrap();
    assert!(!raw.nodes[0].ok);
    assert!(raw.nodes[0].in_cooldown);
    assert_eq!(raw.nodes[0].reason.as_deref(), Some("rate-limited"));

    good.id = "replacement".into();
    scheduler.replace_nodes(vec![good]).await;
    assert!(scheduler
        .select_candidates(Capability::GithubRaw, 1)
        .await
        .is_empty());
    let outcomes = scheduler.probe_capability(Capability::GithubRaw, 2).await;
    assert!(outcomes[0].ok);
    assert_eq!(outcomes[0].node_id, "replacement");
    let snapshot = scheduler.status_snapshot().await;
    let raw = snapshot
        .iter()
        .find(|view| view.capability == "github-raw")
        .unwrap();
    assert_eq!(raw.nodes.len(), 1);
    assert_eq!(raw.nodes[0].id, "replacement");
    assert_eq!(hits.load(Ordering::SeqCst), 2);
    scheduler.replace_nodes(vec![]).await;
    assert!(scheduler
        .probe_capability(Capability::GithubRaw, 0)
        .await
        .is_empty());
    assert!(scheduler
        .select_candidates(Capability::GithubRaw, 1)
        .await
        .is_empty());
}

#[tokio::test]
async fn direct_latency_disappears_when_the_raw_probe_fails_or_is_invalidated() {
    let scheduler = Scheduler::new(vec![], Prober::new(Duration::from_secs(1)).unwrap());
    assert_eq!(scheduler.direct_github_ms().await, None);
    let mut probe = ProbeOutcome {
        node_id: "DIRECT".into(),
        capability: Capability::GithubRaw,
        ok: true,
        latency_ms: 123,
        throughput_bps: None,
        status_code: Some(200),
        reason: None,
        detail: None,
    };
    scheduler.record_direct_probes([probe.clone()]).await;
    assert_eq!(scheduler.direct_github_ms().await, Some(123));
    probe.ok = false;
    probe.reason = Some("timeout".into());
    scheduler.record_direct_probes([probe]).await;
    assert_eq!(scheduler.direct_github_ms().await, None);
    scheduler
        .mark_direct_unavailable(Capability::GithubRaw)
        .await;
    assert_eq!(scheduler.direct_github_ms().await, None);
}
