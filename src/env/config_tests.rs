use super::*;
use crate::test_support::{
    http::{body, fixture, tls_fixture},
    process,
};
use bytes::Bytes;
use hyper::Response;

#[test]
fn remote_list_rejects_local_and_plain_http_nodes() {
    let cap = crate::core::model::Capability::GithubRaw;
    let local = MirrorNode::new("local", "http://127.0.0.1:8080", "g", [cap]);
    assert!(validate_remote_mirror_list(&[local]).is_err());

    let plain = MirrorNode::new("plain", "http://mirror.example.com/", "g", [cap]);
    assert!(validate_remote_mirror_list(&[plain]).is_err());

    let good = MirrorNode::new("good", "https://mirror.example.com/", "g", [cap]);
    assert!(validate_remote_mirror_list(&[good]).is_ok());
}

#[test]
fn local_mirror_config_may_be_private_but_remote_may_not() {
    let cap = crate::core::model::Capability::GithubRaw;
    let local = MirrorNode::new("local", "http://127.0.0.1:8080", "g", [cap]);
    // 用户本地显式配置：允许自建/内网镜像
    assert!(validate_mirror_node(&local, false).is_ok());
    // 远程清单：拒绝
    assert!(validate_mirror_node(&local, true).is_err());
}

#[test]
fn corrupt_config_is_moved_aside_instead_of_overwritten() {
    let path = std::env::temp_dir().join(format!("dev_accel_bad_cfg_{}.json", std::process::id()));
    std::fs::write(&path, "{ not json").unwrap();
    let cfg = UserConfig::load_or_default(&path);
    assert!(!cfg.github_accel);
    assert!(!path.exists(), "corrupt config must be renamed away");
    let backups: Vec<_> = std::fs::read_dir(std::env::temp_dir())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name().to_string_lossy().starts_with(&format!(
                "dev_accel_bad_cfg_{}.json.corrupt-",
                std::process::id()
            ))
        })
        .collect();
    assert_eq!(backups.len(), 1, "exactly one backup should be written");
    let _ = std::fs::remove_file(backups[0].path());
}

#[test]
fn test_user_config_roundtrip() {
    let tmp = std::env::temp_dir().join(format!("dev_accel_cfg_{}.json", std::process::id()));
    let mut cfg = UserConfig {
        github_accel: true,
        git_accel: true,
        enabled_ecosystems: HashSet::new(),
        public_git_repositories: HashSet::new(),
        remote_mirrors_url: Some("https://example.com/mirrors.json".into()),
        github_ip_routing: crate::env::config::GithubIpRouting::Always,
    };
    cfg.enabled_ecosystems.insert("npm".into());
    cfg.save_to(&tmp).unwrap();

    let loaded = UserConfig::load_or_default(&tmp);
    assert!(loaded.github_accel);
    assert!(loaded.git_accel);
    assert!(loaded.enabled_ecosystems.contains("npm"));

    let _ = std::fs::remove_file(&tmp);
}

#[test]
fn test_merge_node_layers_priority_and_dedup() {
    use crate::core::model::Capability;
    let custom = vec![MirrorNode::new(
        "n1",
        "https://custom-n1/",
        "custom",
        [Capability::GithubRelease],
    )];
    let cached = vec![
        MirrorNode::new(
            "n1",
            "https://cached-n1/",
            "cached",
            [Capability::GithubRelease],
        ),
        MirrorNode::new("n2", "https://cached-n2/", "cached", [Capability::GitClone]),
    ];
    let builtins = vec![
        MirrorNode::new(
            "n2",
            "https://builtin-n2/",
            "builtin",
            [Capability::GitClone],
        ),
        MirrorNode::new(
            "n3",
            "https://builtin-n3/",
            "builtin",
            [Capability::DockerRegistry],
        ),
    ];

    let merged = merge_node_layers(custom, cached, builtins);
    assert_eq!(merged.len(), 3);
    assert_eq!(merged[0].id, "n1");
    assert_eq!(merged[0].base_url, "https://custom-n1/");
    assert_eq!(merged[1].id, "n2");
    assert_eq!(merged[1].base_url, "https://cached-n2/");
    assert_eq!(merged[2].id, "n3");
    assert_eq!(merged[2].base_url, "https://builtin-n3/");
}

#[tokio::test]
async fn remote_list_fetch_limits_validation_and_failure_preserve_the_previous_cache() {
    if process::isolated(concat!(
        module_path!(),
        "::remote_list_fetch_limits_validation_and_failure_preserve_the_previous_cache"
    )) {
        return;
    }
    let cap = crate::core::model::Capability::GithubRaw;
    let valid = vec![MirrorNode::new(
        "new",
        "https://mirror.example/",
        "g",
        [cap],
    )];
    let old = serde_json::to_vec(&vec![MirrorNode::new(
        "old",
        "https://old.example/",
        "g",
        [cap],
    )])
    .unwrap();
    let oversized_nodes: Vec<_> = (0..65)
        .map(|i| {
            MirrorNode::new(
                format!("n{i}"),
                format!("https://n{i}.example/"),
                "g",
                [cap],
            )
        })
        .collect();
    for (payload, allowed) in [
        (serde_json::to_vec(&valid).unwrap(), true),
        (b"{invalid".to_vec(), false),
        (vec![b'x'; MAX_REMOTE_MIRRORS_BYTES + 1], false),
        (serde_json::to_vec(&oversized_nodes).unwrap(), false),
        (
            serde_json::to_vec(&vec![valid[0].clone(), valid[0].clone()]).unwrap(),
            false,
        ),
        (
            serde_json::to_vec(&vec![MirrorNode::new(
                "bad",
                "https://127.0.0.1/",
                "g",
                [cap],
            )])
            .unwrap(),
            false,
        ),
    ] {
        std::fs::write(default_remote_cache_path(), &old).unwrap();
        let (source, client) = tls_fixture("raw.githubusercontent.com", move |_| {
            Response::new(body(Bytes::from(payload.clone())))
        })
        .await;
        let transport = crate::core::network::ForwardingClient::for_tests(client);
        let result =
            fetch_remote_mirrors_with_client(&format!("{}/list", source.url), &[], &transport)
                .await;
        assert_eq!(result.is_ok(), allowed);
        if !allowed {
            assert_eq!(std::fs::read(default_remote_cache_path()).unwrap(), old);
        }
    }
}

#[tokio::test]
async fn remote_list_bootstrap_uses_a_valid_fallback_after_origin_http_failure() {
    if process::isolated(concat!(
        module_path!(),
        "::remote_list_bootstrap_uses_a_valid_fallback_after_origin_http_failure"
    )) {
        return;
    }
    let cap = crate::core::model::Capability::GithubRaw;
    let nodes = vec![MirrorNode::new(
        "fallback",
        "https://mirror.example/",
        "g",
        [cap],
    )];
    let bytes = Bytes::from(serde_json::to_vec(&nodes).unwrap());
    let fallback = fixture(move |_| Response::new(body(bytes.clone()))).await;
    let (source, client) = tls_fixture("raw.githubusercontent.com", |_| {
        Response::builder()
            .status(503)
            .body(body(Bytes::new()))
            .unwrap()
    })
    .await;
    let transport = crate::core::network::ForwardingClient::for_tests(client);
    let result = fetch_remote_mirrors_with_client(
        &format!("{}/list", source.url),
        std::slice::from_ref(&fallback.url),
        &transport,
    )
    .await
    .unwrap();
    assert_eq!(result[0].id, "fallback");
}

#[test]
fn remote_node_shape_bounds_and_duplicate_urls_are_rejected() {
    let cap = crate::core::model::Capability::GithubRaw;
    for node in [
        MirrorNode::new("", "https://mirror.example", "g", [cap]),
        MirrorNode::new("n".repeat(65), "https://mirror.example", "g", [cap]),
        MirrorNode::new("bad!", "https://mirror.example", "g", [cap]),
        MirrorNode::new("n", "https://mirror.example", "g".repeat(65), [cap]),
        MirrorNode::new("n", "https://mirror.example", "g", []),
        MirrorNode::new("n", "https://mirror.example/?query=1", "g", [cap]),
        MirrorNode::new("n", "not a URL", "g", [cap]),
    ] {
        assert!(validate_remote_mirror_list(&[node]).is_err());
    }
    assert!(validate_remote_mirror_list(&[]).is_err());
    assert!(validate_remote_mirror_list(&[
        MirrorNode::new("one", "https://mirror.example/", "g", [cap]),
        MirrorNode::new("two", "https://mirror.example", "g", [cap]),
    ])
    .is_err());
}
