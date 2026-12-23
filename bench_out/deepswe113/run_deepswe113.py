#!/usr/bin/env python3
"""Zincos isolated localization benchmark on the DeepSWE-113 corpus.

Rules (borrowed from DeepSWE task definitions, unchanged):
- query  = the task's instruction.md (the exact prompt the agent sees)
- gold   = files touched by solution/solution.patch (reference solution)
- repo   = repository_url checked out at base_commit_hash

Arms (per task, same clone):
- CUR: current zincos, full instruction, `loc -n 10 --coarse --cascade 50 --conf`
- OLD: 6d8e74a-era zincos, canonical 24-tokens-of-600 protocol, `loc -n 10 --coarse`
"""
import json, os, re, shutil, subprocess, sys, time, tomllib

HOME = os.path.expanduser("~")
REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
BASE = os.environ.get("DEEPSWE_DIR", os.path.join(HOME, "scratch", "deep-swe"))
TASKS = os.path.join(BASE, "tasks")
REPOS = os.path.join(BASE, "zincos_bench_repos")
OUT = os.path.join(BASE, "zincos_bench_out")
IDX = os.path.join(OUT, "idx")
BIN_CUR = os.environ.get("ZINCOS_BIN", os.path.join(REPO_ROOT, "target", "release", "zincos"))
BIN_OLD = os.environ.get("ZINCOS_OLD_BIN", os.path.join(HOME, "scratch", "zincos_bench", "bins", "zincos_main"))

GOLD_RE = re.compile(r"^diff --git a/(.+?) b/", re.M)
TOK_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]{2,}")

os.makedirs(REPOS, exist_ok=True)
os.makedirs(OUT, exist_ok=True)
os.makedirs(IDX, exist_ok=True)


def get_tasks(only=None):
    out = []
    for t in sorted(os.listdir(TASKS)):
        d = os.path.join(TASKS, t)
        cfg_p = os.path.join(d, "task.toml")
        if not os.path.isdir(d) or not os.path.exists(cfg_p):
            continue
        cfg = tomllib.load(open(cfg_p, "rb"))
        if only and t not in only:
            continue
        out.append({
            "id": t,
            "lang": cfg["metadata"].get("language", "?"),
            "category": cfg["metadata"].get("category", "?"),
            "repo_url": cfg["metadata"]["repository_url"],
            "base": cfg["metadata"]["base_commit_hash"],
            "instruction": open(os.path.join(d, "instruction.md"), encoding="utf-8", errors="replace").read(),
            "gold": sorted(set(GOLD_RE.findall(
                open(os.path.join(d, "solution", "solution.patch"), encoding="utf-8", errors="replace").read()))),
        })
    return out


def sh(cmd, cwd=None, timeout=600, check=True, env=None):
    return subprocess.run(cmd, shell=isinstance(cmd, str), cwd=cwd, timeout=timeout,
                          check=check, capture_output=True, text=True, env=env)


def main():
    only = set(sys.argv[1:]) or None
    tasks = get_tasks(only)
    out_path = os.path.join(OUT, "results.jsonl")
    done = set()
    if os.path.exists(out_path):
        for ln in open(out_path):
            if ln.strip():
                done.add(json.loads(ln)["id"])
    outf = open(out_path, "a")
    env = {**os.environ, "ZINCOS_NO_GAIN": "1"}

    for i, t in enumerate(tasks, 1):
        if t["id"] in done:
            continue
        rd = os.path.join(REPOS, t["id"])
        t0 = time.perf_counter()
        try:
            if not os.path.isdir(os.path.join(rd, ".git")):
                sh(["git", "clone", "--quiet", "--filter=blob:none", "--no-checkout", t["repo_url"], rd], timeout=900)
            sh(["git", "-C", rd, "checkout", "-q", "-f", t["base"]], timeout=900)

            idx = os.path.join(IDX, t["id"])
            for suf in ("", ".inv", ".ninv", ".mtimes"):
                p = idx + suf
                if os.path.exists(p):
                    os.remove(p)

            rec = {"id": t["id"], "lang": t["lang"], "category": t["category"],
                   "repo": t["repo_url"], "gold": t["gold"], "n_gold": len(t["gold"])}

            for arm, binp, query, extra in (
                ("cur", BIN_CUR, t["instruction"], ["--cascade", "50", "--conf"]),
                ("old", BIN_OLD, " ".join(TOK_RE.findall(t["instruction"][:600])[:24]), []),
            ):
                sh([binp, "b", rd, "-o", idx], env=env, timeout=900)
                t1 = time.perf_counter()
                r = sh([binp, "loc", query, "-i", idx, "-n", "10", "--coarse"] + extra, env=env, timeout=300)
                q_ms = (time.perf_counter() - t1) * 1000
                lines = [l.strip() for l in r.stdout.splitlines() if l.strip() and l.strip() != "0hit"]
                conf = None
                if lines and lines[0].startswith("zconf="):
                    conf = [float(x) for x in lines[0][6:].split(":")]
                    lines = lines[1:]
                rec[arm] = {"top": lines[:50], "conf": conf, "q_ms": round(q_ms, 2)}
                if arm == "cur":
                    rec["cur"]["top10"] = lines[:10]

            rec["clone_ms"] = round((time.perf_counter() - t0) * 1000)
            outf.write(json.dumps(rec) + "\n")
            outf.flush()
            print(f"[{i}/{len(tasks)}] {t['id']} ({t['lang']}) gold={rec['n_gold']} ok", flush=True)
        except Exception as e:
            outf.write(json.dumps({"id": t["id"], "error": str(e)[:300]}) + "\n")
            outf.flush()
            print(f"[{i}/{len(tasks)}] {t['id']} ERRO: {str(e)[:120]}", flush=True)
        finally:
            shutil.rmtree(rd, ignore_errors=True)
    outf.close()
    print("DONE")


if __name__ == "__main__":
    main()
