import importlib.util
import json
import tempfile
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location("coverage_policy", Path(__file__).with_name("check-coverage.py"))
policy = importlib.util.module_from_spec(spec)
spec.loader.exec_module(policy)


class CoveragePolicyTests(unittest.TestCase):
    def report(self, change=None):
        metric = {"count": 100, "covered": 90, "percent": 90}
        data = {"data": [{
            "totals": {"lines": dict(metric), "regions": dict(metric)},
            "files": [{"filename": f"/workspace/src/{name}", "summary": {
                "lines": dict(metric), "regions": dict(metric)}}
                for name in sorted(policy.CRITICAL | set(policy.EXEMPT_IO))],
        }]}
        if change:
            change(data["data"][0])
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        report = Path(directory.name) / "coverage.json"
        report.write_text(json.dumps(data), encoding="utf-8")
        return report

    def test_healthy_report_passes(self):
        _, failures = policy.check(self.report())
        self.assertEqual(failures, [])

    def test_missing_critical_file_is_not_silently_ignored(self):
        with self.assertRaises(ValueError):
            policy.check(self.report(lambda data: data["files"].pop()))

    def test_low_single_critical_file_fails_even_with_high_global_coverage(self):
        def lower(data):
            data["files"][0]["summary"]["lines"] = {"count": 100, "covered": 60, "percent": 60}
        _, failures = policy.check(self.report(lower))
        self.assertTrue(failures)

    def test_stale_exemption_is_not_silently_ignored(self):
        # 豁免文件被改名/删除后忘了更新表，必须报错，否则豁免会变成幽灵条目
        def drop_exempt(data):
            data["files"] = [f for f in data["files"]
                             if not any(f["filename"].endswith(name) for name in policy.EXEMPT_IO)]
        with self.assertRaises(ValueError):
            policy.check(self.report(drop_exempt))

    def test_exempt_io_file_does_not_block_but_stays_visible(self):
        # 豁免的是 I/O 层：覆盖率低不该阻断，但数值必须进 summary 供追踪
        def lower_exempt(data):
            for entry in data["files"]:
                if any(entry["filename"].endswith(name) for name in policy.EXEMPT_IO):
                    entry["summary"]["lines"] = {"count": 100, "covered": 5, "percent": 5}
        summary, failures = policy.check(self.report(lower_exempt))
        self.assertEqual(failures, [])
        for name in policy.EXEMPT_IO:
            self.assertIn(f"exempt_{name}", summary)

    def test_global_floor_still_counts_uncovered_native_implementation(self):
        def lower(data):
            data["totals"]["lines"] = {"count": 200, "covered": 90, "percent": 45}
            data["files"].append({"filename": "/workspace/src/env/user_env.rs", "summary": {
                "lines": {"count": 100, "covered": 0, "percent": 0},
                "regions": {"count": 100, "covered": 0, "percent": 0}}})
        _, failures = policy.check(self.report(lower))
        self.assertTrue(any("global lines" in message for message in failures))


if __name__ == "__main__":
    unittest.main()
