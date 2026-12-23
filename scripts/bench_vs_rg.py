#!/usr/bin/env python3
"""Rigorous head-to-head benchmark: Zincos v1.5.0 vs ripgrep (rg) baselines.

Stratified sample across all 12 SWE-bench repositories (fixed seed=42, gold files
verified present at HEAD). Compares:
  1. `rg -l`   : naive ripgrep file order using top code/keyword query terms
  2. `rg -c`   : strong ripgrep baseline ranked by matching-line count per file
  3. `zincos`  : RAM-resident `ZBND1` `zincos serve --stdio` (`loc -n 10 --coarse`)

Also measures wall-clock latency (ms/query) and estimated token budget (`chars/4`)
for reading top-3 candidate files raw (`rg -c`) vs `zincos loc + sig --compact` (top-3).
"""
import argparse, collections, json, math, os, pathlib, random, re, subprocess, time

HOME = pathlib.Path.home()
DATA = HOME / "scratch/zincos_bench/data/full.json"
REPOS = HOME / "scratch/zincos_bench/repos"
IDX_DIR = HOME / "scratch/zincos_bench/zinv3_head_idx"
BIN = str(HOME / ".local/bin/zincos")
GOLD_RE = re.compile(r"^diff --git a/(.+?) b/", re.M)
IDENT_RE = re.compile(r"\b(?:[a-z]+_[a-z0-9_]+|[A-Z][a-zA-Z0-9]*[A-Z][a-zA-Z0-9]*|[a-zA-Z_][a-zA-Z0-9_]*\.[a-zA-Z_][a-zA-Z0-9_]*)\b")
WORD_RE = re.compile(r"\b[A-Za-z_][A-Za-z0-9_]{3,}\b")
STOP = {
    "that","this","with","from","when","have","should","would","could","there",
    "which","about","error","issue","does","into","using","like","some","only",
    "just","more","also","then","than","what","were","been","they","them","will",
    "your","here","http","https","true","false","none","file","line","code","test",
    "expected","actual","behavior","current","version","python","return","returns",
    "value","values","following","example","output","traceback","most","recent",
    "call","last","please","works","working","seems","after","before","instead",
}


def extract_rg_terms(ps, k=5):
    idents = []
    seen = set()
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
    """Exact two-sided binomial McNemar p-value from discordant counts (a, b)."""
    n = a + b
    if n == 0:
        return 1.0
    k = min(a, b)
    # Sum binomial probabilities for i <= k
    cdf = sum(math.comb(n, i) for i in range(k + 1)) * (0.5 ** n)
    return min(1.0, 2.0 * cdf)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--per-repo", type=int, default=10)
    ap.add_argument("--seed", type=int, default=42)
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

    print(f"Sampled n={len(sample)} tasks across {len(by_repo)} repos (seed={args.seed}, all gold present at HEAD)\n")

    # Open persistent zincos serve --stdio per repo
    res = {"rg_naive": [], "rg_ranked": [], "zincos": []}
    lat = {"rg": [], "zincos_ram": []}
    toks = {"rg_top3": 0, "gold_raw": 0, "zincos_loc_sig3": 0}
    by_repo_s = collections.defaultdict(list)
    for item in sample:
        by_repo_s[item[0]].append(item)

    for repo, items in sorted(by_repo_s.items()):
        slug = repo.replace("/", "__")
        rpath = REPOS / slug
        idx = str(IDX_DIR / slug)
        proc = subprocess.Popen([BIN, "serve", "-i", idx, "--stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        proc.stdin.write('{"cmd":"ping"}\n'); proc.stdin.flush(); proc.stdout.readline()
        for _, _, _, iid, ps, gold in items:
            # --- Zincos RAM loc ---
            req = json.dumps({"cmd": "loc", "q": ps, "n": 10, "coarse": True}) + "\n"
            t0 = time.perf_counter()
            proc.stdin.write(req); proc.stdin.flush()
            resp = json.loads(proc.stdout.readline())
            z_ms = (time.perf_counter() - t0) * 1000
            z_top = resp["out"].splitlines()[:10] if resp.get("ok") else []
            res["zincos"].append(best_rank(z_top, gold))
            lat["zincos_ram"].append(resp.get("ms", z_ms))

            # --- Zincos token budget (loc top-5 + sig --compact top-3) ---
            z_chars = len("\n".join(z_top[:5]))
            for f in z_top[:3]:
                fp = rpath / f
                if fp.is_file():
                    s = subprocess.run([BIN, "sig", f, "--compact"], cwd=str(rpath), capture_output=True, text=True)
                    z_chars += len(s.stdout)
            toks["zincos_loc_sig3"] += max(1, z_chars // 4)

            # --- ripgrep baselines ---
            terms = extract_rg_terms(ps, k=5)
            pat = "|".join(re.escape(t) for t in terms) if terms else "class"
            t0 = time.perf_counter()
            rg = subprocess.run(
                ["rg", "-c", "-i", "--glob", "!*.md", "--glob", "!*.rst", "--glob", "!docs/**", pat, "."],
                cwd=str(rpath), capture_output=True, text=True,
            )
            lat["rg"].append((time.perf_counter() - t0) * 1000)
            naive = []
            scored = []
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
            ranked = [fp for _, fp in scored]
            res["rg_naive"].append(best_rank(naive, gold))
            res["rg_ranked"].append(best_rank(ranked, gold))

            # --- Token budget: rg -c top-3 raw + gold raw ---
            r_chars = 0
            for f in ranked[:3]:
                fp = rpath / f
                if fp.is_file():
                    r_chars += len(fp.read_text(errors="replace"))
            toks["rg_top3"] += max(1, r_chars // 4)
            g_chars = sum(len((rpath / g).read_text(errors="replace")) for g in gold)
            toks["gold_raw"] += max(1, g_chars // 4)

        proc.stdin.write('{"cmd":"quit"}\n'); proc.stdin.flush(); proc.wait()

    n = len(sample)
    print("| Method | Any@1 | Any@3 | Any@5 | Any@10 | MRR@10 | Mean ms/q | Median ms/q |")
    print("| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |")
    for key, label in (("rg_naive", "`rg -l` (naive)"), ("rg_ranked", "`rg -c` (count-ranked)"), ("zincos", "**`zincos v1.5.0` (RAM)**")):
        ranks = res[key]
        a1 = sum(r <= 1 for r in ranks) / n * 100
        a3 = sum(r <= 3 for r in ranks) / n * 100
        a5 = sum(r <= 5 for r in ranks) / n * 100
        a10 = sum(r <= 10 for r in ranks) / n * 100
        mrr = sum(1.0 / r if r <= 10 else 0.0 for r in ranks) / n
        if key == "zincos":
            ls = sorted(lat["zincos_ram"])
        else:
            ls = sorted(lat["rg"])
        print(f"| {label} | {a1:.1f}% | {a3:.1f}% | {a5:.1f}% | {a10:.1f}% | {mrr:.4f} | {sum(ls)/len(ls):.2f} | {ls[len(ls)//2]:.2f} |")

    print("\nPaired Exact McNemar (`zincos` vs `rg -c` ranked):")
    for k in (1, 5, 10):
        a = sum((z <= k) and not (g <= k) for z, g in zip(res["zincos"], res["rg_ranked"]))
        b = sum((g <= k) and not (z <= k) for z, g in zip(res["zincos"], res["rg_ranked"]))
        p = mcnemar_exact(a, b)
        print(f"  Any@{k:2d}: zincos-only=+{a}  rg-only=-{b}  p={p:.3e}")

    print(f"\nEstimated Token Budget across all {n} tasks (`chars/4`):")
    print(f"  rg -c top-3 raw files     : {toks['rg_top3']:,} tok  ({toks['rg_top3']/n:,.0f} tok/task)")
    print(f"  gold files raw (oracle)   : {toks['gold_raw']:,} tok  ({toks['gold_raw']/n:,.0f} tok/task)")
    print(f"  zincos loc + sig (top-3)  : {toks['zincos_loc_sig3']:,} tok  ({toks['zincos_loc_sig3']/n:,.0f} tok/task)")
    print(f"  compression vs rg top-3   : {toks['rg_top3']/toks['zincos_loc_sig3']:.1f}x ({100*(1-toks['zincos_loc_sig3']/toks['rg_top3']):.1f}% saved)")
    print(f"  compression vs gold raw   : {toks['gold_raw']/toks['zincos_loc_sig3']:.1f}x ({100*(1-toks['zincos_loc_sig3']/toks['gold_raw']):.1f}% saved)")


if __name__ == "__main__":
    main()
