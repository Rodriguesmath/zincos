#!/usr/bin/env python3
"""Ultra-fast ~4-5s SWE-bench Full 2294 evaluator over RAM-resident `zincos serve --stdio`.

Uses the 12 cached `HEAD` ZBND1 indexes (for rapid A/B hypothesis screening — NOT a
replacement for `run_local.py` exact base_commit runs when publishing official numbers).
"""
import argparse, collections, concurrent.futures, json, os, pathlib, re, subprocess, time

HOME = pathlib.Path.home()
DATA = HOME / "scratch/zincos_bench/data/full.json"
REPOS = HOME / "scratch/zincos_bench/repos"
IDX_DIR = HOME / "scratch/zincos_bench/zinv3_head_idx"
DEFAULT_BIN = str(HOME / "Zincos/target/release/zincos")
GOLD_RE = re.compile(r"^diff --git a/(.+?) b/", re.M)

NOISE_DIRS = {
    "tests", "testing", "test", "testutils", "mocks", "extern", "vendor",
    "_vendor", "vendored", "third_party", "3rdparty", "examples", "example",
    "doc", "docs", "benchmarks", "benchmark", "galleries", "gallery",
    "demos", "demo", "notebooks", "tutorials", "tutorial", "fixtures",
}


def is_cited(ps, gold_files):
    low = ps.lower()
    for g in gold_files:
        if g.lower() in low:
            return True
        fname = g.rsplit("/", 1)[-1].lower()
        if len(fname) >= 5 and fname in low:
            return True
        stem = fname.split(".", 1)[0]
        if len(stem) >= 4 and stem not in ("__init__", "index", "base", "core", "utils", "test", "main") and stem in low:
            return True
    return False


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=DEFAULT_BIN)
    ap.add_argument("--save", default=None, help="Optional JSONL output path")
    ap.add_argument("--rebuild", action="store_true", help="Force rebuild of all 12 ZBND1 indexes")
    ap.add_argument("--workers", type=int, default=min(os.cpu_count() or 1, 6), help="Parallel repo workers")
    args = ap.parse_args()

    IDX_DIR.mkdir(parents=True, exist_ok=True)
    rows = json.loads(DATA.read_text())
    by_repo = collections.defaultdict(list)
    for r in rows:
        by_repo[r["repo"]].append(r)

    # Ensure ZBND1 bundles exist for all 12 repos
    t_build = time.perf_counter()
    built = 0
    for repo in sorted(by_repo):
        slug = repo.replace("/", "__")
        idx = IDX_DIR / slug
        bnd = pathlib.Path(f"{idx}.bnd")
        if args.rebuild or not bnd.is_file():
            subprocess.run([args.bin, "b", str(REPOS / slug), "-o", str(idx)], check=True, capture_output=True)
            built += 1
    if built:
        print(f"Built {built} ZBND1 indexes in {time.perf_counter()-t_build:.2f}s")

    def eval_one_repo(repo):
        slug = repo.replace("/", "__")
        idx = str(IDX_DIR / slug)
        local_rows = []
        proc = subprocess.Popen([args.bin, "serve", "-i", idx, "--stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        proc.stdin.write('{"cmd":"ping"}\n')
        proc.stdin.flush()
        proc.stdout.readline()
        for r in by_repo[repo]:
            gold = sorted(set(GOLD_RE.findall(r["patch"])))
            req = json.dumps({"cmd": "loc", "q": r["problem_statement"], "n": 10, "coarse": True}) + "\n"
            proc.stdin.write(req)
            proc.stdin.flush()
            resp = json.loads(proc.stdout.readline())
            top = resp["out"].splitlines()[:10] if resp.get("ok") else []
            ranks = [top.index(g) + 1 if g in top else 0 for g in gold]
            local_rows.append({
                "instance_id": r["instance_id"],
                "repo": repo,
                "gold_files": gold,
                "top10_files": top,
                "ranks_of_gold": ranks,
                "cited_in_issue": is_cited(r["problem_statement"], gold),
                "latency_ms": resp.get("ms", 0.0),
            })
        proc.stdin.write('{"cmd":"quit"}\n')
        proc.stdin.flush()
        proc.wait()
        return local_rows

    t0 = time.perf_counter()
    out_rows = []
    repos_sorted = sorted(by_repo)
    if args.workers <= 1:
        for repo in repos_sorted:
            out_rows.extend(eval_one_repo(repo))
    else:
        with concurrent.futures.ThreadPoolExecutor(max_workers=args.workers) as ex:
            for batch in ex.map(eval_one_repo, repos_sorted):
                out_rows.extend(batch)

    wall = time.perf_counter() - t0
    if args.save:
        with open(args.save, "w") as f:
            for row in out_rows:
                f.write(json.dumps(row) + "\n")

    def best_rank(r):
        vals = [v for v in r["ranks_of_gold"] if v > 0]
        return min(vals) if vals else 999

    n = len(out_rows)
    a1 = sum(1 for r in out_rows if best_rank(r) <= 1) / n
    a5 = sum(1 for r in out_rows if best_rank(r) <= 5) / n
    a10 = sum(1 for r in out_rows if best_rank(r) <= 10) / n
    mrr = sum(1.0 / best_rank(r) if best_rank(r) <= 10 else 0.0 for r in out_rows) / n
    avg_q = sum(r["latency_ms"] for r in out_rows) / n
    print(f"=== FULL 2294 RAM EVAL (n={n}, wall={wall:.2f}s, srv_avg={avg_q:.2f}ms/q) ===")
    print(f"  Any@1={a1*100:.2f}%  Any@5={a5*100:.2f}%  Any@10={a10*100:.2f}%  MRR@10={mrr:.4f}")
    for tier, pred in (("cited", lambda r: r["cited_in_issue"]), ("uncited", lambda r: not r["cited_in_issue"])):
        sub = [r for r in out_rows if pred(r)]
        sn = len(sub)
        print(
            f"  tier={tier:7s} (n={sn:4d}): "
            f"@1={sum(1 for r in sub if best_rank(r)<=1)/sn*100:5.2f}%  "
            f"@5={sum(1 for r in sub if best_rank(r)<=5)/sn*100:5.2f}%  "
            f"@10={sum(1 for r in sub if best_rank(r)<=10)/sn*100:5.2f}%"
        )


if __name__ == "__main__":
    main()
