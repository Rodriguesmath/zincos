#!/usr/bin/env python3
"""The performance gate: an order-of-magnitude regression has to fail CI.

The ranking gate (`tests/ranking_gate.rs`) protects the answers; nothing protected the
latency or the build time, so a change that made `loc` ten times slower landed green.
Thresholds here are deliberately loose -- they are a smoke alarm, not a benchmark: a run on
a shared CI runner is noisy, and a tight budget would fail for reasons the diff did not
cause. What they catch is the class of mistake that is invisible in a test and obvious in
use: an accidental per-query full scan, a clone of the graph, a lost fast path.

Usage:
    python3 scripts/perf_gate.py            # report, exit 0 even on a slow run
    python3 scripts/perf_gate.py --gate     # exit 1 when a budget is exceeded
"""

import argparse
import json
import pathlib
import statistics
import subprocess
import sys
import tempfile
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent

QUERIES = [
    "scoped envelope delta",
    "refusing to build the tree",
    "session token verification",
    "compact diff of the working tree",
    "hint filter lines",
    "bm25 rank fusion",
    "low confidence marker",
    "index schema version",
    "grep literal pattern",
    "callers of a symbol",
    "map of the repository",
    "episodic memory recall",
]

# Wall-clock budgets, in milliseconds. Calibrated on a 6-core desktop at roughly a tenth of
# the measured value, which is the margin an order-of-magnitude regression cannot hide in.
BUDGETS = {
    "build_ms": 20000,
    "loc_p95_ms": 400,
    "brief_p95_ms": 2500,
}


def run(bin_path, args, cwd):
    t0 = time.perf_counter()
    proc = subprocess.run(
        [str(bin_path), *args], cwd=str(cwd), capture_output=True, text=True
    )
    return (time.perf_counter() - t0) * 1000.0, proc


def p95(samples):
    if not samples:
        return 0.0
    if len(samples) < 20:
        return max(samples)
    ordered = sorted(samples)
    return ordered[int(round(0.95 * (len(ordered) - 1)))]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=str(ROOT / "target/release/zincos"))
    ap.add_argument("--tree", default=str(ROOT))
    ap.add_argument("--gate", action="store_true")
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args()

    bin_path = pathlib.Path(args.bin).resolve()
    tree = pathlib.Path(args.tree).resolve()
    if not bin_path.is_file():
        print(f"missing binary: {bin_path}", file=sys.stderr)
        return 2

    idx = pathlib.Path(tempfile.mkdtemp(prefix="zpg_")) / "perf.idx"
    build_ms, build = run(bin_path, ["b", str(tree), "-o", str(idx), "-f"], ROOT)
    if build.returncode != 0:
        print(build.stderr.strip() or "index build failed", file=sys.stderr)
        return 2

    loc_ms = []
    for q in QUERIES:
        ms, proc = run(bin_path, ["loc", q, "-n", "5", "-i", str(idx)], ROOT)
        if proc.returncode != 0:
            print(f"loc failed on {q!r}: {proc.stderr.strip()}", file=sys.stderr)
            return 2
        loc_ms.append(ms)

    brief_ms = []
    brief_bytes = []
    for q in QUERIES[:5]:
        ms, proc = run(bin_path, ["brief", q, "-b", "1200", "-i", str(idx)], ROOT)
        if proc.returncode != 0:
            print(f"brief failed on {q!r}: {proc.stderr.strip()}", file=sys.stderr)
            return 2
        brief_ms.append(ms)
        brief_bytes.append(len(proc.stdout.encode()))

    stats = {
        "files": len(list(tree.rglob("*.rs"))),
        "build_ms": round(build_ms),
        "loc_p50_ms": round(statistics.median(loc_ms)),
        "loc_p95_ms": round(p95(loc_ms)),
        "brief_p50_ms": round(statistics.median(brief_ms)),
        "brief_p95_ms": round(p95(brief_ms)),
        "brief_mean_bytes": round(statistics.fmean(brief_bytes)) if brief_bytes else 0,
    }

    violations = [
        f"{key}={stats[key]} over budget {budget}"
        for key, budget in BUDGETS.items()
        if stats[key] > budget
    ]

    if args.json:
        print(json.dumps({**stats, "budgets": BUDGETS, "violations": violations}))
    else:
        print("PERF GATE (budget in parentheses, ms)")
        print(
            f"  files {stats['files']:>6}  build {stats['build_ms']:>6} ({BUDGETS['build_ms']})"
        )
        print(
            f"  loc   p50 {stats['loc_p50_ms']:>6}  p95 {stats['loc_p95_ms']:>6} ({BUDGETS['loc_p95_ms']})"
        )
        print(
            f"  brief p50 {stats['brief_p50_ms']:>6}  p95 {stats['brief_p95_ms']:>6} "
            f"({BUDGETS['brief_p95_ms']}), mean answer {stats['brief_mean_bytes']}B"
        )
        for v in violations:
            print(f"  OVER BUDGET: {v}")

    if args.gate and violations:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
