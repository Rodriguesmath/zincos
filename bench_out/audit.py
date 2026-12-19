import collections
import json
import math
import os
import sys

OUT_DIR = "/mnt/Dados/Projetos/zincos/bench_out"
BINS_DIR = os.path.join(OUT_DIR, "bins")


def wilson(k, n, z=1.959963984540054):
    if n == 0:
        return 0.0, 0.0, 0.0
    p = k / n
    denom = 1.0 + z * z / n
    center = (p + z * z / (2.0 * n)) / denom
    half = z * math.sqrt((p * (1.0 - p) + z * z / (4.0 * n)) / n) / denom
    return p, max(0.0, center - half), min(1.0, center + half)


def mcnemar_exact_p(a, b):
    m = a + b
    if m == 0:
        return 1.0
    k = min(a, b)
    tail = 0.0
    for i in range(k + 1):
        tail += math.comb(m, i) * (0.5 ** m)
    return min(1.0, 2.0 * tail)


def load_jsonl(name):
    p = os.path.join(OUT_DIR, f"{name}.jsonl")
    if not os.path.exists(p):
        return None
    return [json.loads(l) for l in open(p) if l.strip()]


def calc_metrics(rows):
    n = len(rows)
    if n == 0:
        return {}
    res = {"n": n}
    for k in (1, 5, 10):
        any_h = 0
        all_h = 0
        rec_s = 0.0
        for r in rows:
            gold = r["gold_files"]
            top = r["top10_files"][:k]
            hits = sum(1 for g in gold if g in top)
            if hits > 0:
                any_h += 1
            if hits == len(gold):
                all_h += 1
            rec_s += hits / max(len(gold), 1)
        res[f"any{k}"] = any_h
        res[f"all{k}"] = all_h
        res[f"rec{k}"] = rec_s / n
    mrr_s = 0.0
    for r in rows:
        rk = [x for x in r["ranks_of_gold"] if x is not None and 1 <= x <= 10]
        if rk:
            mrr_s += 1.0 / min(rk)
    res["mrr10"] = mrr_s / n
    res["avg_q"] = sum(r["latency_ms"] for r in rows) / n
    res["avg_bld"] = sum(r.get("build_ms", 0.0) for r in rows) / n
    res["avg_inv"] = sum(r.get("inv_bytes", 0) for r in rows) / n
    return res


def fmt_pct(k, n):
    return f"{k / n * 100:.2f}%" if n else "0.00%"


def main():
    versions = [v for v in ["e3adbe0", "6d8e74a", "v1.2-anchors", "v1.2-anchors+bm25f"] if load_jsonl(v)]
    if not versions:
        print("No jsonl files found in", OUT_DIR)
        sys.exit(1)

    data = {v: load_jsonl(v) for v in versions}
    by_id = {v: {r["instance_id"]: r for r in data[v]} for v in versions}

    splits = [
        ("Full", lambda r: True),
        ("Verified", lambda r: r["split_flags"]["verified"]),
        ("Lite", lambda r: r["split_flags"]["lite"]),
        ("HoldoutRepo20", lambda r: r["split_flags"]["holdout_repo_20"]),
    ]

    print("# Auditoria Canônica Zincos\n")
    print("## 1. Splits Oficiais + Holdout por Repo (~20%)\n")
    print("| Split | Versão | n | Any@1 | Rec@1 | All@1 | Any@5 | Rec@5 | All@5 | Any@10 | Rec@10 | All@10 | MRR@10 | avg_q (ms) |")
    print("|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|")
    for sname, sfn in splits:
        for v in versions:
            sub = [r for r in data[v] if sfn(r)]
            if not sub:
                continue
            m = calc_metrics(sub)
            n = m["n"]
            print(
                f"| {sname} | `{v}` | {n} | {fmt_pct(m['any1'], n)} | {m['rec1']*100:.2f}% | {fmt_pct(m['all1'], n)} "
                f"| {fmt_pct(m['any5'], n)} | {m['rec5']*100:.2f}% | {fmt_pct(m['all5'], n)} "
                f"| {fmt_pct(m['any10'], n)} | {m['rec10']*100:.2f}% | {fmt_pct(m['all10'], n)} "
                f"| {m['mrr10']:.4f} | {m['avg_q']:.2f} |"
            )

    def compare_pair(v_old, v_new, label, sfn):
        if v_old not in by_id or v_new not in by_id:
            return
        ids = [r["instance_id"] for r in data[v_new] if sfn(r) and r["instance_id"] in by_id[v_old]]
        n = len(ids)
        if n == 0:
            return
        print(f"\n### {label}: `{v_old}` vs `{v_new}` (n={n})\n")
        print("| Métrica | `" + v_old + "` [Wilson 95%] | `" + v_new + "` [Wilson 95%] | a (só novo) | b (só antigo) | c (ambos) | d (nenhum) | p McNemar |")
        print("|---|---|---|---:|---:|---:|---:|---:|")
        for k in (1, 5, 10):
            a = b = c = d = 0
            ko = kn = 0
            for iid in ids:
                ro = by_id[v_old][iid]
                rn = by_id[v_new][iid]
                ho = any(g in ro["top10_files"][:k] for g in ro["gold_files"])
                hn = any(g in rn["top10_files"][:k] for g in rn["gold_files"])
                ko += ho
                kn += hn
                if hn and not ho: a += 1
                elif ho and not hn: b += 1
                elif ho and hn: c += 1
                else: d += 1
            po, lo, hi = wilson(ko, n)
            pn, ln, hn_hi = wilson(kn, n)
            pv = mcnemar_exact_p(a, b)
            print(f"| Any@{k} | {po:.4f} [{lo:.4f},{hi:.4f}] | {pn:.4f} [{ln:.4f},{hn_hi:.4f}] | {a} | {b} | {c} | {d} | {pv:.4g} |")

    print("\n## 2. McNemar Pareado Exato + Wilson 95% + Tabela 2x2")
    for sname, sfn in (("Full", lambda r: True), ("HoldoutRepo20", lambda r: r["split_flags"]["holdout_repo_20"])):
        compare_pair("e3adbe0", "6d8e74a", sname, sfn)
        last_v = versions[-1]
        if last_v != "6d8e74a":
            compare_pair("6d8e74a", last_v, sname, sfn)

    print("\n## 3. Decomposição por Tier (`citado` vs `não citado`)\n")
    print("| Tier | Versão | n | Any@1 | Any@5 | Any@10 | MRR@10 |")
    print("|---|---|---:|---:|---:|---:|---:|")
    for cited_val, tname in ((True, "citado"), (False, "não citado")):
        for v in versions:
            sub = [r for r in data[v] if r["cited_in_issue"] == cited_val]
            if not sub:
                continue
            m = calc_metrics(sub)
            n = m["n"]
            print(f"| {tname} | `{v}` | {n} | {fmt_pct(m['any1'], n)} | {fmt_pct(m['any5'], n)} | {fmt_pct(m['any10'], n)} | {m['mrr10']:.4f} |")

    v_last = versions[-1]
    print(f"\n## 4. Breakdown por Repositório (`{v_last}`)\n")
    print("| Repositório | n | Any@1 | Any@5 | Any@10 | MRR@10 | avg_q (ms) | gold_noise |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|")
    by_repo = collections.defaultdict(list)
    for r in data[v_last]:
        by_repo[r["repo"]].append(r)
    for repo, sub in sorted(by_repo.items(), key=lambda kv: -len(kv[1])):
        m = calc_metrics(sub)
        n = m["n"]
        gn = sum(1 for r in sub if r.get("gold_in_noise", False))
        print(f"| {repo} | {n} | {fmt_pct(m['any1'], n)} | {fmt_pct(m['any5'], n)} | {fmt_pct(m['any10'], n)} | {m['mrr10']:.4f} | {m['avg_q']:.2f} | {gn} |")

    print("\n## 5. Artefatos e Build\n")
    print("| Versão | Binário (KB) | avg_build (ms) | avg_inv (KB) | avg_q (ms) |")
    print("|---|---:|---:|---:|---:|")
    for v in versions:
        m = calc_metrics(data[v])
        bp = os.path.join(BINS_DIR, f"zincos_{v.replace('+', '_')}")
        bsz = os.path.getsize(bp) / 1024.0 if os.path.exists(bp) else 0.0
        print(f"| `{v}` | {bsz:.1f} | {m['avg_bld']:.1f} | {m['avg_inv']/1024.0:.1f} | {m['avg_q']:.2f} |")


if __name__ == "__main__":
    main()
