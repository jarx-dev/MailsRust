#!/usr/bin/env python3
"""Compare reader benchmark runs from scripts/win-test.sh."""

import argparse
import json
import math
from pathlib import Path
from statistics import median
import sys


TAG = "  bench reader v5 "
METRICS = (
    ("open_ms.p50", "ms", 2),
    ("open_ms.p95", "ms", 2),
    ("open_ms.p99", "ms", 2),
    ("scroll_ms.p50", "ms", 1),
    ("scroll_ms.p95", "ms", 1),
    ("scroll_ms.p99", "ms", 1),
    ("scroll_over_budget_percent", "p.p.", 3),
    ("private_mb.before", "MB", 16),
    ("private_mb.after", "MB", 16),
    ("private_mb.rest", "MB", 16),
)


def read_run(path):
    log = path / "sync.log" if path.is_dir() else path
    with log.open(encoding="utf-8-sig", errors="replace") as stream:
        rows = [line.split(TAG, 1)[1] for line in stream if TAG in line]
    if len(rows) != 1:
        raise ValueError(f"{log} musi zawierać dokładnie jeden ukończony pomiar czytnika")
    try:
        data = json.loads(rows[0])
        messages = data["messages"]
        intervals = data["scroll_intervals"]
        workload = data["workload"]
        renderer = data["renderer"]
        viewport = data["viewport"]
        scroll_points = data["scroll_points"]
        if type(messages) is not int or not 2 <= messages <= 100:
            raise ValueError()
        if type(intervals) is not int or intervals < 2:
            raise ValueError()
        if not isinstance(workload, str) or len(workload) != 64 or set(workload) - set("0123456789abcdef"):
            raise ValueError()
        if renderer not in ("webview2", "blitz"):
            raise ValueError()
        if not isinstance(viewport, list) or len(viewport) != 3 or any(type(n) is not int or n <= 0 for n in viewport):
            raise ValueError()
        if type(scroll_points) not in (int, float) or not math.isfinite(scroll_points) or scroll_points < 20:
            raise ValueError()
        values = {}
        for metric, _, _ in METRICS:
            group, _, name = metric.partition(".")
            value = data[group][name] if name else data[group]
            if type(value) not in (int, float) or not math.isfinite(value) or value < 0:
                raise ValueError()
            values[metric] = value
        if values["scroll_over_budget_percent"] > 100:
            raise ValueError()
        if any(values[metric] == 0 for metric, _, _ in METRICS if metric.startswith("private_mb.")):
            raise ValueError()
    except (ValueError, KeyError, TypeError, OverflowError) as error:
        raise ValueError(f"{log} zawiera nieprawidłowy pomiar czytnika") from error
    return (messages, workload, renderer, tuple(viewport)), values, scroll_points


def compare(baselines, candidates, tolerance):
    before = [read_run(path) for path in baselines]
    after = [read_run(path) for path in candidates]
    if len({n for n, _, _ in before + after}) != 1:
        raise ValueError("przebiegi różnią się wiadomościami, rendererem lub geometrią okna")
    distances = [points for _, _, points in before + after]
    if max(distances) - min(distances) > max(10, max(distances) * 0.05):
        raise ValueError("przebiegi różnią się odległością przewijania")

    print(f"{before[0][0][0]} wiadomości, mediana z {len(before)} i {len(after)} przebiegów")
    regressed = False
    for metric, unit, floor in METRICS:
        old = median(row[metric] for _, row, _ in before)
        new = median(row[metric] for _, row, _ in after)
        limit = max(old * tolerance / 100, floor)
        regression = new > old + limit
        regressed |= regression
        flag = "  REGRESJA" if regression else ""
        print(f"{metric:27} {old:8.2f} → {new:8.2f} {unit:4} (limit wzrostu {limit:.2f}){flag}")
    return int(regressed)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before", nargs="+", type=Path, required=True)
    parser.add_argument("--after", nargs="+", type=Path, required=True)
    parser.add_argument("--tolerance", type=float, default=15, help="dopuszczalny wzrost w procentach")
    args = parser.parse_args(argv)
    if args.tolerance < 0 or not math.isfinite(args.tolerance):
        parser.error("--tolerance musi być skończoną, nieujemną liczbą")
    try:
        return compare(args.before, args.after, args.tolerance)
    except (OSError, ValueError) as error:
        parser.exit(2, f"{error}\n")


if __name__ == "__main__":
    sys.exit(main())
