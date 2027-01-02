#!/usr/bin/env python3
"""H172: ablation of path priors on a saved SWE-bench eval file.

Reads the JSONL written by `eval_full_ram.py --save`, replays a family of
reordering rules over the stored top-10 lists, and prints Any@1/5/10 + MRR@10
for each. Purpose: keep ranking ideas falsifiable. A rule that only counts its
own gains and never its losses looks like +2pp and delivers -3pp.

    python3 bench_out/prior_ablation.py --cases /tmp/ab.jsonl
    python3 bench_out/prior_ablation.py --cases /tmp/ab.jsonl \
        --data ~/scratch/zincos_bench/data/full.json

Every rule is evaluated over every row: rows the rule does not touch keep the
baseline order, so the deltas are comparable and a rule cannot look good by
being measured only on the subset where it fired.
"""
import argparse
import collections
import json
import os
import re
import sys

# Basenames that look like a module entry point rather than a unit of work.
GENERIC = {
    "main", "lib", "mod", "__init__", "__main__", "index", "utils", "util",
    "base", "core", "common", "helpers", "helper", "constants", "const",
    "types", "config", "settings", "setup", "errors", "exceptions",
    "globals", "app", "run", "cli",
}
STOP = set(
    """the a an and or of to in for on with is are was were be been being this that these
    those it its from by as at into if then than which who whom what when where how all any
    both each few more most other some such no nor not only own same so too very can will
    just should now""".split()
)
RULES = [
    "baseline",
    "R1 demote generic top1 one slot",
    "R2 demote generic top1 to end",
    "R3 demote generic top1 if its dir is not cited",
    "R4 sibling-first",
    "R5 deepest-first",
    "R6 promote stem in query",
    "R7 promote cited parent dir",
]


def best_rank(ranks):
    # `eval_full_ram.py` writes 0 for "absent", older saved files write null.
    vals = [v for v in ranks if isinstance(v, int) and v > 0]
    return min(vals) if vals else 999


def stem(path):
    return path.rsplit("/", 1)[-1].split(".", 1)[0].lower()


def parent(path):
    return path.rsplit("/", 1)[0] if "/" in path else ""


def dirname_of(path):
    return path.rsplit("/", 2)[-2].lower() if path.count("/") >= 1 else ""


def apply_rule(name, top, qtok):
    if name == "baseline" or not top:
        return top
    generic_top1 = stem(top[0]) in GENERIC
    if name.startswith("R1 "):
        return [top[1], top[0]] + top[2:] if generic_top1 and len(top) > 1 else top
    if name.startswith("R2 "):
        return top[1:] + [top[0]] if generic_top1 else top
    if name.startswith("R3 "):
        if not generic_top1 or dirname_of(top[0]) in qtok:
            return top
        return top[1:] + [top[0]]
    if name.startswith("R4 "):
        dd = parent(top[0])
        return [p for p in top if parent(p) == dd] + [p for p in top if parent(p) != dd]
    if name.startswith("R5 "):
        return sorted(top, key=lambda p: -p.count("/"))
    if name.startswith("R6 "):
        return [p for p in top if stem(p) in qtok] + [p for p in top if stem(p) not in qtok]
    if name.startswith("R7 "):
        return sorted(top, key=lambda p: 0 if dirname_of(p) in qtok else 1)
    return top


def query_tokens(data_path, rows):
    if not data_path:
        return {}
    by_id = {r["instance_id"]: r for r in json.loads(open(data_path).read())}
    out = {}
    for r in rows:
        src = by_id.get(r["instance_id"])
        if not src:
            continue
        toks = re.findall(r"[a-z_][a-z0-9_]*", src["problem_statement"].lower())
        out[r["instance_id"]] = {t for t in toks if t not in STOP and len(t) >= 4}
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cases", required=True, help="JSONL saved by eval_full_ram.py --save")
    ap.add_argument("--data", default=None, help="SWE-bench full.json, for query-dependent rules")
    args = ap.parse_args()

    rows = [json.loads(l) for l in open(args.cases) if l.strip()]
    if not rows:
        sys.exit(f"no rows in {args.cases}")
    qmap = query_tokens(args.data, rows)
    n = len(rows)

    acc = collections.defaultdict(lambda: [0, 0, 0, 0.0])  # @1, @5, @10, mrr
    generica = []  # rows whose top-1 is a generic basename
    for r in rows:
        top = (r.get("top10_files") or [])[:10]
        gold = r.get("gold_files") or []
        qtok = qmap.get(r["instance_id"], set())
        if top and stem(top[0]) in GENERIC:
            generica.append(r)
        for name in RULES:
            if name.startswith(("R6 ", "R7 ")) and not qtok:
                continue
            new = apply_rule(name, top, qtok)
            ranks = [new.index(g) + 1 if g in new else 0 for g in gold]
            b = best_rank(ranks)
            a = acc[name]
            a[0] += b <= 1
            a[1] += b <= 5
            a[2] += b <= 10
            a[3] += 1.0 / b if b <= 10 else 0.0

    gen_right = sum(1 for r in generica if best_rank(r.get("ranks_of_gold") or []) == 1)
    print(f"=== prior ablation ({os.path.basename(args.cases)}, n={n}) ===")
    print(f"generic top-1: {len(generica)} ({100 * len(generica) / n:.2f}%), "
          f"correct {gen_right}, wrong {len(generica) - gen_right}")

    base = acc["baseline"]
    print(f"\n{'rule':38s} {'Any@1':>7s} {'d@1':>8s} {'Any@5':>7s} {'Any@10':>7s} {'MRR':>7s} {'dMRR':>8s}")
    for name in sorted(acc, key=lambda k: (-acc[k][0], k)):
        a = acc[name]
        print(f"{name:38s} {100 * a[0] / n:6.2f}% {100 * (a[0] - base[0]) / n:+7.2f}% "
              f"{100 * a[1] / n:6.2f}% {100 * a[2] / n:6.2f}% "
              f"{a[3] / n:7.4f} {(a[3] - base[3]) / n:+8.4f}")

    losers = [k for k in acc if k != "baseline" and acc[k][0] <= base[0]]
    print(f"\n{len(losers)}/{len(acc) - 1} rules fail to beat the baseline on Any@1.")
    print("Demoting a generic top-1 pays for the cases where that file was the answer.")


if __name__ == "__main__":
    main()
