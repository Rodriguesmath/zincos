#!/usr/bin/env python3
"""Is the graded tree the indexed tree?

Every number this project publishes grades a `base_commit` patch against the index in
`zinv3_head_idx/`. Nothing ever asserted that the two trees hold the same file, and one
spot check says they do not: the index reports `C:Session@324` and `f:session@759` for
`requests/sessions.py`, while that file at `base_commit` is 408 lines with `Session` at
141. If that generalizes, every anchor number grades a tree the issue never described.

The comparison only uses what both sides can name: the index prints the five most
*relevant* symbols of a file rather than its first five, so a difference in the set is
expected and only a difference in the *line of the same name* means the trees differ.

Usage:
    python3 bench_out/index_alignment.py [--bin PATH] [--per-repo N]
"""

import argparse
import collections
import json
import pathlib
import re
import subprocess
import tempfile

HOME = pathlib.Path.home()
BENCH = HOME / "scratch/zincos_bench"
DATA = BENCH / "data/full.json"
IDX_DIR = BENCH / "zinv3_head_idx"
REPOS = BENCH / "repos"
DEFAULT_BIN = str(HOME / "Zincos/target/release/zincos")

FILE_RE = re.compile(r"^diff --git a/(.+?) b/", re.M)
SYM_RE = re.compile(r"(?:([A-Za-z]):)?([A-Za-z_]\w*)@(\d+)")
SIG_RE = re.compile(r"L(\d+)(?:-\d+)?:([A-Za-z]): .*?(\w+)\s*[<(]")


def git(d, *args, check=True):
    return subprocess.run(["git", "-C", str(d), *args], capture_output=True, text=True, check=check)


def ensure(repo, base):
    d = REPOS / repo.replace("/", "__")
    if not (d / ".git").is_dir():
        REPOS.mkdir(parents=True, exist_ok=True)
        subprocess.run(
            ["git", "clone", "--quiet", "--filter=blob:none", "--no-checkout",
             f"https://github.com/{repo}.git", str(d)],
            check=True,
        )
    if git(d, "cat-file", "-e", f"{base}^{{commit}}", check=False).returncode != 0:
        git(d, "fetch", "--quiet", "--filter=blob:none", "origin", base, check=False)
    return d


def base_symbols(repo_dir, base, path, bin_path, tmp):
    """`{name: line}` for one file at `base_commit`, read by the same scanner the tool uses."""
    r = git(repo_dir, "show", f"{base}:{path}", check=False)
    if r.returncode != 0:
        return None
    dst = pathlib.Path(tmp) / pathlib.Path(path).name
    dst.write_text(r.stdout)
    # `sig` resolves paths against a repository root and refuses anything outside one, so
    # the scratch directory has to look like the workspace it is standing in for.
    subprocess.run(["git", "init", "-q", tmp], check=False)
    sig = subprocess.run([bin_path, "sig", str(dst)], capture_output=True, text=True).stdout
    out = {}
    for line in sig.splitlines()[1:]:
        m = SIG_RE.match(line)
        if m:
            out.setdefault(m.group(3), int(m.group(1)))
    return out


def indexed_symbols(bin_path, idx, query, path, n=20):
    out = subprocess.run(
        [bin_path, "loc", query, "-i", str(idx), "-n", str(n)], capture_output=True, text=True
    ).stdout
    for line in out.splitlines():
        head, _, tail = line.partition(" -> ")
        if head.strip() == path:
            return [(m[1], int(m[2])) for m in SYM_RE.findall(tail)]
    return []


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=DEFAULT_BIN)
    ap.add_argument("--per-repo", type=int, default=1)
    args = ap.parse_args()

    rows = json.loads(DATA.read_text())
    by_repo = collections.defaultdict(list)
    for r in rows:
        by_repo[r["repo"]].append(r)

    print(f"{'repo':26s} {'instance':24s} {'shared':>7s} {'same line':>10s}  verdict")
    print("-" * 96)
    agree = disagree = 0
    for repo, instances in sorted(by_repo.items()):
        idx = IDX_DIR / repo.replace("/", "__")
        if not idx.with_suffix(".bnd").is_file():
            print(f"{repo:26s} {'-':24s} {'':>7s} {'':>10s}  no index")
            continue
        for inst in instances[: args.per_repo]:
            paths = list(dict.fromkeys(FILE_RE.findall(inst["patch"])))
            if not paths:
                continue
            path = paths[0]
            d = ensure(repo, inst["base_commit"])
            with tempfile.TemporaryDirectory() as tmp:
                base = base_symbols(d, inst["base_commit"], path, args.bin, tmp)
                if base is None:
                    print(f"{repo:26s} {inst['instance_id'][:24]:24s} {'':>7s} {'':>10s}  missing at base")
                    continue
                query = pathlib.Path(path).stem.replace("_", " ") + " " + " ".join(
                    list(base)[:2]
                )
                idx_syms = indexed_symbols(args.bin, idx, query, path)
                shared = [(n, ln, base[n]) for n, ln in idx_syms if n in base]
                same = [s for s in shared if s[1] == s[2]]
                if not shared:
                    verdict = "no shared symbol"
                elif len(same) == len(shared):
                    verdict = "ALIGNED"
                    agree += 1
                else:
                    drift = ", ".join(f"{n}:{a}->{b}" for n, a, b in (shared[:2]))
                    verdict = f"MISALIGNED ({drift})"
                    disagree += 1
                print(
                    f"{repo:26s} {inst['instance_id'][:24]:24s} {len(shared):7d} "
                    f"{len(same):10d}  {verdict}"
                )

    print(f"\naligned: {agree}   misaligned: {disagree}")
    if disagree:
        print("a misaligned index grades a tree the issue never described")


if __name__ == "__main__":
    main()
