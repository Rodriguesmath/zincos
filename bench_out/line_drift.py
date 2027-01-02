#!/usr/bin/env python3
"""Are the graded line numbers still the lines that exist in the indexed tree?

Every anchor number in this project -- `anchor@1 55.71%`, the pick's `19.53%`, the whole
`36pp` headroom argument -- grades a *base_commit* patch against a *HEAD* index. If the
file moved between the two, the hunk points at a line that now holds something else, and
the metric is measuring drift as much as it measures retrieval.

This asks the question directly: for each graded instance, is the gold file byte-identical
between `base_commit` and `HEAD`, and if not, how far did the hunks move?

Usage:
    python3 bench_out/line_drift.py [--repos DIR] [--limit N] [--repo owner/name]
"""

import argparse
import collections
import json
import pathlib
import re
import subprocess
import sys

HOME = pathlib.Path.home()
BENCH = HOME / "scratch/zincos_bench"
DATA = BENCH / "data/full.json"
REPOS = BENCH / "repos"

FILE_RE = re.compile(r"^diff --git a/(.+?) b/", re.M)
HUNK_RE = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+", re.M)


def hunks(patch):
    out = collections.defaultdict(list)
    current = None
    for line in patch.splitlines():
        m = FILE_RE.match(line)
        if m:
            current = m.group(1)
            continue
        h = HUNK_RE.match(line)
        if h and current:
            start = int(h.group(1))
            out[current].append(start)
    return out


def git(repo_dir, *args, check=True):
    return subprocess.run(
        ["git", "-C", str(repo_dir), *args],
        capture_output=True,
        text=True,
        check=check,
    )


def ensure(repo):
    """Clone (blobless) and make sure both HEAD and the base commit are fetched."""
    d = REPOS / repo.replace("/", "__")
    if not (d / ".git").is_dir():
        REPOS.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            ["git", "clone", "--quiet", "--filter=blob:none", "--no-checkout",
             f"https://github.com/{repo}.git", str(d)],
            check=True,
        )
    return d


def file_at(repo_dir, rev, path):
    r = git(repo_dir, "show", f"{rev}:{path}", check=False)
    return r.stdout if r.returncode == 0 else None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--limit", type=int, default=0, help="cap instances per repo")
    ap.add_argument("--repo", default="", help="only this repo")
    args = ap.parse_args()

    rows = json.loads(DATA.read_text())
    by_repo = collections.defaultdict(list)
    for r in rows:
        by_repo[r["repo"]].append(r)

    total = same = missing = moved = 0
    worst = []
    for repo, instances in sorted(by_repo.items()):
        if args.repo and repo != args.repo:
            continue
        d = ensure(repo)
        # A blobless clone has no file contents until asked; the base commit may not be
        # reachable from HEAD, so fetch it explicitly and quietly.
        for inst in instances:
            base = inst["base_commit"]
            if git(d, "cat-file", "-e", f"{base}^{{commit}}", check=False).returncode != 0:
                git(d, "fetch", "--quiet", "--filter=blob:none", "origin", base, check=False)
        picked = instances[: args.limit] if args.limit else instances
        for inst in picked:
            base = inst["base_commit"]
            for path, starts in hunks(inst["patch"]).items():
                total += 1
                head_txt = file_at(d, "HEAD", path)
                base_txt = file_at(d, base, path)
                if base_txt is None:
                    missing += 1
                    continue
                if head_txt == base_txt:
                    same += 1
                    continue
                if head_txt is None:
                    # The path was renamed or deleted between the two trees; there is no
                    # line to have drifted to.
                    missing += 1
                    continue
                moved += 1
                # How far did the first hunk move? A crude but honest proxy: search the
                # HEAD file for the base file's line at that position.
                base_lines = base_txt.splitlines()
                head_lines = head_txt.splitlines()
                start = starts[0]
                probe = base_lines[start - 1] if 0 < start <= len(base_lines) else ""
                if probe.strip():
                    try:
                        new = head_lines.index(probe) + 1
                        worst.append((abs(new - start), repo, path, start, new))
                    except ValueError:
                        worst.append((10**9, repo, path, start, -1))
        print(f"{repo:28s} instances={len(picked):4d}", flush=True)

    print(f"\nfiles graded: {total}")
    print(f"  identical in base and HEAD: {same:5d} ({100 * same / total:5.1f}%)")
    print(f"  changed between the two:    {moved:5d} ({100 * moved / total:5.1f}%)")
    print(f"  missing at base_commit:     {missing:5d} ({100 * missing / total:5.1f}%)")
    worst = [w for w in worst if w[0] > 20]
    worst.sort(reverse=True)
    if worst:
        print(f"\n  hunks that moved more than 20 lines: {len(worst)}")
        for drift, repo, path, old, new in worst[:10]:
            where = "gone" if new < 0 else f"now {new}"
            print(f"    {repo:24s} {path}: base L{old} -> {where}")


if __name__ == "__main__":
    main()
