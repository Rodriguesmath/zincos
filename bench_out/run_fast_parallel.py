import collections
import concurrent.futures
import json
import os
import re
import subprocess
import threading
import time

OUT_DIR = "/mnt/Dados/Projetos/zincos/bench_out"
DATA_DIR = os.path.join(OUT_DIR, "data")
BINS_DIR = os.path.join(OUT_DIR, "bins")
REPOS_DIR = "/tmp/swebench_canonical_repos"
IDX_DIR = "/tmp/swebench_canonical_idx"

BIN_E3 = os.path.join(BINS_DIR, "zincos_e3adbe0")
BIN_6D8 = os.path.join(BINS_DIR, "zincos_6d8e74a")
OUT_E3 = os.path.join(OUT_DIR, "e3adbe0.jsonl")
OUT_6D8 = os.path.join(OUT_DIR, "6d8e74a.jsonl")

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
TOK_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]{2,}")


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


def load_done(path):
    s = set()
    if os.path.exists(path):
        with open(path) as f:
            for ln in f:
                if ln.strip():
                    s.add(json.loads(ln)["instance_id"])
    return s


def ensure_repo(repo):
    d = os.path.join(REPOS_DIR, repo.replace("/", "__"))
    if not os.path.isdir(os.path.join(d, ".git")):
        subprocess.run(
            ["git", "clone", "--quiet", "--filter=blob:none", "--no-checkout", f"https://github.com/{repo}.git", d],
            check=True,
        )
    return d


def main():
    os.makedirs(REPOS_DIR, exist_ok=True)
    os.makedirs(IDX_DIR, exist_ok=True)
    tasks = json.load(open(os.path.join(DATA_DIR, "full.json")))
    splits = json.load(open(os.path.join(DATA_DIR, "splits.json")))
    ver_ids = set(splits["verified_ids"])
    lite_ids = set(splits["lite_ids"])

    done_e3 = load_done(OUT_E3)
    done_6d8 = load_done(OUT_6D8)
    print(f"Resuming: e3adbe0={len(done_e3)}/2294, 6d8e74a={len(done_6d8)}/2294", flush=True)

    by_repo = collections.defaultdict(list)
    for t in tasks:
        iid = t["instance_id"]
        if iid not in done_e3 or iid not in done_6d8:
            by_repo[t["repo"]].append(t)

    lock = threading.Lock()
    f_e3 = open(OUT_E3, "a")
    f_6d8 = open(OUT_6D8, "a")
    last_flush = [time.perf_counter()]
    env = {**os.environ, "ZINCOS_NO_GAIN": "1"}
    t_start = time.perf_counter()

    def write_rec(fh, rec):
        line = json.dumps(rec) + "\n"
        with lock:
            fh.write(line)
            now = time.perf_counter()
            if now - last_flush[0] >= 5.0:
                f_e3.flush()
                f_6d8.flush()
                last_flush[0] = now

    def process_repo(repo_items):
        repo, items = repo_items
        rd = ensure_repo(repo)
        idx = os.path.join(IDX_DIR, f"{repo.replace('/', '__')}.idx")
        prev_cid = None
        for t in items:
            iid = t["instance_id"]
            need_e3 = iid not in done_e3
            need_6d8 = iid not in done_6d8
            if not need_e3 and not need_6d8:
                continue
            cid = t["base_commit"]
            if cid != prev_cid:
                subprocess.run(
                    ["git", "-c", "advice.detachedHead=false", "-C", rd, "checkout", "-q", "-f", cid],
                    check=True,
                )
                prev_cid = cid
                for suf in ("", ".inv", ".ninv", ".mtimes"):
                    p = idx + suf
                    if os.path.exists(p):
                        os.remove(p)
                t0 = time.perf_counter()
                subprocess.run([BIN_6D8, "b", rd, "-o", idx], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True)
                bld_ms = (time.perf_counter() - t0) * 1000.0
                inv_b = os.path.getsize(idx + ".inv") if os.path.exists(idx + ".inv") else 0
            else:
                bld_ms = 0.0
                inv_b = os.path.getsize(idx + ".inv") if os.path.exists(idx + ".inv") else 0

            ps = t["problem_statement"]
            query = " ".join(TOK_RE.findall(ps[:600])[:24])
            gold = sorted(set(GOLD_RE.findall(t["patch"])))
            cited = is_cited(ps, gold)
            gnoise = any(is_noise_path(g) for g in gold)
            flags = {
                "verified": iid in ver_ids,
                "lite": iid in lite_ids,
                "holdout_repo_20": repo in HOLDOUT_REPOS,
            }

            if need_e3:
                t1 = time.perf_counter()
                out = subprocess.check_output([BIN_E3, "loc", query, "-i", idx, "-n", "10", "--coarse"], env=env, text=True)
                qm = (time.perf_counter() - t1) * 1000.0
                top10 = [ln.strip() for ln in out.splitlines() if ln.strip() and ln.strip() != "0hit"][:10]
                write_rec(f_e3, {
                    "instance_id": iid, "repo": repo, "split_flags": flags,
                    "gold_files": gold, "top10_files": top10,
                    "ranks_of_gold": [top10.index(g) + 1 if g in top10 else None for g in gold],
                    "cited_in_issue": cited, "gold_in_noise": gnoise,
                    "latency_ms": round(qm, 2), "build_ms": round(bld_ms, 1), "inv_bytes": inv_b,
                })
                done_e3.add(iid)

            if need_6d8:
                t1 = time.perf_counter()
                out = subprocess.check_output([BIN_6D8, "loc", query, "-i", idx, "-n", "10", "--coarse"], env=env, text=True)
                qm = (time.perf_counter() - t1) * 1000.0
                top10 = [ln.strip() for ln in out.splitlines() if ln.strip() and ln.strip() != "0hit"][:10]
                write_rec(f_6d8, {
                    "instance_id": iid, "repo": repo, "split_flags": flags,
                    "gold_files": gold, "top10_files": top10,
                    "ranks_of_gold": [top10.index(g) + 1 if g in top10 else None for g in gold],
                    "cited_in_issue": cited, "gold_in_noise": gnoise,
                    "latency_ms": round(qm, 2), "build_ms": round(bld_ms, 1), "inv_bytes": inv_b,
                })
                done_6d8.add(iid)

        for suf in ("", ".inv", ".ninv", ".mtimes"):
            p = idx + suf
            if os.path.exists(p):
                os.remove(p)
        print(f"FINISHED repo={repo} ({len(items)} items) elapsed={time.perf_counter()-t_start:.1f}s", flush=True)

    # Start largest repos first for optimal load balancing across 4 workers
    ordered = sorted(by_repo.items(), key=lambda kv: -len(kv[1]))
    with concurrent.futures.ThreadPoolExecutor(max_workers=4) as ex:
        list(ex.map(process_repo, ordered))

    f_e3.flush()
    f_6d8.flush()
    f_e3.close()
    f_6d8.close()
    print(f"ALL DONE elapsed={time.perf_counter()-t_start:.1f}s | e3={len(done_e3)} 6d8={len(done_6d8)}", flush=True)


if __name__ == "__main__":
    main()
