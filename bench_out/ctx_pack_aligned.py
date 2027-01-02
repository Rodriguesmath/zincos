#!/usr/bin/env python3
"""Pack recall of `zincos ctx` on the tree each issue actually describes.

`ctx` is the tool that hands a caller several files at once, so the only question that
matters about it is whether the file to edit is among them. This measures, per instance,
whether any gold file appears in the pack (`@ <path>` lines) and at which position.

The index is the one `aligned_anchor.py` builds from `base_commit`, so a path in the pack
and a path in the patch are the same file rather than the same name.

Usage:
    python3 bench_out/ctx_pack_aligned.py [--bin PATH] [--repos r1,r2] [--limit N] [--budget B]

Measured at `--limit 8` over flask, seaborn, requests and astropy (n=32), the pack ordered
by a seeded PageRank against the pack ordered by the `loc` scorer:

    | order            | pack@6 | top1  | mean rank when found |
    | seeded PageRank  | 78.12% | 25.00% | 3.00                |
    | `loc` scorer     | 93.75% | 50.00% | 2.17                |

top1 matches the file-level `Any@1` of the same scorer (~50%), which is what a pack that
takes its order from `loc` should do: the pack cannot be better than its first file, and it
is now at least as good.
"""

import argparse
import collections
import json
import pathlib
import re
import subprocess
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from aligned_anchor import tree_and_index  # noqa: E402
from anchor_calibration import DATA, hunks  # noqa: E402

PACK_RE = re.compile(r"^@ (.+)$")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=str(pathlib.Path.home() / "Zincos/target/release/zincos"))
    ap.add_argument("--repos", default="pallets/flask,mwaskom/seaborn,psf/requests,astropy/astropy")
    ap.add_argument("--limit", type=int, default=10)
    ap.add_argument("--budget", type=int, default=800)
    args = ap.parse_args()
    repos = {r.strip() for r in args.repos.split(",") if r.strip()}

    rows = json.loads(DATA.read_text())
    by_repo = collections.defaultdict(list)
    for r in rows:
        if r["repo"] in repos:
            by_repo[r["repo"]].append(r)

    n = pack_hit = top1 = 0
    rank_sum = 0
    per_repo = collections.Counter()
    for repo, instances in sorted(by_repo.items()):
        for inst in instances[: args.limit]:
            h = hunks(inst["patch"])
            if not h:
                continue
            goal = inst["problem_statement"].split("\n")[0]
            root, idx = tree_and_index(repo, inst["base_commit"])
            out = subprocess.run(
                [args.bin, "ctx", goal, "-i", str(idx), "-b", str(args.budget)],
                capture_output=True, text=True, cwd=str(root),
            ).stdout
            pack = [m.group(1) for m in (PACK_RE.match(l) for l in out.splitlines()) if m]
            n += 1
            rank = next((i for i, p in enumerate(pack) if p in h), None)
            if rank is not None:
                pack_hit += 1
                rank_sum += rank + 1
                per_repo[repo] += 1
            if rank == 0:
                top1 += 1
    print(f"bin={args.bin}")
    print(f"n={n} pack@6={pack_hit / n * 100:.2f}% top1={top1 / n * 100:.2f}% "
          f"mean_rank_when_found={rank_sum / max(pack_hit, 1):.2f}")
    for repo, hits in sorted(per_repo.items()):
        print(f"  {repo}: {hits}/{args.limit}")


if __name__ == "__main__":
    main()
