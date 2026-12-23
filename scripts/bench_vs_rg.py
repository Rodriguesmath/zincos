#!/usr/bin/env python3
"""Scientifically validated head-to-head benchmark: Zincos v1.5.0 vs ripgrep (rg).

Up to `--per-repo` stratified tasks across all 12 SWE-bench repositories (fixed seed,
all gold files verified present at HEAD). Computes:
  - Retrieval accuracy: Any@1/3/5/10, MRR@10, paired exact two-sided McNemar p-values
  - Latency: mean, median, p90 ms/query (`zincos serve --stdio` RAM vs `rg -c`)
  - Token economics (both `chars/4` and code-aware regex BPE-proxy):
      * Discovery only (`rg -c` list vs `zincos loc -n 10 --coarse`)
      * Full entry (`rg -c` list + top-3 raw vs `zincos loc + sig --compact` top-3)
      * Oracle (`gold` raw vs `gold sig --compact`)
      * Paired Wilcoxon signed-rank test + 10,000-resample bootstrap 95% CI on median savings
      * Effective tokens per successful Hit@3 (`total_tokens / hits@3`)
      * Illustrative cost per 1,000 tasks at $3.00 / 1M input tokens
"""
import argparse, collections, json, math, pathlib, random, re, subprocess, time

HOME = pathlib.Path.home()
ROOT = pathlib.Path(__file__).resolve().parent.parent
DATA = HOME / "scratch/zincos_bench/data/full.json"
REPOS = HOME / "scratch/zincos_bench/repos"
IDX_DIR = HOME / "scratch/zincos_bench/zinv3_head_idx"
BIN = str(HOME / ".local/bin/zincos")
GOLD_RE = re.compile(r"^diff --git a/(.+?) b/", re.M)
IDENT_RE = re.compile(r"\b(?:[a-z]+_[a-z0-9_]+|[A-Z][a-zA-Z0-9]*[A-Z][a-zA-Z0-9]*|[a-zA-Z_][a-zA-Z0-9_]*\.[a-zA-Z_][a-zA-Z0-9_]*)\b")
WORD_RE = re.compile(r"\b[A-Za-z_][A-Za-z0-9_]{3,}\b")
CODE_TOK_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*|\d+|[^\sA-Za-z0-9_]|\n")
STOP = {
    "that","this","with","from","when","have","should","would","could","there",
    "which","about","error","issue","does","into","using","like","some","only",
    "just","more","also","then","than","what","were","been","they","them","will",
    "your","here","http","https","true","false","none","file","line","code","test",
    "expected","actual","behavior","current","version","python","return","returns",
    "value","values","following","example","output","traceback","most","recent",
    "call","last","please","works","working","seems","after","before","instead",
}


def tok_c4(s):
    return max(1, len(s) // 4) if s else 0


def tok_bp(s):
    return len(CODE_TOK_RE.findall(s)) if s else 0


def extract_rg_terms(ps, k=5):
    idents, seen = [], set()
    for m in IDENT_RE.findall(ps):
        low = m.lower()
        if low not in seen and len(m) >= 4 and not low.startswith("http"):
            seen.add(low)
            idents.append(m)
    for w in WORD_RE.findall(ps):
        low = w.lower()
        if low not in seen and low not in STOP:
            seen.add(low)
            idents.append(w)
        if len(idents) >= k:
            break
    return idents[:k]


def best_rank(pred, gold):
    for i, f in enumerate(pred[:10]):
        if f in gold:
            return i + 1
    return 999


def mcnemar_exact(a, b):
    n = a + b
    if n == 0:
        return 1.0
    k = min(a, b)
    cdf = sum(math.comb(n, i) for i in range(k + 1)) * (0.5 ** n)
    return min(1.0, 2.0 * cdf)


def wilcoxon_signed_rank(diffs):
    """Two-sided Wilcoxon signed-rank p-value (normal approx with tie correction)."""
    nz = [d for d in diffs if d != 0]
    n = len(nz)
    if n == 0:
        return 0.0, 1.0
    ranked = sorted((abs(d), i) for i, d in enumerate(nz))
    ranks = [0.0] * n
    tie_sum = 0.0
    i = 0
    while i < n:
        j = i
        while j + 1 < n and ranked[j + 1][0] == ranked[i][0]:
            j += 1
        avg_r = (i + j) / 2.0 + 1.0
        for t in range(i, j + 1):
            ranks[ranked[t][1]] = avg_r
        cnt = j - i + 1
        if cnt > 1:
            tie_sum += cnt ** 3 - cnt
        i = j + 1
    w_pos = sum(r for r, d in zip(ranks, nz) if d > 0)
    mu = n * (n + 1) / 4.0
    var = (n * (n + 1) * (2 * n + 1) - tie_sum / 2.0) / 24.0
    if var <= 0:
        return 0.0, 1.0
    z = (abs(w_pos - mu) - 0.5) / math.sqrt(var)
    p = math.erfc(max(z, 0.0) / math.sqrt(2.0))
    return z, p


def bootstrap_ci_median(vals, n_boot=10000, seed=42):
    rng = random.Random(seed)
    n = len(vals)
    meds = []
    for _ in range(n_boot):
        s = sorted(vals[rng.randrange(n)] for _ in range(n))
        meds.append(s[n // 2])
    meds.sort()
    return meds[int(0.025 * n_boot)], meds[int(0.975 * n_boot)]


def qstats(arr):
    s = sorted(arr)
    n = len(s)
    return sum(s) / n, s[n // 2], s[int(n * 0.25)], s[int(n * 0.75)], s[int(n * 0.90)]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--per-repo", type=int, default=25)
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--save", default=str(ROOT / "bench_out/token_eval_vs_rg.jsonl"))
    args = ap.parse_args()

    rows = json.loads(DATA.read_text())
    by_repo = collections.defaultdict(list)
    for r in rows:
        by_repo[r["repo"]].append(r)

    rng = random.Random(args.seed)
    sample = []
    for repo in sorted(by_repo):
        slug = repo.replace("/", "__")
        rpath = REPOS / slug
        cands = list(by_repo[repo])
        rng.shuffle(cands)
        picked = 0
        for r in cands:
            gold = sorted(set(GOLD_RE.findall(r["patch"])))
            if gold and all((rpath / g).is_file() for g in gold):
                sample.append((repo, slug, rpath, r["instance_id"], r["problem_statement"], gold))
                picked += 1
                if picked >= args.per_repo:
                    break

    by_repo_s = collections.defaultdict(list)
    for item in sample:
        by_repo_s[item[0]].append(item)

    records = []
    for repo, items in sorted(by_repo_s.items()):
        slug = repo.replace("/", "__")
        rpath = REPOS / slug
        idx = str(IDX_DIR / slug)
        proc = subprocess.Popen([BIN, "serve", "-i", idx, "--stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        proc.stdin.write('{"cmd":"ping"}\n'); proc.stdin.flush(); proc.stdout.readline()
        for _, _, _, iid, ps, gold in items:
            # Zincos RAM loc
            req = json.dumps({"cmd": "loc", "q": ps, "n": 10, "coarse": True}) + "\n"
            t0 = time.perf_counter()
            proc.stdin.write(req); proc.stdin.flush()
            resp = json.loads(proc.stdout.readline())
            z_ms = resp.get("ms", (time.perf_counter() - t0) * 1000)
            z_out = resp["out"] if resp.get("ok") else ""
            z_top = z_out.splitlines()[:10]
            z_rank = best_rank(z_top, gold)

            # Zincos sig --compact top-3
            z_sig3 = ""
            for f in z_top[:3]:
                if (rpath / f).is_file():
                    z_sig3 += subprocess.run([BIN, "sig", f, "--compact"], cwd=str(rpath), capture_output=True, text=True).stdout

            # Gold oracle raw & sig --compact
            g_raw = ""
            g_sig = ""
            for g in gold:
                g_raw += (rpath / g).read_text(errors="replace")
                g_sig += subprocess.run([BIN, "sig", g, "--compact"], cwd=str(rpath), capture_output=True, text=True).stdout

            # ripgrep
            terms = extract_rg_terms(ps, k=5)
            pat = "|".join(re.escape(t) for t in terms) if terms else "class"
            t0 = time.perf_counter()
            rg = subprocess.run(
                ["rg", "-c", "-i", "--glob", "!*.md", "--glob", "!*.rst", "--glob", "!docs/**", pat, "."],
                cwd=str(rpath), capture_output=True, text=True,
            )
            rg_ms = (time.perf_counter() - t0) * 1000
            naive, scored = [], []
            for line in rg.stdout.splitlines():
                if ":" in line:
                    fp, cnt = line.rsplit(":", 1)
                    fp = fp.lstrip("./")
                    naive.append(fp)
                    try:
                        scored.append((int(cnt), fp))
                    except ValueError:
                        pass
            scored.sort(key=lambda x: (-x[0], x[1]))
            rg_top = [fp for _, fp in scored]
            rg_raw3 = "".join((rpath / f).read_text(errors="replace") for f in rg_top[:3] if (rpath / f).is_file())

            records.append({
                "id": iid,
                "repo": repo,
                "z_rank": z_rank,
                "rg_naive_rank": best_rank(naive, gold),
                "rg_ranked_rank": best_rank(rg_top, gold),
                "z_ms": round(z_ms, 3),
                "rg_ms": round(rg_ms, 3),
                "z_loc_c4": tok_c4(z_out),
                "rg_list_c4": tok_c4(rg.stdout),
                "z_tot_c4": tok_c4(z_out + z_sig3),
                "rg_tot_c4": tok_c4(rg.stdout + rg_raw3),
                "g_raw_c4": tok_c4(g_raw),
                "g_sig_c4": tok_c4(g_sig),
                "z_tot_bp": tok_bp(z_out + z_sig3),
                "rg_tot_bp": tok_bp(rg.stdout + rg_raw3),
                "g_raw_bp": tok_bp(g_raw),
                "g_sig_bp": tok_bp(g_sig),
            })
        proc.stdin.write('{"cmd":"quit"}\n'); proc.stdin.flush(); proc.wait()

    pathlib.Path(args.save).parent.mkdir(parents=True, exist_ok=True)
    with open(args.save, "w") as f:
        for rec in records:
            f.write(json.dumps(rec) + "\n")

    n = len(records)
    print(f"VALIDATED BENCHMARK: n={n} across {len(by_repo_s)} repos (seed={args.seed}, saved={args.save})")
    print("\n=== 1. RETRIEVAL ACCURACY & LATENCY ===")
    print("| Method | Any@1 | Any@3 | Any@5 | Any@10 | MRR@10 | Mean ms | Median ms | p90 ms |")
    print("| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for rkey, lkey, label in [
        ("rg_naive_rank", "rg_ms", "`rg -l` (naive)"),
        ("rg_ranked_rank", "rg_ms", "`rg -c` (count-ranked)"),
        ("z_rank", "z_ms", "**`zincos v1.5.0` (RAM)**"),
    ]:
        rs = [x[rkey] for x in records]
        ls = sorted(x[lkey] for x in records)
        a1 = sum(r <= 1 for r in rs) / n * 100
        a3 = sum(r <= 3 for r in rs) / n * 100
        a5 = sum(r <= 5 for r in rs) / n * 100
        a10 = sum(r <= 10 for r in rs) / n * 100
        mrr = sum(1.0 / r if r <= 10 else 0.0 for r in rs) / n
        print(f"| {label} | {a1:.1f}% | {a3:.1f}% | {a5:.1f}% | {a10:.1f}% | {mrr:.4f} | {sum(ls)/n:.2f} | {ls[n//2]:.2f} | {ls[int(n*0.9)]:.2f} |")

    print("\nExact two-sided McNemar (`zincos` vs `rg -c` count-ranked):")
    for k in (1, 3, 5, 10):
        a = sum((x["z_rank"] <= k) and not (x["rg_ranked_rank"] <= k) for x in records)
        b = sum((x["rg_ranked_rank"] <= k) and not (x["z_rank"] <= k) for x in records)
        print(f"  Any@{k:2d}: +{a} / -{b}  p = {mcnemar_exact(a, b):.3e}")

    print("\n=== 2. TOKEN ECONOMICS (`chars/4` proxy) ===")
    print("| Phase / Method | Mean | Median | IQR | p90 | Total | $/1k @$3/M |")
    print("| :--- | ---: | ---: | ---: | ---: | ---: | ---: |")
    for key, lbl in [
        ("rg_list_c4", "Discovery: `rg -c` list"),
        ("z_loc_c4", "Discovery: `zincos loc`"),
        ("rg_tot_c4", "Entry: `rg -c` + top-3 raw"),
        ("z_tot_c4", "Entry: `zincos loc+sig3`"),
        ("g_raw_c4", "Oracle: gold raw files"),
        ("g_sig_c4", "Oracle: gold `sig --compact`"),
    ]:
        mn, md, q1, q3, p90 = qstats([x[key] for x in records])
        tot = sum(x[key] for x in records)
        usd = (tot / n) * 1000 * 3.0 / 1_000_000
        print(f"| {lbl} | {mn:,.0f} | {md:,.0f} | {q1:,.0f}–{q3:,.0f} | {p90:,.0f} | {tot:,} | ${usd:.2f} |")

    z_h3 = sum(x["z_rank"] <= 3 for x in records)
    r_h3 = sum(x["rg_ranked_rank"] <= 3 for x in records)
    z_cph = sum(x["z_tot_c4"] for x in records) / max(z_h3, 1)
    r_cph = sum(x["rg_tot_c4"] for x in records) / max(r_h3, 1)
    print(f"\nTokens per successful Hit@3: rg={r_cph:,.0f} ({r_h3}/{n}) vs zincos={z_cph:,.0f} ({z_h3}/{n}) => {r_cph/z_cph:.1f}x")

    print("\n=== 3. PAIRED STATISTICAL TESTS ON TOKEN REDUCTION ===")
    for base_k, new_k, lbl in [
        ("rg_tot_c4", "z_tot_c4", "Entry (c4): rg+top3 vs zincos loc+sig3"),
        ("g_raw_c4", "g_sig_c4", "Oracle (c4): gold raw vs gold sig"),
        ("rg_tot_bp", "z_tot_bp", "Entry (BPE-proxy): rg+top3 vs zincos loc+sig3"),
        ("g_raw_bp", "g_sig_bp", "Oracle (BPE-proxy): gold raw vs gold sig"),
    ]:
        diffs = [x[base_k] - x[new_k] for x in records]
        pcts = [100.0 * (1.0 - x[new_k] / max(x[base_k], 1)) for x in records]
        lo, hi = bootstrap_ci_median(pcts)
        med = sorted(pcts)[n // 2]
        z, p = wilcoxon_signed_rank(diffs)
        s1, s2 = sum(x[base_k] for x in records), sum(x[new_k] for x in records)
        print(f"  {lbl}:")
        print(f"    total={s1:,} -> {s2:,} ({s1/s2:.1f}x, {100*(1-s2/s1):.1f}% overall)")
        print(f"    paired median reduction={med:.1f}% [95% boot CI: {lo:.1f}%, {hi:.1f}%] | Wilcoxon z={z:.2f}, p={p:.3e}")


if __name__ == "__main__":
    main()
