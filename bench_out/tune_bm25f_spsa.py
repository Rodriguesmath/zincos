#!/usr/bin/env python3
"""Optimize ZINV3 BM25F weights directly on TRAIN MRR@10 (with Lucene coord factor!)
using SPSA (Simultaneous Perturbation Stochastic Approximation) + Adam on a 70/30
random split of SWE-bench 2294. Evaluates once on the held-out 30% TEST split.
"""
import math, pathlib, random, sys, time
import numpy as np

sys.path.insert(0, str(pathlib.Path(__file__).parent))
import tune_bm25f as base


def eval_with_coord(params, examples):
    l_ws, l_wp, lt_bb, lt_bs, lt_bp, l_k1 = params
    ws, wp, k1 = math.exp(l_ws), math.exp(l_wp), math.exp(l_k1)
    bb, bs, bp = base.sigmoid(lt_bb), base.sigmoid(lt_bs), base.sigmoid(lt_bp)
    a1 = a5 = a10 = 0
    mrr = 0.0
    for gold_idx, n_cand, rb, rs, rp, q_terms in examples:
        nb = np.maximum(1.0 - bb + bb * rb, 0.1)
        ns = np.maximum(1.0 - bs + bs * rs, 0.1)
        np_ = np.maximum(1.0 - bp + bp * rp, 0.1)
        sc = np.zeros(n_cand, dtype=np.float32)
        hits = np.zeros(n_cand, dtype=np.float32)
        for wq, ci, tb, ts, tp in q_terms:
            ptf = tb / nb[ci] + ws * ts / ns[ci] + wp * tp / np_[ci]
            sc[ci] += wq * (ptf * (k1 + 1.0)) / (ptf + k1)
            hits[ci] += (ptf > 0).astype(np.float32)
        coord = 0.65 + 0.35 * (hits / max(len(q_terms), 1))
        sc *= coord
        order = np.argsort(-sc)[:10]
        gs = set(gold_idx.tolist())
        rank = 999
        for i, idx in enumerate(order, 1):
            if int(idx) in gs:
                rank = i
                break
        if rank <= 1: a1 += 1
        if rank <= 5: a5 += 1
        if rank <= 10:
            a10 += 1
            mrr += 1.0 / rank
    n = max(len(examples), 1)
    return {"n": len(examples), "Any@1": a1 / n, "Any@5": a5 / n, "Any@10": a10 / n, "MRR@10": mrr / n}


def main():
    t0 = time.perf_counter()
    rows = base.json.loads(base.DATA.read_text())
    repos = sorted({r["repo"] for r in rows})
    indexes = {repo: base.ZInv3(base.IDX_CACHE / f"{repo.replace('/', '__')}.inv") for repo in repos}
    print(f"Loaded {len(indexes)} ZINV3 indexes in {time.perf_counter()-t0:.2f}s")

    MAX_CAND = 80
    examples = []
    for r in rows:
        z = indexes[r["repo"]]
        gold_raw = base.GOLD_RE.findall(r["patch"])
        gold_fids = [z.path2id[g] for g in gold_raw if g in z.path2id]
        if not gold_fids:
            continue
        toks = base.split_tokens(r["problem_statement"])
        if not toks:
            continue
        q_counts = {}
        for t in toks:
            q_counts[t] = q_counts.get(t, 0.0) + 1.0
        post_cache = {}
        init_sc = np.zeros(z.n_files, dtype=np.float32)
        for qt, qm in q_counts.items():
            dec = z.decode_postings(qt)
            if dec is None:
                continue
            idf, fids, tbs, tss, tps = dec
            post_cache[qt] = (qm * idf, fids, tbs, tss, tps)
            nb = np.maximum(0.25 + 0.75 * z.r_b[fids], 0.1)
            ns = np.maximum(0.55 + 0.45 * z.r_s[fids], 0.1)
            np_ = np.maximum(0.70 + 0.30 * z.r_p[fids], 0.1)
            ptf = tbs / nb + 2.2 * tss / ns + 2.8 * tps / np_
            init_sc[fids] += (qm * idf) * (ptf * 2.2) / (ptf + 1.2)
        top_cands = np.argsort(-init_sc)[:MAX_CAND].tolist()
        cand_set = set(top_cands)
        in_pool_gold = [g for g in gold_fids if g in cand_set]
        if not in_pool_gold:
            continue
        c_map = {fid: i for i, fid in enumerate(top_cands)}
        c_arr = np.asarray(top_cands, dtype=np.int32)
        gold_idx = np.asarray([c_map[g] for g in in_pool_gold], dtype=np.int32)
        q_terms = []
        for qt, (wq, fids, tbs, tss, tps) in post_cache.items():
            mask = np.isin(fids, c_arr)
            if not mask.any():
                continue
            ci = np.asarray([c_map[int(f)] for f in fids[mask]], dtype=np.int32)
            q_terms.append((float(wq), ci, tbs[mask], tss[mask], tps[mask]))
        if q_terms:
            examples.append((gold_idx, len(top_cands), z.r_b[c_arr], z.r_s[c_arr], z.r_p[c_arr], q_terms))

    rng = random.Random(42)
    rng.shuffle(examples)
    cut = int(len(examples) * 0.70)
    train_ex, test_ex = examples[:cut], examples[cut:]
    print(f"Usable: {len(examples)} (train={len(train_ex)}, test={len(test_ex)})")

    def logit(p): return math.log(p / (1.0 - p))
    init_p = np.array([math.log(2.2), math.log(2.8), logit(0.75), logit(0.45), logit(0.30), math.log(1.2)], dtype=np.float64)
    print("INIT train:", eval_with_coord(init_p, train_ex))
    print("INIT test :", eval_with_coord(init_p, test_ex))

    # SPSA direct ascent on TRAIN MRR@10 (2 evals/step, exact target metric!)
    def obj(p, exs):
        m = eval_with_coord(p, exs)
        return m["MRR@10"]

    params = init_p.copy()
    best_p = init_p.copy()
    best_tr = obj(init_p, train_ex)
    nrng = np.random.default_rng(42)
    for k in range(1, 36):
        ck = 0.25 / (k ** 0.15)
        ak = 0.18 / ((k + 4) ** 0.5)
        delta = nrng.choice([-1.0, 1.0], size=len(params))
        batch = rng.sample(train_ex, 400)
        gp = obj(params + ck * delta, batch)
        gm = obj(params - ck * delta, batch)
        ghat = ((gp - gm) / (2.0 * ck)) * delta
        params += ak * ghat
        params[0] = np.clip(params[0], math.log(0.5), math.log(8.0))
        params[1] = np.clip(params[1], math.log(0.5), math.log(12.0))
        params[2] = np.clip(params[2], -2.0, 2.5)
        params[3] = np.clip(params[3], -2.0, 2.5)
        params[4] = np.clip(params[4], -2.0, 2.5)
        params[5] = np.clip(params[5], math.log(0.5), math.log(4.0))
        if k % 5 == 0 or k == 35:
            tr = eval_with_coord(params, train_ex)
            print(f"k={k:2d} tr_MRR={tr['MRR@10']:.4f} tr_A1={tr['Any@1']*100:.2f}% tr_A5={tr['Any@5']*100:.2f}% | {base.unpack_params(params)}")
            if tr["MRR@10"] > best_tr:
                best_tr = tr["MRR@10"]
                best_p = params.copy()

    print("\n=== BEST (selected by TRAIN MRR@10, tested ONCE on HELD-OUT 30%) ===")
    print("BEST params:", base.unpack_params(best_p))
    print("INIT test  :", eval_with_coord(init_p, test_ex))
    print("BEST test  :", eval_with_coord(best_p, test_ex))


if __name__ == "__main__":
    main()
