#!/usr/bin/env python3
"""Should the low-confidence marker fire on the score or on the calibrated estimate?

The marker currently fires when `top < 0.96`. That is a threshold on an internal score,
and the score is not a probability: a live query on this repo answers `top=1.04` — no
marker, "trust me" — while the fit says `p=0.34`. The number the caller needs is already
computed a line away; the question is whether switching the trigger to it keeps the
property the marker's advice depends on.

That property is: on the queries where it fires, widening pays. Today's group (n=245) is
`24.08%` / `54.69%` / `72.65%` at ranks 1 / 3 / 10. Any replacement has to keep the shape
-- rank 1 weak, rank 10 strong -- or the advice `read ranks 2-10 before zincos g` becomes
wrong advice, which is worse than no marker.

Usage:
    python3 bench_out/low_conf_trigger.py [--scored FILE] [--fine FILE]
"""
import argparse
import json
import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from anchor_calibration import DATA, SPLITS, covered_within  # noqa: E402


def rows_of(path):
    for line in open(path):
        if line.strip():
            yield json.loads(line)


def _top_holds(row):
    """Did the top candidate's list cover a gold file? Only used to fit the label."""
    gold = set(row.get("servable_gold") or [])
    return bool(gold) and row["top10_files"][0] in gold


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--scored", default="/tmp/final.jsonl")
    ap.add_argument("--fine", default="/tmp/fine2294.jsonl")
    args = ap.parse_args()

    rows = [r for r in rows_of(args.scored) if r.get("answerable") and r.get("top10_scores")]
    fine = {r["instance_id"]: r["out"] for r in rows_of(args.fine)}
    data = {r["instance_id"]: r for r in json.loads(DATA.read_text())}
    holdout = set(json.load(open(SPLITS))["holdout_repos"])

    def peak(r):
        s = r["top10_scores"]
        return s[0] / s[1] if len(s) > 1 and s[1] else 999.0

    # The shipped fit, not a refit: the question is what happens if the trigger reads the
    # number the tool already prints, so it has to be that number.
    coef = (2.7602, 1.7706, -5.3686)

    def p_of(r):
        top, pk = r["top10_scores"][0], peak(r)
        logit = coef[0] * top + coef[1] * pk + coef[2]
        return 1.0 / (1.0 + pow(2.718281828, -logit))

    rules = {
        "top < 0.96 (shipped)": lambda r: r["top10_scores"][0] < 0.96,
        "p < 0.50": lambda r: p_of(r) < 0.50,
        "p < 0.40": lambda r: p_of(r) < 0.40,
        "p < 0.25": lambda r: p_of(r) < 0.25,
    }

    print(f"coef = {coef[0]:.4f}*top + {coef[1]:.4f}*peak + {coef[2]:.4f} (policy::anchor_confidence)\n")
    header = (f"{'trigger':22s} {'fires':>7s} {'anchor@1':>9s} {'@3':>7s} {'@10':>7s} {'p(mean)':>8s}"
              f"   next 3 candidates")
    print(header)
    print("-" * len(header))
    for name, fn in rules.items():
        group = [r for r in rows if fn(r)]
        if not group:
            continue
        got = {k: [covered_within(r, fine, data, k) for r in group] for k in (1, 2, 3, 10)}
        vals = {k: (sum(1 for g in v if g) / len(v) * 100 if v else 0.0) for k, v in got.items()}
        pm = sum(p_of(r) for r in group) / len(group)
        print(f"{name:22s} {len(group):7d} {vals[1]:8.2f}% {vals[3]:6.2f}% {vals[10]:6.2f}% {pm:8.3f}"
              f"   widening {vals[1]:.1f} -> {vals[2]:.1f} -> {vals[3]:.1f}")

    everything = [covered_within(r, fine, data, 1) for r in rows]
    base = sum(1 for g in everything if g) / len(everything) * 100
    print(f"\nno marker at all     {len(rows):7d} {base:8.2f}%   (the group a trigger must beat)")

    # How often the two disagree, which is the whole argument: a query the score calls
    # confident and the fit does not.
    disagree = [r for r in rows if not rules["top < 0.96 (shipped)"](r) and rules["p < 0.50"](r)]
    print(f"\nscore says confident, p says 1-in-2 or worse: {len(disagree)} queries "
          f"({100 * len(disagree) / len(rows):.1f}%)")
    if disagree:
        wrong = sum(1 for r in disagree if covered_within(r, fine, data, 1) is not True)
        print(f"  of those, the top candidate does NOT hold the edit in {wrong} "
              f"({100 * wrong / len(disagree):.1f}%)")


if __name__ == "__main__":
    main()
