use crate::core::model::{Capability, MirrorNode};

/// 基于实测筛选出的内置兜底候选池（支持后续远程清单刷新与合并去重）
pub fn default_nodes() -> Vec<MirrorNode> {
    use Capability::*;

    vec![
        // === GitHub 加速源 ===
        MirrorNode::new(
            "gh-proxy.com",
            "https://gh-proxy.com/",
            "gh-proxy",
            [GithubRelease, GithubRaw, GitClone],
        ),
        MirrorNode::new(
            "edgeone.gh-proxy.com",
            "https://edgeone.gh-proxy.com/",
            "gh-proxy",
            [GithubRelease, GithubRaw, GitClone],
        ),
        MirrorNode::new(
            "cdn.gh-proxy.com",
            "https://cdn.gh-proxy.com/",
            "gh-proxy",
            [GithubRelease, GithubRaw],
        ),
        MirrorNode::new(
            "hk.gh-proxy.com",
            "https://hk.gh-proxy.com/",
            "gh-proxy",
            [GithubRelease, GithubRaw],
        ),
        MirrorNode::new(
            "gh.dpik.top",
            "https://gh.dpik.top/",
            "dpik",
            [GithubRelease, GithubRaw, GitClone],
        ),
        MirrorNode::new(
            "ghfile.geekertao.top",
            "https://ghfile.geekertao.top/",
            "geekertao",
            [GithubRelease, GithubRaw, GitClone],
        ),
        MirrorNode::new(
            "gh.chjina.com",
            "https://gh.chjina.com/",
            "chjina",
            [GithubRelease, GithubRaw, GitClone],
        ),
        MirrorNode::new(
            "ghfast.top",
            "https://ghfast.top/",
            "ghfast",
            [GithubRelease, GithubRaw, GitClone],
        ),
        MirrorNode::new(
            "gh.catmak.name",
            "https://gh.catmak.name/",
            "catmak",
            [GithubRelease, GithubRaw, GitClone],
        ),
        MirrorNode::new(
            "gh.nxnow.top",
            "https://gh.nxnow.top/",
            "nxnow",
            [GithubRelease, GithubRaw],
        ),
        // === Docker Registry v2 公共镜像源 ===
        MirrorNode::new(
            "docker.1ms.run",
            "https://docker.1ms.run",
            "1ms",
            [DockerRegistry],
        ),
        MirrorNode::new(
            "docker.1panel.live",
            "https://docker.1panel.live",
            "1panel",
            [DockerRegistry],
        ),
        MirrorNode::new(
            "hub.1panel.dev",
            "https://hub.1panel.dev",
            "1panel",
            [DockerRegistry],
        ),
        MirrorNode::new(
            "docker.m.daocloud.io",
            "https://docker.m.daocloud.io",
            "daocloud",
            [DockerRegistry],
        ),
        MirrorNode::new(
            "docker.xuanyuan.me",
            "https://docker.xuanyuan.me",
            "xuanyuan",
            [DockerRegistry],
        ),
        MirrorNode::new(
            "dockerproxy.net",
            "https://dockerproxy.net",
            "dockerproxy",
            [DockerRegistry],
        ),
    ]
}
