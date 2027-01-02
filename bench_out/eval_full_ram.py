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
    ap.add_argument("--n", type=int, default=10, help="Candidates requested per query (coverage/token frontier)")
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
            # `REPOS` holds bare clones (`--no-checkout`), so a rebuild from there indexes an
            # empty tree: twelve "corrupt index" servers and no warning. Refuse instead of
            # replacing a working index with nothing.
            tree = REPOS / slug
            files = subprocess.run(
                ["find", str(tree), "-type", "f"], capture_output=True, text=True
            ).stdout.splitlines()
            if len(files) < 10:
                raise SystemExit(
                    f"{tree} holds {len(files)} files: a bare clone cannot be indexed. "
                    "Check out the tree the index should describe, or drop --rebuild."
                )
            rc = subprocess.run(
                [args.bin, "b", str(tree), "-o", str(idx)], capture_output=True, text=True
            )
            if rc.returncode != 0:
                raise SystemExit(
                    f"index build failed for {tree}: {rc.stderr.strip()}\n"
                    "A bare clone has no source files; point REPOS at a checkout."
                )
            built += 1
    if built:
        print(f"Built {built} ZBND1 indexes in {time.perf_counter()-t_build:.2f}s")

    def indexed_gold(repo):
        """Gold paths that the HEAD index can actually serve, mapped to themselves.

        The screen indexes each repo at HEAD but grades against `a/` paths from
        `base_commit`. A file renamed between the two (sklearn turned `ridge.py`
        into `_ridge.py`) cannot be returned by *any* ranker, so scoring it as a
        miss measures the harness, not the tool. Presence is a plain substring
        test over the bundle: no false negatives, and a false positive would only
        count the case as answerable, which is the pessimistic direction.
        """
        bnd = pathlib.Path(f"{IDX_DIR / repo.replace('/', '__')}.bnd")
        golds = sorted({g for r in by_repo[repo] for g in GOLD_RE.findall(r["patch"])})
        if not bnd.is_file() or not golds:
            return set(golds)
        pat = subprocess.run(
            ["grep", "-aoF", "-f", "-", str(bnd)],
            input="\n".join(golds) + "\n", capture_output=True, text=True,
        ).stdout
        present = set(pat.splitlines())
        return {g for g in golds if g in present}

    def eval_one_repo(repo):
        slug = repo.replace("/", "__")
        idx = str(IDX_DIR / slug)
        servable = indexed_gold(repo)
        local_rows = []
        proc = subprocess.Popen([args.bin, "serve", "-i", idx, "--stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        proc.stdin.write('{"cmd":"ping"}\n')
        proc.stdin.flush()
        proc.stdout.readline()
        for r in by_repo[repo]:
            gold = sorted(set(GOLD_RE.findall(r["patch"])))
            req = json.dumps({"cmd": "loc", "q": r["problem_statement"], "n": args.n, "coarse": True, "scores": True}) + "\n"
            proc.stdin.write(req)
            proc.stdin.flush()
            resp = json.loads(proc.stdout.readline())
            lines = resp["out"].splitlines()[:args.n] if resp.get("ok") else []
            top, scores = [], []
            for l in lines:
                path, _, sc = l.partition("\t")
                top.append(path)
                try:
                    scores.append(float(sc))
                except ValueError:
                    scores.append(None)
            ranks = [top.index(g) + 1 if g in top else 0 for g in gold]
            local_rows.append({
                "instance_id": r["instance_id"],
                "repo": repo,
                "gold_files": gold,
                "top10_files": top,
                "top10_scores": scores,
                "ranks_of_gold": ranks,
                "servable_gold": sorted(g for g in gold if g in servable),
                "answerable": any(g in servable for g in gold),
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

    n_all = len(out_rows)
    out_rows = [r for r in out_rows if r["answerable"]]
    n = len(out_rows)
    a1 = sum(1 for r in out_rows if best_rank(r) <= 1) / n
    a5 = sum(1 for r in out_rows if best_rank(r) <= 5) / n
    a10 = sum(1 for r in out_rows if best_rank(r) <= 10) / n
    mrr = sum(1.0 / best_rank(r) if best_rank(r) <= 10 else 0.0 for r in out_rows) / n
    avg_q = sum(r["latency_ms"] for r in out_rows) / n
    print(f"=== FULL 2294 RAM EVAL (n={n} answerable, {n_all - n} unservable, wall={wall:.2f}s, srv_avg={avg_q:.2f}ms/q) ===")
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
