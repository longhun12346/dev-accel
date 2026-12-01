use futures_util::stream::{self, StreamExt};
use reqwest::Client;
use serde::Serialize;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct EcosystemMirrorDef {
    pub name: &'static str,
    pub mirror_url: &'static str,
    pub probe_url: &'static str,
    pub apply_cmd: &'static str,
}

#[derive(Debug, Clone)]
pub struct EcosystemDef {
    pub id: &'static str,
    pub title: &'static str,
    pub note: &'static str,
    pub apply_label: &'static str,
    pub supports_toggle: bool,
    pub mirrors: &'static [EcosystemMirrorDef],
}

#[derive(Debug, Clone, Serialize)]
pub struct EcosystemMirrorResult {
    pub name: String,
    pub mirror_url: String,
    pub ok: bool,
    pub latency_ms: u64,
    pub apply_cmd: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct EcosystemStatus {
    pub id: String,
    pub title: String,
    pub note: String,
    pub apply_label: String,
    pub supports_toggle: bool,
    pub best: Option<EcosystemMirrorResult>,
    pub mirrors: Vec<EcosystemMirrorResult>,
}

pub const ECOSYSTEMS: &[EcosystemDef] = &[
    EcosystemDef {
        id: "npm",
        title: "npm / pnpm",
        note: "调用 npm config set 写入 .npmrc（所有终端立即全局生效）",
        apply_label: "复制换源命令",
        supports_toggle: true,
        mirrors: &[
            EcosystemMirrorDef {
                name: "腾讯云",
                mirror_url: "https://mirrors.cloud.tencent.com/npm/",
                probe_url: "https://mirrors.cloud.tencent.com/npm/lodash/latest",
                apply_cmd: "npm config set registry https://mirrors.cloud.tencent.com/npm/",
            },
            EcosystemMirrorDef {
                name: "npmmirror",
                mirror_url: "https://registry.npmmirror.com/",
                probe_url: "https://registry.npmmirror.com/lodash/latest",
                apply_cmd: "npm config set registry https://registry.npmmirror.com/",
            },
            EcosystemMirrorDef {
                name: "华为云",
                mirror_url: "https://repo.huaweicloud.com/repository/npm/",
                probe_url: "https://repo.huaweicloud.com/repository/npm/lodash/latest",
                apply_cmd: "npm config set registry https://repo.huaweicloud.com/repository/npm/",
            },
        ],
    },
    EcosystemDef {
        id: "pypi",
        title: "PyPI (pip / uv)",
        note: "pip 立即生效；uv 通过 UV_DEFAULT_INDEX 环境变量（新开终端生效）",
        apply_label: "复制换源命令",
        supports_toggle: true,
        mirrors: &[
            EcosystemMirrorDef {
                name: "阿里云",
                mirror_url: "https://mirrors.aliyun.com/pypi/simple/",
                probe_url: "https://mirrors.aliyun.com/pypi/simple/requests/",
                apply_cmd: "pip config set global.index-url https://mirrors.aliyun.com/pypi/simple/",
            },
            EcosystemMirrorDef {
                name: "腾讯云",
                mirror_url: "https://mirrors.cloud.tencent.com/pypi/simple/",
                probe_url: "https://mirrors.cloud.tencent.com/pypi/simple/requests/",
                apply_cmd: "pip config set global.index-url https://mirrors.cloud.tencent.com/pypi/simple/",
            },
            EcosystemMirrorDef {
                name: "清华 TUNA",
                mirror_url: "https://pypi.tuna.tsinghua.edu.cn/simple/",
                probe_url: "https://pypi.tuna.tsinghua.edu.cn/simple/requests/",
                apply_cmd: "pip config set global.index-url https://pypi.tuna.tsinghua.edu.cn/simple/",
            },
            EcosystemMirrorDef {
                name: "中科大 USTC",
                mirror_url: "https://pypi.mirrors.ustc.edu.cn/simple/",
                probe_url: "https://pypi.mirrors.ustc.edu.cn/simple/requests/",
                apply_cmd: "pip config set global.index-url https://pypi.mirrors.ustc.edu.cn/simple/",
            },
        ],
    },
    EcosystemDef {
        id: "cargo",
        title: "Cargo (crates.io)",
        note: "为避免破坏 ~/.cargo/config.toml 原有配置，仅提供测速与一键复制片段",
        apply_label: "复制 config.toml 片段",
        supports_toggle: false,
        mirrors: &[
            EcosystemMirrorDef {
                name: "阿里云",
                mirror_url: "sparse+https://mirrors.aliyun.com/crates.io-index/",
                probe_url: "https://mirrors.aliyun.com/crates.io-index/se/rd/serde",
                apply_cmd: "[source.crates-io]\nreplace-with = 'mirror'\n[source.mirror]\nregistry = \"sparse+https://mirrors.aliyun.com/crates.io-index/\"",
            },
            EcosystemMirrorDef {
                name: "中科大 USTC",
                mirror_url: "sparse+https://mirrors.ustc.edu.cn/crates.io-index/",
                probe_url: "https://mirrors.ustc.edu.cn/crates.io-index/se/rd/serde",
                apply_cmd: "[source.crates-io]\nreplace-with = 'mirror'\n[source.mirror]\nregistry = \"sparse+https://mirrors.ustc.edu.cn/crates.io-index/\"",
            },
            EcosystemMirrorDef {
                name: "清华 TUNA",
                mirror_url: "sparse+https://mirrors.tuna.tsinghua.edu.cn/crates.io-index/",
                probe_url: "https://mirrors.tuna.tsinghua.edu.cn/crates.io-index/se/rd/serde",
                apply_cmd: "[source.crates-io]\nreplace-with = 'mirror'\n[source.mirror]\nregistry = \"sparse+https://mirrors.tuna.tsinghua.edu.cn/crates.io-index/\"",
            },
            EcosystemMirrorDef {
                name: "rsproxy",
                mirror_url: "sparse+https://rsproxy.cn/index/",
                probe_url: "https://rsproxy.cn/index/se/rd/serde",
                apply_cmd: "[source.crates-io]\nreplace-with = 'mirror'\n[source.mirror]\nregistry = \"sparse+https://rsproxy.cn/index/\"",
            },
        ],
    },
    EcosystemDef {
        id: "go",
        title: "Go Proxy",
        note: "调用 go env -w 配置 GOPROXY（所有终端立即全局生效）",
        apply_label: "复制换源命令",
        supports_toggle: true,
        mirrors: &[
            EcosystemMirrorDef {
                name: "阿里云",
                mirror_url: "https://mirrors.aliyun.com/goproxy/",
                probe_url: "https://mirrors.aliyun.com/goproxy/github.com/gin-gonic/gin/@latest",
                apply_cmd: "go env -w GOPROXY=https://mirrors.aliyun.com/goproxy/,direct",
            },
            EcosystemMirrorDef {
                name: "goproxy.cn",
                mirror_url: "https://goproxy.cn",
                probe_url: "https://goproxy.cn/github.com/gin-gonic/gin/@latest",
                apply_cmd: "go env -w GOPROXY=https://goproxy.cn,direct",
            },
        ],
    },
    EcosystemDef {
        id: "hf",
        title: "Hugging Face",
        note: "设置用户环境变量 HF_ENDPOINT（全局生效，需新开终端）",
        apply_label: "复制环境变量命令",
        supports_toggle: true,
        mirrors: &[EcosystemMirrorDef {
            name: "hf-mirror",
            mirror_url: "https://hf-mirror.com",
            probe_url: "https://hf-mirror.com/gpt2/raw/main/config.json",
            apply_cmd: "setx HF_ENDPOINT https://hf-mirror.com",
        }],
    },
    EcosystemDef {
        id: "rustup",
        title: "Rustup 工具链",
        note: "设置 RUSTUP_DIST_SERVER / UPDATE_ROOT（全局生效，需新开终端）",
        apply_label: "复制环境变量命令",
        supports_toggle: true,
        mirrors: &[
            EcosystemMirrorDef {
                name: "清华 TUNA",
                mirror_url: "https://mirrors.tuna.tsinghua.edu.cn/rustup",
                probe_url: "https://mirrors.tuna.tsinghua.edu.cn/rustup/dist/channel-rust-stable.toml",
                apply_cmd: "setx RUSTUP_DIST_SERVER https://mirrors.tuna.tsinghua.edu.cn/rustup && setx RUSTUP_UPDATE_ROOT https://mirrors.tuna.tsinghua.edu.cn/rustup/rustup",
            },
            EcosystemMirrorDef {
                name: "中科大 USTC",
                mirror_url: "https://mirrors.ustc.edu.cn/rust-static",
                probe_url: "https://mirrors.ustc.edu.cn/rust-static/dist/channel-rust-stable.toml",
                apply_cmd: "setx RUSTUP_DIST_SERVER https://mirrors.ustc.edu.cn/rust-static && setx RUSTUP_UPDATE_ROOT https://mirrors.ustc.edu.cn/rust-static/rustup",
            },
        ],
    },
];

/// 并发探测 6 大语言/工具生态的国内镜像源并按延迟排序
pub async fn probe_all_ecosystems() -> Vec<EcosystemStatus> {
    let client = match Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .user_agent("dev-accel/0.1")
        .build()
    {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };

    let mut out = Vec::with_capacity(ECOSYSTEMS.len());
    for eco in ECOSYSTEMS {
        let mut results: Vec<EcosystemMirrorResult> = stream::iter(eco.mirrors.iter().cloned())
            .map(|m| {
                let client = client.clone();
                async move {
                    let t0 = Instant::now();
                    let ok = match client.get(m.probe_url).send().await {
                        Ok(r) => r.status().is_success(),
                        Err(_) => false,
                    };
                    EcosystemMirrorResult {
                        name: m.name.to_string(),
                        mirror_url: m.mirror_url.to_string(),
                        ok,
                        latency_ms: t0.elapsed().as_millis() as u64,
                        apply_cmd: m.apply_cmd.to_string(),
                    }
                }
            })
            .buffer_unordered(4)
            .collect()
            .await;

        results.sort_by(|a, b| {
            b.ok.cmp(&a.ok)
                .then_with(|| a.latency_ms.cmp(&b.latency_ms))
        });
        let best = results.iter().find(|r| r.ok).cloned();

        out.push(EcosystemStatus {
            id: eco.id.to_string(),
            title: eco.title.to_string(),
            note: eco.note.to_string(),
            apply_label: eco.apply_label.to_string(),
            supports_toggle: eco.supports_toggle,
            best,
            mirrors: results,
        });
    }
    out
}

/// 返回未探测前的默认占位列表（用于启动瞬间即可响应 `/api/status`）
pub fn initial_ecosystem_list() -> Vec<EcosystemStatus> {
    ECOSYSTEMS
        .iter()
        .map(|eco| {
            let mirrors: Vec<EcosystemMirrorResult> = eco
                .mirrors
                .iter()
                .map(|m| EcosystemMirrorResult {
                    name: m.name.to_string(),
                    mirror_url: m.mirror_url.to_string(),
                    ok: false,
                    latency_ms: 0,
                    apply_cmd: m.apply_cmd.to_string(),
                })
                .collect();
            EcosystemStatus {
                id: eco.id.to_string(),
                title: eco.title.to_string(),
                note: eco.note.to_string(),
                apply_label: eco.apply_label.to_string(),
                supports_toggle: eco.supports_toggle,
                best: None,
                mirrors,
            }
        })
        .collect()
}
