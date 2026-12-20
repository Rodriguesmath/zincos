import json, collections, math

rows = [json.loads(l) for l in open("zincos_bench_out/results.jsonl") if l.strip()]
errs = [r for r in rows if "error" in r]
rows = [r for r in rows if "cur" in r]
n = len(rows)
print(f"tasks: {n} | erros: {len(errs)}")
if errs:
    print("  ids:", [e["id"] for e in errs])

def hit_top(top, gold, k):
    return [g for g in gold if g in top[:k]]

def metrics(rs, arm):
    res = {}
    for k in (1, 5, 10, 50):
        anyk = sum(1 for r in rs if hit_top(r[arm]["top"], r["gold"], k))
        rec = sum(len(hit_top(r[arm]["top"], r["gold"], k)) / max(1, r["n_gold"]) for r in rs) / len(rs)
        allk = sum(1 for r in rs if len(hit_top(r[arm]["top"], r["gold"], k)) == r["n_gold"])
        res[k] = (100 * anyk / len(rs), 100 * rec, 100 * allk / len(rs))
    mrr = 0.0
    for r in rs:
        h = hit_top(r[arm]["top"], r["gold"], 50)
        if h:
            mrr += 1.0 / min(r[arm]["top"].index(g) + 1 for g in h)
    return res, mrr / len(rs)

for arm, label in (("cur", "CUR (main: full-PS + probe consensus + cascade)"),
                   ("old", "OLD (6d8e74a: protocolo 600/24tok)")):
    m, mrr = metrics(rows, arm)
    print(f"\n== {label} ==")
    for k in (1, 5, 10, 50):
        a, rec, al = m[k]
        print(f"  @{k:2d}: Any={a:5.1f}%  Rec={rec:5.1f}%  All={al:5.1f}%")
    print(f"  MRR(min-rank@50)={mrr:.4f}")
    print(f"  avg_q={sum(r[arm]['q_ms'] for r in rows)/n:.2f}ms")

exp = [r for r in rows if r["cur"]["conf"][0] < 0.97]
lens = [len(r["cur"]["top"]) for r in rows]
cov_adapt = sum(1 for r in rows if hit_top(r["cur"]["top"], r["gold"], 50))
cov10 = sum(1 for r in rows if hit_top(r["cur"]["top"], r["gold"], 10))
print(f"\n== CASCADE (coverage@budget) ==")
print(f"  expandidos: {len(exp)}/{n} ({100*len(exp)/n:.0f}%)  avg_list={sum(lens)/n:.1f}")
print(f"  Any: fixo@10={100*cov10/n:.1f}% -> adaptativa={100*cov_adapt/n:.1f}%")
if exp:
    rec10 = sum(len(hit_top(r["cur"]["top"], r["gold"], 10)) / r["n_gold"] for r in exp) / len(exp)
    recA = sum(len(hit_top(r["cur"]["top"], r["gold"], 50)) / r["n_gold"] for r in exp) / len(exp)
    print(f"  nos expandidos: Rec@10={100*rec10:.1f}% -> Rec@adaptativa={100*recA:.1f}%")

print(f"\n== POR LINGUAGEM (CUR) ==")
by = collections.defaultdict(list)
for r in rows:
    by[r["lang"]].append(r)
for lang in sorted(by, key=lambda x: -len(by[x])):
    rs = by[lang]
    a1 = sum(1 for r in rs if hit_top(r["cur"]["top"], r["gold"], 1))
    a10 = sum(1 for r in rs if hit_top(r["cur"]["top"], r["gold"], 10))
    rec10 = sum(len(hit_top(r["cur"]["top"], r["gold"], 10)) / r["n_gold"] for r in rs) / len(rs)
    print(f"  {lang:11s} n={len(rs):3d} | Any@1={100*a1/len(rs):5.1f}% Any@10={100*a10/len(rs):5.1f}% Rec@10={100*rec10:5.1f}%")

gw = sum(1 for r in rows if len(hit_top(r["cur"]["top"], r["gold"], 10)) > len(hit_top(r["old"]["top"], r["gold"], 10)))
ls = sum(1 for r in rows if len(hit_top(r["cur"]["top"], r["gold"], 10)) < len(hit_top(r["old"]["top"], r["gold"], 10)))
print(f"\ncur vs old (Rec@10 por task): ganha={gw} perde={ls} empata={n-gw-ls}")

# McNemar Any@10 cur vs old
x = sum(1 for r in rows if hit_top(r["cur"]["top"], r["gold"], 10) and not hit_top(r["old"]["top"], r["gold"], 10))
y = sum(1 for r in rows if hit_top(r["old"]["top"], r["gold"], 10) and not hit_top(r["cur"]["top"], r["gold"], 10))
m_ = x + y
p = 1.0 if m_ == 0 else min(1.0, 2 * sum(math.comb(m_, i) * 0.5 ** m_ for i in range(min(x, y) + 1)))
print(f"McNemar Any@10 cur vs old: +{x}/-{y} p={p:.3f}")
