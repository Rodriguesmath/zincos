#!/usr/bin/env python3
"""The anchor metrics, measured on the tree the issue actually describes.

`index_alignment.py` shows the shipped `zinv3_head_idx/` was built from a checkout that is
not `base_commit`: in all twelve repositories the same symbol sits on a different line
(`Expr` at 43 against 15, `OneHotEncoder` at 443 against 111). Those indexes grade hunks
addressed in base_commit coordinates, so the anchor family -- `list@1 55.71%`,
`pick@1 19.53%`, the brief's widening curve -- may be measuring alignment instead of
retrieval.

This rebuilds one index per `base_commit` for a chosen set of repositories, asks the same
questions, and prints both sides for the same instances. File-level `Any@k` needs no
rebuild: a path is a path in either tree, which is why those numbers were never at risk.

Usage:
    python3 bench_out/aligned_anchor.py [--repos r1,r2] [--limit N]

Each base tree is extracted once and cached under `/tmp/zincos_aligned/<sha>/<slug>`.

Measured at a stratified `--limit 10` over all twelve repositories (`n=120`):

    |                       | list@1 | pick@1 |
    | index at base_commit  | 49.17% | 40.83% |
    | shipped (shifted tree)| 54.17% | 38.33% |

The list over-reports by 5.0pp and the pick does not over-report at all, but the
per-repository error is an order of magnitude larger and changes sign: scikit-learn
goes from 10% to 60% on list@1 (its modules were renamed between the two trees),
psf/requests from 70% to 50%. The aggregate is the residue of that swing, which is
why the family is rebuilt per base_commit rather than corrected by a constant.
"""

import argparse
import collections
import json
import os
import pathlib
import re
import subprocess
import sys
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from anchor_calibration import (  # noqa: E402
    DATA, SYM_RE, PATH_RE, hunks, spans, covers, pick_best_brief_sym,
)

HOME = pathlib.Path.home()
BENCH = HOME / "scratch/zincos_bench"
IDX_DIR = BENCH / "zinv3_head_idx"
CACHE = pathlib.Path("/tmp/zincos_aligned")
BIN = str(HOME / "Zincos/target/release/zincos")

FILE_RE = re.compile(r"^diff --git a/(.+?) b/", re.M)


def git(d, *args, check=True):
    return subprocess.run(["git", "-C", str(d), *args], capture_output=True, text=True, check=check)


def ensure(repo, base):
    d = BENCH / "repos" / repo.replace("/", "__")
    if not (d / ".git").is_dir():
        (BENCH / "repos").mkdir(parents=True, exist_ok=True)
        subprocess.run(
            ["git", "clone", "--quiet", "--filter=blob:none", "--no-checkout",
             f"https://github.com/{repo}.git", str(d)],
            check=True,
        )
    if git(d, "cat-file", "-e", f"{base}^{{commit}}", check=False).returncode != 0:
        git(d, "fetch", "--quiet", "--filter=blob:none", "origin", base, check=False)
    return d


def tree_and_index(repo, base):
    """A directory holding `base`'s files and the index built from it, both cached."""
    slug = repo.replace("/", "__")
    root = CACHE / base / slug
    idx_dir = CACHE / base / "idx"
    idx = idx_dir / slug
    if not idx.with_suffix(".bnd").is_file():
        if not root.is_dir():
            root.mkdir(parents=True, exist_ok=True)
            d = ensure(repo, base)
            tar = subprocess.run(["git", "-C", str(d), "archive", base], capture_output=True, check=True)
            subprocess.run(["tar", "-x", "-C", str(root)], input=tar.stdout, check=True)
        # The index must not be written where the tree lives, and `b` refuses a directory
        # that is not a repository root, so the scratch tree gets a `.git` of its own.
        subprocess.run(["git", "init", "-q", str(root)], check=False)
        idx_dir.mkdir(parents=True, exist_ok=True)
        r = subprocess.run([BIN, "b", str(root), "-o", str(idx)], capture_output=True, text=True)
        if not idx.with_suffix(".bnd").is_file():
            raise SystemExit(f"index build failed for {repo}@{base[:8]}: {r.stderr[:200]}")
    return root, idx


def loc_fine(idx, query, n=5):
    return subprocess.run(
        [BIN, "loc", query, "-i", str(idx), "-n", str(n)],
        capture_output=True, text=True,
    ).stdout


def delivered(out):
    rows = []
    for line in out.splitlines():
        m = PATH_RE.match(line)
        if m:
            rows.append((m.group(1), [(name, int(x)) for name, x in SYM_RE.findall(m.group(2))]))
    return rows


def measure(out, h, goal):
    """(list@1, pick@1, list@any) for one answer against one patch's hunks."""
    rows = delivered(out)
    if not rows:
        return (False, False, False)
    list1 = pick1 = anyc = False
    for i, (path, syms) in enumerate(rows):
        hk = h.get(path)
        if not hk or not syms:
            continue
        hit = covers(spans(syms), hk)
        anyc = anyc or hit
        if i == 0:
            list1 = hit
            picked = pick_best_brief_sym(
                ", ".join(f"f:{n}@{ln}" for n, ln in syms), goal
            )
            if picked:
                pick1 = covers(spans([(picked[0], picked[1])]), hk)
    return (list1, pick1, anyc)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--repos", default="pallets/flask,mwaskom/seaborn,psf/requests")
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--goal", default="title", choices=["title", "body"])
    args = ap.parse_args()
    repos = [r.strip() for r in args.repos.split(",") if r.strip()]

    rows = json.loads(DATA.read_text())
    by_repo = collections.defaultdict(list)
    for r in rows:
        if r["repo"] in repos:
            by_repo[r["repo"]].append(r)

    stat = collections.Counter()
    t0 = time.perf_counter()
    for repo, instances in sorted(by_repo.items()):
        picked = instances[: args.limit] if args.limit else instances
        for inst in picked:
            base = inst["base_commit"]
            h = hunks(inst["patch"])
            if not h:
                continue
            goal = inst["problem_statement"].split("\n")[0] if args.goal == "title" else inst["problem_statement"]
            stat["n"] += 1
            # aligned: index built from base_commit
            root, idx = tree_and_index(repo, base)
            out = loc_fine(idx, goal)
            l1, p1, _any = measure(out, h, goal)
            stat["aligned_list1"] += l1
            stat["aligned_pick1"] += p1
            # shipped: the index everybody has been using
            shipped = IDX_DIR / repo.replace("/", "__")
            out = loc_fine(shipped, goal)
            l1s, p1s, _anys = measure(out, h, goal)
            stat["shipped_list1"] += l1s
            stat["shipped_pick1"] += p1s
            print(
                f"{inst['instance_id'][:34]:34s} aligned list={int(l1)} pick={int(p1)}   "
                f"shipped list={int(l1s)} pick={int(p1s)}   ({time.perf_counter()-t0:.0f}s)",
                flush=True,
            )

    n = stat["n"]
    print(f"\n{repo_list(by_repo)}  n={n}")
    print(f"  aligned index: list@1 {100 * stat['aligned_list1'] / n:5.2f}%   pick@1 {100 * stat['aligned_pick1'] / n:5.2f}%")
    print(f"  shipped index: list@1 {100 * stat['shipped_list1'] / n:5.2f}%   pick@1 {100 * stat['shipped_pick1'] / n:5.2f}%")


def repo_list(by_repo):
    return " ".join(sorted(by_repo))


if __name__ == "__main__":
    main()
