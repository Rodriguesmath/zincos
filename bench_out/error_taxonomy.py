#!/usr/bin/env python3
"""H159 + H158: Stratified error taxonomy & Recall@k / Rec@k / All@k reporter for Zincos."""
import argparse, collections, json, os, sys


def best_rank(row):
    rg = row.get("ranks_of_gold") or []
    vals = [v for v in rg if isinstance(v, int) and v > 0]
    return min(vals) if vals else 999999


def report_swebench(path):
    rows = [json.loads(l) for l in open(path) if l.strip()]
    n = len(rows)
    if n == 0:
        print("empty:", path)
        return
    print(f"=== {os.path.basename(path)} (n={n}) ===")
    for k in (1, 5, 10):
        any_k = sum(1 for r in rows if any(isinstance(v, int) and 0 < v <= k for v in (r.get("ranks_of_gold") or []))) / n
        rec_k = sum(
            sum(1 for v in (r.get("ranks_of_gold") or []) if isinstance(v, int) and 0 < v <= k)
            / max(1, len(r.get("gold_files") or []))
            for r in rows
        ) / n
        all_k = sum(
            1 for r in rows
            if (r.get("ranks_of_gold") or []) and all(isinstance(v, int) and 0 < v <= k for v in r["ranks_of_gold"])
        ) / n
        print(f"  @{k:2d}: Any={any_k*100:5.2f}%  Rec={rec_k*100:5.2f}%  All={all_k*100:5.2f}%")

    mrr = sum(1.0 / best_rank(r) if best_rank(r) <= 10 else 0.0 for r in rows) / n
    lats = [r["latency_ms"] for r in rows if isinstance(r.get("latency_ms"), (int, float))]
    avg_q = sum(lats) / len(lats) if lats else 0.0
    print(f"  MRR@10={mrr:.4f}  avg_q={avg_q:.2f}ms")

    # By tier
    for tier_name, pred in (("cited", lambda r: bool(r.get("cited_in_issue"))), ("uncited", lambda r: not r.get("cited_in_issue"))):
        sub = [r for r in rows if pred(r)]
        if not sub:
            continue
        sn = len(sub)
        a1 = sum(1 for r in sub if best_rank(r) <= 1) / sn
        a5 = sum(1 for r in sub if best_rank(r) <= 5) / sn
        a10 = sum(1 for r in sub if best_rank(r) <= 10) / sn
        print(f"  tier={tier_name:7s} (n={sn:4d}): Any@1={a1*100:5.2f}%  Any@5={a5*100:5.2f}%  Any@10={a10*100:5.2f}%")

    # H159 Error taxonomy on Miss@10
    tax = collections.Counter()
    for r in rows:
        br = best_rank(r)
        if br <= 10:
            continue
        if r.get("gold_in_noise"):
            tax["noise_filter"] += 1
        elif br <= 20:
            tax["rank_11_20_near_miss"] += 1
        elif br <= 50:
            tax["rank_21_50_cascade_pool"] += 1
        elif not r.get("cited_in_issue"):
            tax["vocab_gap_uncited"] += 1
        else:
            tax["hub_shadow_or_parser_miss"] += 1
    total_miss = sum(tax.values())
    print(f"  H159 Miss@10 taxonomy (total={total_miss}):")
    for k, v in tax.most_common():
        print(f"    {k:28s}: {v:4d} ({100*v/max(1,total_miss):5.1f}%)")

    # Worst repos by Any@1
    by_repo = collections.defaultdict(list)
    for r in rows:
        by_repo[r.get("repo", "?")].append(r)
    if len(by_repo) > 1:
        print("  Worst repos (Any@1 / Any@10):")
        scored = []
        for repo, rs in by_repo.items():
            a1 = sum(1 for r in rs if best_rank(r) <= 1) / len(rs)
            a10 = sum(1 for r in rs if best_rank(r) <= 10) / len(rs)
            scored.append((a1, a10, len(rs), repo))
        for a1, a10, cnt, repo in sorted(scored)[:5]:
            print(f"    {repo:28s} n={cnt:3d}  Any@1={a1*100:5.1f}%  Any@10={a10*100:5.1f}%")


def report_line_budget(path, repos_dir):
    rows = [json.loads(l) for l in open(path) if l.strip()]
    budgets = (200, 500, 1000)
    hits = {b: 0.0 for b in budgets}
    counted = 0
    for r in rows:
        repo = r.get("repo", "").replace("/", "__")
        top10 = r.get("top10_files") or []
        gold = set(r.get("gold_files") or [])
        if not top10 or not gold:
            continue
        rdir = os.path.join(repos_dir, repo)
        if not os.path.isdir(rdir):
            continue
        # Note: current repo HEAD may differ from base commit; approximate line sizes when present.
        cum = 0
        seen = set()
        for f in top10:
            fp = os.path.join(rdir, f)
            if not os.path.isfile(fp):
                continue
            try:
                with open(fp, "rb") as fh:
                    nlines = fh.read().count(b"\n") + 1
            except OSError:
                continue
            for b in budgets:
                if cum < b and f in gold:
                    seen.add((b, f))
            cum += nlines
        for b in budgets:
            hits[b] += sum(1 for bb, _ in seen if bb == b) / len(gold)
        counted += 1
    if counted:
        print(f"  H158 Approx Recall@LineBudget (n={counted}, HEAD line counts):")
        for b in budgets:
            print(f"    @{b:4d}L: {100*hits[b]/counted:5.2f}%")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("jsonl")
    ap.add_argument("--repos-dir", default=None)
    args = ap.parse_args()
    report_swebench(args.jsonl)
    if args.repos_dir:
        report_line_budget(args.jsonl, args.repos_dir)


if __name__ == "__main__":
    main()
