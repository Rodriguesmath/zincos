#!/usr/bin/env python3
"""Does the slice `brief` spends its budget on have a body in it?

`brief` prints one body per file: the symbol `loc` named that best matches the goal. When
that symbol is a newtype, a forward declaration or a one-line constant, the answer restates
the declaration the signature block above it already printed and the slice is spent. This
script counts how often that happens -- a `SLICE (file:line):` block shorter than four body
lines -- on real issue text, and how many bytes the answers take.

Usage:
    python3 bench_out/brief_slice_span.py --bin /tmp/zincos_after [--per-repo 12]
"""

import argparse
import json
import pathlib
import re
import subprocess
import tempfile

HOME = pathlib.Path.home()
BENCH = HOME / "scratch/zincos_bench"
DATA = BENCH / "data/full.json"
REPOS = BENCH / "repos"
WORKTREES = pathlib.Path("/tmp")  # `wt_<repo>` trees, made with git worktree add

SLICE_RE = re.compile(r"^SLICE \((.+?):(\d+)\):$")
SECTION_RE = re.compile(r"^(LOC:|SLICE |SIG|-- |AGG:|\[)")

# A body shorter than this says nothing the declaration did not.
MIN_BODY_LINES = 4


def index_for(bin_path, repo_dir):
    out = pathlib.Path(tempfile.mkdtemp(prefix="zss_")) / "t.idx"
    subprocess.run(
        [bin_path, "b", str(repo_dir), "-o", str(out), "-f"],
        check=True,
        capture_output=True,
        text=True,
    )
    return out, repo_dir


def slices_of(answer):
    """[(file, start_line, body_lines)] for every slice block in the answer."""
    out = []
    current = None
    body = 0
    for line in answer.splitlines():
        m = SLICE_RE.match(line)
        if m:
            if current:
                out.append((*current, body))
            current = (m.group(1), int(m.group(2)))
            body = 0
            continue
        if current is None:
            continue
        if SECTION_RE.match(line):
            out.append((*current, body))
            current = None
            continue
        if line.strip():
            body += 1
    if current:
        out.append((*current, body))
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default="target/release/zincos")
    ap.add_argument("--per-repo", type=int, default=12)
    ap.add_argument("--repos", default="sympy__sympy,django__django,pytest-dev__pytest")
    args = ap.parse_args()

    bin_path = str(pathlib.Path(args.bin).resolve())
    records = json.loads(DATA.read_text())
    by_repo = {}
    for rec in records:
        by_repo.setdefault(rec["repo"].replace("/", "__"), []).append(rec)

    total_slices = total_thin = total_bytes = 0
    for repo in args.repos.split(","):
        recs = by_repo.get(repo, [])[: args.per_repo]
        if not recs:
            print(f"{repo}: no instances")
            continue
        tree = WORKTREES / f"wt_{repo}"
        idx, repo_dir = index_for(bin_path, tree if tree.is_dir() else REPOS / repo)
        thin = got = nbytes = 0
        for rec in recs:
            goal = " ".join(rec["problem_statement"].split())[:200]
            proc = subprocess.run(
                [bin_path, "brief", goal, "-i", str(idx)],
                cwd=str(repo_dir),
                capture_output=True,
                text=True,
            )
            answer = proc.stdout
            nbytes += len(answer)
            for _, _, body in slices_of(answer):
                total_slices += 1
                got += 1
                if body < MIN_BODY_LINES:
                    thin += 1
                    total_thin += 1
        total_bytes += nbytes
        pct = (100.0 * thin / got) if got else 0.0
        print(f"{repo}: {len(recs)} queries, {got} slices, {thin} under {MIN_BODY_LINES} lines ({pct:.1f}%), {nbytes // max(len(recs), 1)} B/query")
    if total_slices:
        pct = 100.0 * total_thin / total_slices
        print(f"ALL: {total_slices} slices, {total_thin} under {MIN_BODY_LINES} lines ({pct:.1f}%)")


if __name__ == "__main__":
    main()
