#!/usr/bin/env python3
"""Quick demo: token budget to reach working context, with vs without zincos.

Per DeepSWE task (official corpus):
- WITHOUT: agent must read the raw content of the gold files (what the reference
  solution touches) to know where/what to work on.
- WITH:    zincos `loc` output (paths) + `sig` of the same gold files (signatures,
  no bodies) — the AI-compact entry point.
Tokens estimated at ~4 chars/token (conservative for code/text).
"""
import json, os, random, re, subprocess, shutil, time, tomllib

HOME = os.path.expanduser("~")
REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
BASE = os.environ.get("DEEPSWE_DIR", os.path.join(HOME, "scratch", "deep-swe"))
ZINCOS = os.environ.get("ZINCOS_BIN", os.path.join(REPO_ROOT, "target", "release", "zincos"))
REPOS = os.path.join(BASE, "zincos_bench_repos")
OUT = "token_demo.jsonl"
GOLD_RE = re.compile(r"^diff --git a/(.+?) b/", re.M)

def sh(cmd, cwd=None, timeout=900, env=None):
    return subprocess.run(cmd, cwd=cwd, timeout=timeout, capture_output=True, text=True, env=env)

def toks(s):
    return max(1, len(s) // 4)

# amostra estratificada: 4 por linguagem
by_lang = {}
for t in sorted(os.listdir(os.path.join(BASE, "tasks"))):
    p = os.path.join(BASE, "tasks", t, "task.toml")
    if not os.path.exists(p):
        continue
    m = tomllib.load(open(p, "rb"))["metadata"]
    by_lang.setdefault(m["language"], []).append(t)
rng = random.Random(42)
sample = []
for lang, ids in sorted(by_lang.items()):
    rng.shuffle(ids)
    sample.extend(ids[:4])
print(f"amostra: {len(sample)} tasks ({', '.join(t.split('-')[0] for t in sample[:5])}...)")

env = {**os.environ, "ZINCOS_NO_GAIN": "1"}
outf = open(OUT, "w")
for i, t in enumerate(sample, 1):
    d = os.path.join(BASE, "tasks", t)
    m = tomllib.load(open(os.path.join(d, "task.toml"), "rb"))["metadata"]
    instr = open(os.path.join(d, "instruction.md"), encoding="utf-8", errors="replace").read()
    gold = sorted(set(GOLD_RE.findall(open(os.path.join(d, "solution", "solution.patch"),
                                          encoding="utf-8", errors="replace").read())))
    rd = os.path.join(REPOS, t)
    try:
        if not os.path.isdir(os.path.join(rd, ".git")):
            sh(["git", "clone", "--quiet", "--filter=blob:none", "--no-checkout", m["repository_url"], rd])
        sh(["git", "-C", rd, "checkout", "-q", "-f", m["base_commit_hash"]])

        # WITHOUT: raw content of gold files (irreducible read once you know where)
        raw_chars = 0
        for g in gold:
            fp = os.path.join(rd, g)
            if os.path.isfile(fp):
                raw_chars += os.path.getsize(fp)

        # WITH: zincos loc (full instruction, product mode) + sig of gold files
        idx = os.path.join(rd, ".zdemo.idx")
        sh([ZINCOS, "b", rd, "-o", idx], env=env)
        loc = sh([ZINCOS, "loc", instr, "-i", idx, "-n", "10", "--coarse", "--cascade", "50"], env=env)
        top = [l.strip() for l in loc.stdout.splitlines() if l.strip() and not l.strip().startswith("zconf=") and l.strip() != "0hit"]
        gold_in_top10 = [g for g in gold if g in top[:10]]

        sig_args = [ZINCOS, "sig"] + [os.path.join(rd, g) for g in gold if os.path.isfile(os.path.join(rd, g))]
        sig = sh(sig_args, timeout=300)
        sig_chars = len(sig.stdout)

        rec = {
            "id": t, "lang": m["language"], "n_gold": len(gold),
            "raw_tok": raw_chars // 4,
            "loc_tok": toks(loc.stdout),
            "sig_tok": sig_chars // 4,
            "zincos_tok": toks(loc.stdout) + sig_chars // 4,
            "gold_in_top10": len(gold_in_top10), "gold_in_top50": len([g for g in gold if g in top]),
            "list_len": len(top),
        }
        outf.write(json.dumps(rec) + "\n")
        outf.flush()
        print(f"[{i}/{len(sample)}] {t} ({m['language']}): raw={rec['raw_tok']}tok zincos={rec['zincos_tok']}tok "
              f"({rec['zincos_tok']/max(1,rec['raw_tok'])*100:.1f}%) loc@10={rec['gold_in_top10']}/{rec['n_gold']}", flush=True)
    finally:
        shutil.rmtree(rd, ignore_errors=True)
outf.close()
print("DONE")
