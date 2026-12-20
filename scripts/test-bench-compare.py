import contextlib
import io
import json
from pathlib import Path
import runpy
import tempfile
import unittest


compare = runpy.run_path(Path(__file__).with_name("bench-compare.py"))["compare"]


class BenchCompareTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name)

    def run_log(self, name, p95=12, count=100, **overrides):
        log = self.path / name
        data = {
            "messages": count,
            "workload": "0" * 64,
            "renderer": "webview2",
            "viewport": [1600, 900, 1065353216],
            "open_ms": {"p50": 6, "p95": p95, "p99": 30},
            "scroll_ms": {"p50": 16.7, "p95": 17, "p99": 19},
            "scroll_intervals": 300,
            "scroll_points": 1000,
            "scroll_over_budget_percent": 2,
            "private_mb": {"before": 300, "after": 350, "rest": 320},
        }
        data.update(overrides)
        log.write_text(f"12:00:00.001  bench reader v5 {json.dumps(data)}\n", encoding="utf-8")
        return log

    def test_tolerance_and_regression(self):
        baseline = self.run_log("before")
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(compare([baseline], [self.run_log("normal", p95=14)], 15), 0)
            self.assertEqual(compare([baseline], [self.run_log("regression", p95=15)], 15), 1)

    def test_run_median_rejects_an_isolated_outlier(self):
        baseline = self.run_log("before")
        candidates = [self.run_log("good-a"), self.run_log("good-b"), self.run_log("outlier", p95=29)]
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(compare([baseline], candidates, 15), 0)

    def test_rejects_incomplete_or_different_workloads(self):
        baseline = self.run_log("before")
        incomplete = self.path / "incomplete"
        incomplete.touch()
        with self.assertRaisesRegex(ValueError, "ukończony pomiar"):
            compare([baseline], [incomplete], 15)
        for field in ({"count": 99}, {"workload": "2" * 64}, {"renderer": "blitz"}, {"viewport": [1400, 900, 1065353216]}):
            with self.subTest(field=field), self.assertRaisesRegex(ValueError, "różnią się"):
                compare([baseline], [self.run_log("different", **field)], 15)

    def test_rejects_stationary_list(self):
        baseline = self.run_log("before")
        with self.assertRaisesRegex(ValueError, "nieprawidłowy pomiar"):
            compare([baseline], [self.run_log("stationary", scroll_points=0)], 15)

    def test_requires_similar_scroll_distance(self):
        baseline = self.run_log("before")
        with contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(compare([baseline], [self.run_log("nearby", scroll_points=980)], 15), 0)
        with self.assertRaisesRegex(ValueError, "odległością przewijania"):
            compare([baseline], [self.run_log("short", scroll_points=25)], 15)

    def test_rejects_missing_memory_sample(self):
        baseline = self.run_log("before")
        missing = self.run_log("missing", private_mb={"before": 300, "after": 350, "rest": 0})
        with self.assertRaisesRegex(ValueError, "nieprawidłowy pomiar"):
            compare([baseline], [missing], 15)


if __name__ == "__main__":
    unittest.main()
