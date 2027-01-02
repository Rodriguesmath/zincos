#!/usr/bin/env python3
"""Does `brief`'s widening pay for itself on the tree the issue describes?

`brief` slices one body and, when `loc` prints `-- low conf`, up to
`BRIEF_MAX_CANDIDATES` (3). The numbers behind that rule -- `6.12%` for one body
against `15.10%` for three on the low-confidence subset -- were measured against the
shipped index, which `aligned_anchor.py` shows is not built from `base_commit`.

This asks the same question on an index rebuilt per `base_commit`, and it asks the
question the rule does not currently answer: what does a second and third body buy on
the *confident* answers, where the rule slices only one?

Usage:
    python3 bench_out/brief_widen_aligned.py [--repos r1,r2] [--limit N]

Indexes come from the cache `aligned_anchor.py` fills (`/tmp/zincos_aligned`), so the
first run pays for the builds and later runs do not.
"""

import argparse
import collections
import json
import sys
import pathlib

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from aligned_anchor import DATA, delivered, loc_fine, tree_and_index  # noqa: E402
from anchor_calibration import hunks, spans, covers, pick_best_brief_sym  # noqa: E402

LOW_CONF = "-- low conf"


def first_k_cover(rows, h, goal, k):
    """Does any of the first `k` files contribute a body that covers the edit?"""
    for path, syms in rows[:k]:
        hk = h.get(path)
        if not hk or not syms:
            continue
        syms_s = ", ".join(f"f:{n}@{ln}" for n, ln in syms)
        picked = pick_best_brief_sym(syms_s, goal)
        if picked and covers(spans([(picked[0], picked[1])]), hk):
            return True
    return False


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repos", default="")
    ap.add_argument("--limit", type=int, default=10)
    ap.add_argument("--goal", default="title", choices=["title", "body"])
    args = ap.parse_args()

    rows = json.loads(DATA.read_text())
    wanted = {r.strip() for r in args.repos.split(",") if r.strip()}
    by_repo = collections.defaultdict(list)
    for r in rows:
        if not wanted or r["repo"] in wanted:
            by_repo[r["repo"]].append(r)

    # (subset) -> k -> covered
    stat = collections.Counter()
    n = collections.Counter()
    for repo, instances in sorted(by_repo.items()):
        for inst in instances[: args.limit]:
            h = hunks(inst["patch"])
            if not h:
                continue
            goal = (
                inst["problem_statement"].split("\n")[0]
                if args.goal == "title"
                else inst["problem_statement"]
            )
            _, idx = tree_and_index(repo, inst["base_commit"])
            out = loc_fine(idx, goal, n=3)
            subset = "lowconf" if LOW_CONF in out else "confident"
            n[subset] += 1
            rows_out = delivered(out)
            for k in (1, 2, 3):
                if first_k_cover(rows_out, h, goal, k):
                    stat[(subset, k)] += 1
                    if subset == "lowconf":
                        stat[("lowconf_or_conf", k)] += 1
            print(
                f"{inst['instance_id'][:34]:34s} {subset:9s} "
                + " ".join(f"@{k}={int(first_k_cover(rows_out, h, goal, k))}" for k in (1, 2, 3)),
                flush=True,
            )

    print()
    for subset in ("confident", "lowconf"):
        m = n[subset]
        if not m:
            continue
        vals = " ".join(
            f"@{k}={100 * stat[(subset, k)] / m:5.2f}%" for k in (1, 2, 3)
        )
        print(f"  {subset:9s} n={m:3d}  {vals}")
    total = n["confident"] + n["lowconf"]
    if total:
        vals = " ".join(
            f"@{k}={100 * (stat[('confident', k)] + stat[('lowconf', k)]) / total:5.2f}%"
            for k in (1, 2, 3)
        )
        print(f"  all       n={total:3d}  {vals}   (what a widened brief would cover)")


if __name__ == "__main__":
    main()
