import argparse
import json
import os
import re
import subprocess
import sys
import time

OUT_DIR = "/mnt/Dados/Projetos/zincos/bench_out"
DATA_DIR = os.path.join(OUT_DIR, "data")
BINS_DIR = os.path.join(OUT_DIR, "bins")
REPOS_DIR = "/tmp/swebench_canonical_repos"
IDX_DIR = "/tmp/swebench_canonical_idx"
IDX_PATH = os.path.join(IDX_DIR, "cur.idx")

NOISE_DIRS = {
    "tests", "testing", "test", "testutils", "mocks", "extern", "vendor",
    "_vendor", "vendored", "third_party", "3rdparty", "examples", "example",
    "doc", "docs", "benchmarks", "benchmark", "galleries", "gallery",
    "demos", "demo", "notebooks", "tutorials", "tutorial", "fixtures",
}

HOLDOUT_REPOS = {
    "matplotlib/matplotlib",
    "pytest-dev/pytest",
    "pydata/xarray",
    "pylint-dev/pylint",
}

GOLD_RE = re.compile(r"^diff --git a/(.+?) b/", re.M)


def is_noise_path(p):
    parts = p.split("/")
    for seg in parts[:-1]:
        if seg.lower() in NOISE_DIRS:
            return True
    last = parts[-1].lower()
    if last.endswith(".md") or last.startswith("test_") or last.startswith("mock_"):
        return True
    if any(k in last for k in ("changelog", ".stories.", ".test.", ".spec.")):
        return True
    return False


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


def ensure_repo(repo):
    os.makedirs(REPOS_DIR, exist_ok=True)
    d = os.path.join(REPOS_DIR, repo.replace("/", "__"))
    if not os.path.isdir(os.path.join(d, ".git")):
        subprocess.run(
            ["git", "clone", "--quiet", "--filter=blob:none", "--no-checkout", f"https://github.com/{repo}.git", d],
            check=True,
        )
    return d


def run_version(version, tasks, ver_ids, lite_ids, use_full_ps):
    binp = os.path.join(BINS_DIR, f"zincos_{version.replace('+', '_')}")
    if not os.path.isfile(binp):
        raise FileNotFoundError(binp)
    out_path = os.path.join(OUT_DIR, f"{version}.jsonl")
    done = set()
    if os.path.exists(out_path):
        with open(out_path) as f:
            for ln in f:
                if ln.strip():
                    done.add(json.loads(ln)["instance_id"])

    os.makedirs(IDX_DIR, exist_ok=True)
    env = {**os.environ, "ZINCOS_NO_GAIN": "1"}
    out_f = open(out_path, "a")
    t0_all = time.perf_counter()
    last_flush = t0_all
    prev_repo = None
    prev_commit = None
    processed = 0

    for idx, t in enumerate(tasks, 1):
        iid = t["instance_id"]
        if iid in done:
            continue
        repo = t["repo"]
        rd = ensure_repo(repo)
        cid = t["base_commit"]
        if repo != prev_repo or cid != prev_commit:
            subprocess.run(["git", "-C", rd, "checkout", "-q", "-f", cid], check=True)
            prev_repo = repo
            prev_commit = cid

        for suf in ("", ".inv", ".ninv", ".mtimes"):
            p = IDX_PATH + suf
            if os.path.exists(p):
                os.remove(p)

        t0 = time.perf_counter()
        subprocess.run([binp, "b", rd, "-o", IDX_PATH], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
        bld_ms = (time.perf_counter() - t0) * 1000.0
        inv_bytes = os.path.getsize(IDX_PATH + ".inv") if os.path.exists(IDX_PATH + ".inv") else 0

        ps = t["problem_statement"]
        query = ps if use_full_ps else " ".join(re.findall(r"[A-Za-z_][A-Za-z0-9_]{2,}", ps[:600])[:24])
        t1 = time.perf_counter()
        out = subprocess.check_output([binp, "loc", query, "-i", IDX_PATH, "-n", "10", "--coarse"], env=env, text=True)
        q_ms = (time.perf_counter() - t1) * 1000.0
        top10 = [ln.strip() for ln in out.splitlines() if ln.strip() and ln.strip() != "0hit"][:10]
        gold = sorted(set(GOLD_RE.findall(t["patch"])))
        ranks = [top10.index(g) + 1 if g in top10 else None for g in gold]

        rec = {
            "instance_id": iid,
            "repo": repo,
            "split_flags": {
                "verified": iid in ver_ids,
                "lite": iid in lite_ids,
                "holdout_repo_20": repo in HOLDOUT_REPOS,
            },
            "gold_files": gold,
            "top10_files": top10,
            "ranks_of_gold": ranks,
            "cited_in_issue": is_cited(ps, gold),
            "gold_in_noise": any(is_noise_path(g) for g in gold),
            "latency_ms": round(q_ms, 2),
            "build_ms": round(bld_ms, 1),
            "inv_bytes": inv_bytes,
        }
        out_f.write(json.dumps(rec) + "\n")
        processed += 1
        now = time.perf_counter()
        if (now - last_flush) >= 5.0 or idx == len(tasks):
            out_f.flush()
            last_flush = now
        if processed % 100 == 0 or idx == len(tasks):
            el = now - t0_all
            print(f"[{version}] {idx}/{len(tasks)} done={len(done)+processed} repo={repo} elapsed={el:.1f}s", flush=True)

    out_f.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--versions", nargs="+", required=True)
    ap.add_argument("--limit", type=int, default=0)
    ap.add_argument("--full-ps", action="store_true")
    args = ap.parse_args()

    tasks = json.load(open(os.path.join(DATA_DIR, "full.json")))
    splits = json.load(open(os.path.join(DATA_DIR, "splits.json")))
    ver_ids = set(splits["verified_ids"])
    lite_ids = set(splits["lite_ids"])
    if args.limit > 0:
        import random
        rng = random.Random(42)
        pool = [t for t in tasks if t["instance_id"] in ver_ids]
        tasks = sorted(rng.sample(pool, min(args.limit, len(pool))), key=lambda t: (t["repo"], t.get("created_at", ""), t["base_commit"]))

    for v in args.versions:
        use_full = args.full_ps and v.startswith("v1.2")
        run_version(v, tasks, ver_ids, lite_ids, use_full)


if __name__ == "__main__":
    main()
