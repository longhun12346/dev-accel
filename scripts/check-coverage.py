"""Policy gates on cargo-llvm-cov's official JSON output, not a coverage engine."""
import argparse
import json
from pathlib import Path

CRITICAL = {
    "core/model.rs", "core/network.rs", "core/probe.rs", "core/registry_auth.rs",
    "core/scheduler.rs", "env/ca.rs", "env/state.rs", "env/tool_config.rs",
    "gateway/docker.rs", "gateway/github.rs", "gateway/headers.rs", "gateway/pac.rs",
    "gateway/server.rs", "gateway/tls.rs", "gateway/traffic.rs",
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
