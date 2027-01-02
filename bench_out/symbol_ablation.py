#!/usr/bin/env python3
"""Does symbol-level evidence separate the gold file from the rank-1 file?

The premise of a precision reranker on SWE-bench Full is that the top-10 holds
the gold and only the order is wrong: 431 of 2197 answerable cases keep it at
rank 2 or 3, and no exact tie decides any of them (a gold at rank 2 holds a
median of 0.885 of the rank-1 score). So the fix has to be a *signal*, not a
threshold.

This measures the cheapest candidate signal: `loc` fine mode already reports the
symbols each candidate defines, straight out of the index, so "the issue names a
function this file defines" is available for free. Two rules are scored, the
second being the IDF-restricted version that exists precisely because the first
one's weakness is generic names:

  1. `parts`      — a >=4 char word of an underscore/camel part of a defined
                    symbol name appears in the issue.
  2. `rare_parts` — same, but only parts occurring in <=2% of the repo's
                    symbol vocabulary. Generic `get`/`send`/`check` are
                    exactly the names the anti-monolith prior died on.

Both are scored over *every* row, and `only gold` minus `only top1` is the net
number of rank-1 slots the rule would flip. A rule that fires on both sides is
a coin flip and is reported as one.

Usage:
    python3 bench_out/symbol_ablation.py [--fine FILE] [--scored FILE] [--rebuild]

    --scored   eval JSONL from `eval_full_ram.py --save` (must carry `answerable`,
               `ranks_of_gold`, `top10_files`).
    --fine     cache of `loc` fine mode per instance; built on first run.
"""
import argparse
import collections
import concurrent.futures
import json
import os
import pathlib
import re
import subprocess
import sys

HOME = pathlib.Path.home()
BENCH = HOME / "scratch/zincos_bench"
DATA = BENCH / "data/full.json"
IDX_DIR = BENCH / "zinv3_head_idx"
DEFAULT_BIN = str(HOME / "Zincos/target/release/zincos")

LINE_RE = re.compile(r"^(\S+) -> (.*)$")
KIND_TOKENS = {"f", "C", "m", "t"}


def parse_fine(out):
    """`path -> f:name@line, ...` into {path: [symbol names]}."""
    per_path = {}
    for line in out.splitlines():
        m = LINE_RE.match(line)
        if not m:
            continue
        names = [n for n in re.findall(r"[a-zA-Z_][A-Za-z0-9_]*", m.group(2)) if n not in KIND_TOKENS]
        per_path[m.group(1)] = names
    return per_path


def name_parts(name):
    """Underscore and camelCase parts of a symbol name, 4 chars or longer."""
    return [p.lower() for p in re.split(r"_|(?<=[a-z])(?=[A-Z])", name) if len(p) >= 4]


def query_tokens(problem_statement):
    return {t.lower() for t in re.findall(r"[A-Za-z_][A-Za-z0-9_]{3,}", problem_statement)}


def build_fine(bin_path, rows, out_path):
    by_repo = collections.defaultdict(list)
    for r in rows:
        by_repo[r["repo"]].append(r)

    def one(repo):
        idx = str(IDX_DIR / repo.replace("/", "__"))
        local = []
        proc = subprocess.Popen(
            [bin_path, "serve", "-i", idx, "--stdio"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        )
        proc.stdin.write('{"cmd":"ping"}\n')
        proc.stdin.flush()
        proc.stdout.readline()
        for r in by_repo[repo]:
            req = json.dumps({"cmd": "loc", "q": r["problem_statement"], "n": 10, "coarse": False})
            proc.stdin.write(req + "\n")
            proc.stdin.flush()
            resp = json.loads(proc.stdout.readline())
            local.append({"instance_id": r["instance_id"], "out": resp.get("out", "")})
        proc.stdin.write('{"cmd":"quit"}\n')
        proc.stdin.flush()
        proc.wait()
        return local

    done = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=min(os.cpu_count() or 1, 6)) as ex:
        for chunk in ex.map(one, sorted(by_repo)):
            done.extend(chunk)
    with open(out_path, "w") as f:
        for row in done:
            f.write(json.dumps(row) + "\n")
    return done


def best_rank(row):
    ranks = [v for v in row["ranks_of_gold"] if v > 0]
    return min(ranks) if ranks else 999


def score_rule(name, rows, fine, data, rule):
    """Score one rule over every row where gold is at rank 2-3 and both sides are known."""
    tally = collections.Counter()
    for row in rows:
        if not (2 <= best_rank(row) <= 3):
            continue
        per_path = parse_fine(fine.get(row["instance_id"], ""))
        gold = [g for g in row["gold_files"] if g in per_path]
        top1 = row["top10_files"][0]
        if not gold or top1 not in per_path:
            continue
        qt = query_tokens(data[row["instance_id"]]["problem_statement"])
        g = rule(per_path[gold[0]], qt, row["repo"])
        t = rule(per_path[top1], qt, row["repo"])
        tally[("g" if g else "") + ("t" if t else "")] += 1
    only_gold, only_top1, both, neither = tally["g"], tally["t"], tally["gt"], tally[""]
    total = only_gold + only_top1 + both + neither
    if not total:
        print(f"{name}: no applicable rows")
        return
    fires = only_gold + only_top1 + both
    precision = only_gold / fires * 100 if fires else 0.0
    print(
        f"{name:12s} n={total:4d}  only_gold={only_gold:3d}  only_top1={only_top1:3d}  "
        f"both={both:3d}  neither={neither:3d}  net={only_gold - only_top1:+3d} "
        f"({(only_gold - only_top1) / total * 100:+.1f}pp @1)  precision={precision:.0f}%"
    )


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=DEFAULT_BIN)
    ap.add_argument("--scored", default="/tmp/scored.jsonl",
                    help="eval_full_ram.py --save output with scores")
    ap.add_argument("--fine", default="/tmp/fine2294.jsonl", help="cache of loc fine mode")
    ap.add_argument("--rebuild", action="store_true", help="ignore the fine-mode cache")
    args = ap.parse_args()

    scored_path = pathlib.Path(args.scored)
    if not scored_path.is_file():
        sys.exit(f"missing {scored_path}: run `python3 bench_out/eval_full_ram.py --save {scored_path}`")
    rows = [json.loads(l) for l in open(scored_path) if l.strip()]
    if "answerable" not in rows[0]:
        sys.exit("this eval predates the servability filter; re-run eval_full_ram.py")
    rows = [r for r in rows if r["answerable"]]
    data = {r["instance_id"]: r for r in json.loads(DATA.read_text())}

    fine_path = pathlib.Path(args.fine)
    if args.rebuild or not fine_path.is_file():
        print(f"building fine-mode dump for {len(data)} instances -> {fine_path}")
        fine_rows = build_fine(args.bin, [data[r["instance_id"]] for r in rows], fine_path)
    else:
        fine_rows = [json.loads(l) for l in open(fine_path) if l.strip()]
    fine = {r["instance_id"]: r["out"] for r in fine_rows}

    # Symbol vocabulary per repo, from the same fine dump: df of each name part.
    df = collections.defaultdict(collections.Counter)
    repos = collections.Counter()
    for row in rows:
        seen = set()
        for syms in parse_fine(fine.get(row["instance_id"], "")).values():
            for sym in syms:
                seen.update(name_parts(sym))
        for part in seen:
            df[row["repo"]][part] += 1
        repos[row["repo"]] += 1

    def naive(syms, qt, repo):
        return any(p in qt for s in syms for p in name_parts(s))

    def rare(syms, qt, repo):
        floor = max(1, repos[repo] // 50)
        return any(p in qt and df[repo][p] <= floor for s in syms for p in name_parts(s))

    print(f"gold at rank 2-3, both sides resolved ({len(rows)} answerable rows):")
    score_rule("parts", rows, fine, data, naive)
    score_rule("rare_parts", rows, fine, data, rare)


if __name__ == "__main__":
    main()
