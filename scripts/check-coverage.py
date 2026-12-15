"""Policy gates on cargo-llvm-cov's official JSON output, not a coverage engine."""
import argparse
import json
from pathlib import Path

CRITICAL = {
    "core/github_ip.rs", "core/model.rs", "core/network.rs", "core/probe.rs",
    "core/registry_auth.rs", "core/scheduler.rs", "env/ca.rs", "env/state.rs",
    "env/tool_config.rs", "gateway/docker.rs", "gateway/github.rs", "gateway/headers.rs",
    "gateway/pac.rs", "gateway/server.rs", "gateway/tls.rs", "gateway/traffic.rs",
}

# 明确豁免：这些文件只有真实网络/TLS 才能跑到，单测无法覆盖，也不允许在单测里
# 打外网。它们被拆出来正是为了让 CRITICAL 里的决策逻辑保持可测，而不是整体降标准。
# 一旦这些文件里混进纯逻辑（合并、打分、解析），就该把它挪回被测文件。
EXEMPT_IO = {
    "core/github_ip_live.rs": "真实 DNS/DoH 采集与 TCP+TLS 实测，需要外部网络",
}


def check(report, global_lines=70, global_regions=65, critical_lines=80, critical_regions=75):
    exported = json.loads(Path(report).read_text(encoding="utf-8"))["data"][0]
    files = {}
    for entry in exported["files"]:
        filename = entry["filename"].replace("\\", "/")
        if "/src/" in filename:
            files[filename.split("/src/", 1)[1]] = entry["summary"]
    missing = CRITICAL - files.keys()
    if missing:
        raise ValueError(f"coverage report is missing critical files: {sorted(missing)}")
    # 豁免表必须对得上实际文件：文件被改名或删除后忘了更新，豁免就会变成幽灵
    stale_exemptions = set(EXEMPT_IO) - files.keys()
    if stale_exemptions:
        raise ValueError(f"exempt files are missing from the report: {sorted(stale_exemptions)}")
    totals = exported["totals"]
    failures = []
    summary = {}
    for metric, required in [("lines", global_lines), ("regions", global_regions)]:
        value = totals[metric]["percent"]
        summary[f"global_{metric}"] = value
        if value < required:
            failures.append(f"global {metric}: {value:.2f}% < {required}%")
    for metric, required in [("lines", critical_lines), ("regions", critical_regions)]:
        selected = [files[name][metric] for name in CRITICAL]
        count = sum(item["count"] for item in selected)
        covered = sum(item["covered"] for item in selected)
        value = 100 * covered / count if count else 0
        summary[f"critical_{metric}"] = value
        if value < required:
            failures.append(f"critical {metric}: {value:.2f}% < {required}%")
    for name in CRITICAL:
        value = files[name]["lines"]["percent"]
        if value < 70:
            failures.append(f"{name}: {value:.2f}% line coverage < 70%")
    # 豁免不等于不跟踪：数值照样进 summary，趋势变差时能看见
    for name in EXEMPT_IO:
        summary[f"exempt_{name}"] = files[name]["lines"]["percent"]
    return summary, failures


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("report")
    parser.add_argument("--summary")
    args = parser.parse_args()
    summary, failures = check(args.report)
    print(json.dumps(summary, indent=2))
    if args.summary:
        Path(args.summary).write_text(json.dumps(summary, indent=2), encoding="utf-8")
    if failures:
        raise SystemExit("\n".join(failures))


if __name__ == "__main__":
    main()
