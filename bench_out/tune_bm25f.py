#!/usr/bin/env python3
"""Deterministic gradient-based BM25F (ZINV3) tuner on a 70/30 random split of SWE-bench 2294.

Reads the exact `ZINV3\\0` binary inverted indexes produced by `zincos b`, computes
per-(query, candidate, term) raw `(tf_b, tf_s, tf_p, idf, q_mult, dl_b/avg_b, dl_s/avg_s, dl_p/avg_p)`,
and runs Adam on ListNet (multi-positive softmax cross-entropy) with exact analytic gradients
over `log(W_S), log(W_P), logit(B_B), logit(B_S), logit(B_P), log(K1)` (W_B fixed = 1.0 for scale).
"""
import json, math, os, pathlib, random, re, struct, subprocess, time
import numpy as np

HOME = pathlib.Path.home()
DATA = HOME / "scratch/zincos_bench/data/full.json"
REPOS = HOME / "scratch/zincos_bench/repos"
ZBIN = str(HOME / "Zincos/target/release/zincos")
IDX_CACHE = HOME / "scratch/zincos_bench/zinv3_head_idx"
IDX_CACHE.mkdir(parents=True, exist_ok=True)

GOLD_RE = re.compile(r"^diff --git a/(.+?) b/", re.M)
TOK_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
CAMEL_RE = re.compile(r"([a-z0-9])([A-Z])|([A-Z]+)([A-Z][a-z])")

# Match src/dsl.rs::is_q_stop + src/intel.rs::is_issue_template_stop (approx)
STOP = {
    "the", "and", "for", "with", "that", "this", "from", "are", "was", "were", "have", "has",
    "had", "not", "but", "you", "all", "can", "her", "his", "one", "our", "out", "use", "using",
    "into", "when", "where", "which", "while", "will", "would", "could", "should", "there",
    "their", "they", "them", "then", "than", "been", "being", "also", "some", "such", "only",
    "more", "most", "very", "just", "like", "make", "made", "does", "did", "done", "each",
    "expected", "actual", "reproduce", "reproduction", "steps", "please", "currently",
    "behavior", "behaviour", "describe", "environment", "version", "versions", "python",
    "issue", "thanks", "hello", "following", "example", "doesn", "don", "isn", "won", "got", "want",
}


def split_tokens(text):
    out = []
    for raw in TOK_RE.findall(text):
        s = CAMEL_RE.sub(lambda m: (m.group(1) or m.group(3)) + "_" + (m.group(2) or m.group(4)), raw)
        for p in s.lower().split("_"):
            if len(p) >= 2 and p not in STOP and not p.isdigit():
                out.append(p)
        rl = raw.lower()
        if len(rl) >= 2 and rl not in STOP and not rl.isdigit() and "_" not in raw and rl != s.lower():
            out.append(rl)
    return out


def light_stem(t):
    if len(t) < 5 or not t.isascii() or "_" in t:
        return None
    if t.endswith("ies"):
        s = t[:-3] + "y"
    elif t.endswith("ing") and len(t) >= 6:
        s = t[:-3]
    elif t.endswith("ed") and len(t) >= 5:
        s = t[:-2]
    elif t.endswith("es") and len(t) >= 5:
        s = t[:-2]
    elif t.endswith("s") and len(t) >= 5 and not t.endswith("ss"):
        s = t[:-1]
    else:
        return None
    return s if len(s) >= 3 else None


def read_varint(buf, pos):
    val = 0
    shift = 0
    while True:
        b = buf[pos]
        pos += 1
        val |= (b & 0x7F) << shift
        if (b & 0x80) == 0:
            return val, pos
        shift += 7


class ZInv3:
    def __init__(self, path):
        data = open(path, "rb").read()
        assert data[:6] == b"ZINV3\0", f"bad magic in {path}"
        (n_files, avg_b, avg_s, avg_p, n_terms, files_off, tdir_off, terms_off) = struct.unpack_from("<IfffIIII", data, 6)
        self.n_files = n_files
        self.avg_b = max(avg_b, 1.0)
        self.avg_s = max(avg_s, 1.0)
        self.avg_p = max(avg_p, 1.0)
        self.data = data
        self.n_terms = n_terms
        self.tdir_off = tdir_off
        self.terms_off = terms_off

        dlb = np.empty(n_files, dtype=np.float32)
        dls = np.empty(n_files, dtype=np.float32)
        dlp = np.empty(n_files, dtype=np.float32)
        paths = []
        cur = files_off
        for i in range(n_files):
            db, ds, dp, plen = struct.unpack_from("<IHHH", data, cur)
            cur += 10
            dlb[i] = db
            dls[i] = ds
            dlp[i] = dp
            paths.append(data[cur : cur + plen].decode("utf-8", errors="replace"))
            cur += plen
        self.r_b = dlb / self.avg_b
        self.r_s = dls / self.avg_s
        self.r_p = dlp / self.avg_p
        self.paths = paths
        self.path2id = {p: i for i, p in enumerate(paths)}

        last_t = terms_off + struct.unpack_from("<I", data, tdir_off + (n_terms - 1) * 4)[0]
        self.post_base = last_t + 1 + data[last_t] + 12

        # Build fast dict lookup for all terms
        self.term_meta = {}
        for i in range(n_terms):
            toff = terms_off + struct.unpack_from("<I", data, tdir_off + i * 4)[0]
            tl = data[toff]
            tb = data[toff + 1 : toff + 1 + tl].decode("ascii", errors="ignore")
            df, pr, pl = struct.unpack_from("<III", data, toff + 1 + tl)
            self.term_meta[tb] = (df, pr, pl)

    def decode_postings(self, term):
        meta = self.term_meta.get(term)
        if meta is None:
            st = light_stem(term)
            if st:
                meta = self.term_meta.get(st)
        if meta is None:
            return None
        df, pr, pl = meta
        if self.n_files >= 50 and (df / max(self.n_files, 1)) > 0.45:
            return None
        idf = min(math.log((self.n_files - df + 0.5) / (df + 0.5) + 1.0), 6.5)
        pos = self.post_base + pr
        end = pos + pl
        fids, tbs, tss, tps = [], [], [], []
        prev = 0
        first = True
        d = self.data
        while pos < end:
            dfid, pos = read_varint(d, pos)
            tb, pos = read_varint(d, pos)
            ts, pos = read_varint(d, pos)
            tp, pos = read_varint(d, pos)
            fid = dfid if first else prev + dfid
            first = False
            prev = fid
            if fid < self.n_files:
                fids.append(fid)
                tbs.append(tb)
                tss.append(ts)
                tps.append(tp)
        if not fids:
            return None
        return (
            idf,
            np.asarray(fids, dtype=np.int32),
            np.asarray(tbs, dtype=np.float32),
            np.asarray(tss, dtype=np.float32),
            np.asarray(tps, dtype=np.float32),
        )


def sigmoid(x):
    return 1.0 / (1.0 + math.exp(-max(-20.0, min(20.0, x))))


def score_and_grad(params, example):
    """Exact forward score & gradient of ListNet softmax loss wrt unconstrained theta."""
    # theta = [log_ws, log_wp, logit_bb, logit_bs, logit_bp, log_k1]
    l_ws, l_wp, lt_bb, lt_bs, lt_bp, l_k1 = params
    ws = math.exp(l_ws)
    wp = math.exp(l_wp)
    bb = sigmoid(lt_bb)
    bs = sigmoid(lt_bs)
    bp = sigmoid(lt_bp)
    k1 = math.exp(l_k1)
    wb = 1.0

    # example: (gold_pos_mask, n_cand, rb, rs, rp, q_terms)
    # q_terms: list of (q_idf_mult, c_idx, tf_b, tf_s, tf_p)
    gold_idx, n_cand, rb, rs, rp, q_terms = example

    nb = np.maximum(1.0 - bb + bb * rb, 0.1)
    ns = np.maximum(1.0 - bs + bs * rs, 0.1)
    np_ = np.maximum(1.0 - bp + bp * rp, 0.1)

    scores = np.zeros(n_cand, dtype=np.float64)
    # Accumulate dscore/dparam only if computing grad
    ds_lws = np.zeros(n_cand, dtype=np.float64)
    ds_lwp = np.zeros(n_cand, dtype=np.float64)
    ds_ltbb = np.zeros(n_cand, dtype=np.float64)
    ds_ltbs = np.zeros(n_cand, dtype=np.float64)
    ds_ltbp = np.zeros(n_cand, dtype=np.float64)
    ds_lk1 = np.zeros(n_cand, dtype=np.float64)

    dnb_dlt = bb * (1.0 - bb) * (rb - 1.0)
    dns_dlt = bs * (1.0 - bs) * (rs - 1.0)
    dnp_dlt = bp * (1.0 - bp) * (rp - 1.0)

    for wq, ci, tb, ts, tp in q_terms:
        cb = tb / nb[ci]
        cs = ts / ns[ci]
        cp = tp / np_[ci]
        ptf = wb * cb + ws * cs + wp * cp
        denom = ptf + k1
        frac = (ptf * (k1 + 1.0)) / denom
        scores[ci] += wq * frac

        # df/dptf = k1*(k1+1) / (ptf + k1)^2
        df_dptf = (wq * k1 * (k1 + 1.0)) / (denom * denom)
        ds_lws[ci] += df_dptf * (ws * cs)
        ds_lwp[ci] += df_dptf * (wp * cp)
        ds_ltbb[ci] += df_dptf * (-wb * cb / nb[ci]) * dnb_dlt[ci]
        ds_ltbs[ci] += df_dptf * (-ws * cs / ns[ci]) * dns_dlt[ci]
        ds_ltbp[ci] += df_dptf * (-wp * cp / np_[ci]) * dnp_dlt[ci]
        # df/dk1 = ptf*(ptf - 1) / (ptf + k1)^2 ; multiply by k1 for d/d(log k1)
        ds_lk1[ci] += wq * (ptf * (ptf - 1.0)) / (denom * denom) * k1

    # Scale-invariant softmax (stops optimizer from cheating by shrinking K1/W_S to reduce outlier CE!)
    # Divide by detached per-query std (temperature tau=2.0 matches sharp top-1 ranking / MRR).
    scale = float(np.std(scores)) + 1e-6
    tau = 2.0
    s_scaled = (scores - scores.max()) / (scale / tau)
    ex = np.exp(s_scaled)
    probs = ex / ex.sum()
    target = np.zeros(n_cand, dtype=np.float64)
    target[gold_idx] = 1.0 / len(gold_idx)
    loss = float(-np.sum(target * np.log(np.maximum(probs, 1e-12))))
    dloss_ds = (probs - target) * (tau / scale)

    grad = np.array([
        np.dot(dloss_ds, ds_lws),
        np.dot(dloss_ds, ds_lwp),
        np.dot(dloss_ds, ds_ltbb),
        np.dot(dloss_ds, ds_ltbs),
        np.dot(dloss_ds, ds_ltbp),
        np.dot(dloss_ds, ds_lk1),
    ], dtype=np.float64)
    return loss, grad, scores


def eval_split(params, examples):
    a1 = a5 = a10 = 0
    mrr = 0.0
    tot_loss = 0.0
    l_ws, l_wp, lt_bb, lt_bs, lt_bp, l_k1 = params
    ws, wp, k1 = math.exp(l_ws), math.exp(l_wp), math.exp(l_k1)
    bb, bs, bp = sigmoid(lt_bb), sigmoid(lt_bs), sigmoid(lt_bp)
    for gold_idx, n_cand, rb, rs, rp, q_terms in examples:
        nb = np.maximum(1.0 - bb + bb * rb, 0.1)
        ns = np.maximum(1.0 - bs + bs * rs, 0.1)
        np_ = np.maximum(1.0 - bp + bp * rp, 0.1)
        sc = np.zeros(n_cand, dtype=np.float32)
        for wq, ci, tb, ts, tp in q_terms:
            ptf = tb / nb[ci] + ws * ts / ns[ci] + wp * tp / np_[ci]
            sc[ci] += wq * (ptf * (k1 + 1.0)) / (ptf + k1)
        mx = float(sc.max())
        ex = np.exp(sc - mx)
        p = ex / ex.sum()
        tot_loss += float(-np.mean(np.log(np.maximum(p[gold_idx], 1e-12))))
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
    return {"n": len(examples), "loss": tot_loss / n, "Any@1": a1 / n, "Any@5": a5 / n, "Any@10": a10 / n, "MRR@10": mrr / n}


def unpack_params(p):
    return {
        "W_B": 1.0,
        "W_S": round(math.exp(p[0]), 4),
        "W_P": round(math.exp(p[1]), 4),
        "B_B": round(sigmoid(p[2]), 4),
        "B_S": round(sigmoid(p[3]), 4),
        "B_P": round(sigmoid(p[4]), 4),
        "K1": round(math.exp(p[5]), 4),
    }


def main():
    t0 = time.perf_counter()
    rows = json.loads(DATA.read_text())
    repos = sorted({r["repo"] for r in rows})
    indexes = {}
    for repo in repos:
        rdir = REPOS / repo.replace("/", "__")
        out_idx = IDX_CACHE / repo.replace("/", "__")
        inv = pathlib.Path(f"{out_idx}.inv")
        if not inv.exists():
            subprocess.run([ZBIN, "b", str(rdir), "-o", str(out_idx)], check=True, capture_output=True)
        indexes[repo] = ZInv3(inv)
    print(f"Loaded {len(indexes)} ZINV3 indexes in {time.perf_counter()-t0:.1f}s")

    # Build examples (using top-80 initial candidate pool from default weights so grad runs fast!)
    MAX_CAND = 80
    examples = []
    for r in rows:
        z = indexes[r["repo"]]
        gold_raw = GOLD_RE.findall(r["patch"])
        gold_fids = [z.path2id[g] for g in gold_raw if g in z.path2id]
        if not gold_fids:
            continue
        toks = split_tokens(r["problem_statement"])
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
        # Ensure at least one gold file is in pool for ranking gradient
        in_pool_gold = [g for g in gold_fids if g in cand_set]
        if not in_pool_gold:
            # skip queries where gold wasn't even in top-80 pool (keeps gradient focused on ranking!)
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
    train_ex = examples[:cut]
    test_ex = examples[cut:]
    print(f"Usable examples: {len(examples)} (train={len(train_ex)}, test={len(test_ex)}, pool={MAX_CAND})")

    # Init at current hardcoded ZINV3 params
    def logit(p): return math.log(p / (1.0 - p))
    params = np.array([
        math.log(2.2), math.log(2.8), logit(0.75), logit(0.45), logit(0.30), math.log(1.2)
    ], dtype=np.float64)
    init_params = params.copy()

    print("INIT params:", unpack_params(params))
    print("INIT train :", eval_split(params, train_ex))
    print("INIT test  :", eval_split(params, test_ex))

    # Adam optimizer with mild L2 regularization toward init
    m = np.zeros_like(params)
    v = np.zeros_like(params)
    lr = 0.08
    beta1, beta2, eps = 0.9, 0.999, 1e-8
    reg = 0.002
    best_mrr = -1.0
    best_params = params.copy()
    batch_size = 128
    steps = 120
    lr = 0.05
    for step in range(1, steps + 1):
        batch = rng.sample(train_ex, min(batch_size, len(train_ex)))
        g_acc = np.zeros_like(params)
        l_acc = 0.0
        for ex in batch:
            loss, g, _ = score_and_grad(params, ex)
            l_acc += loss
            g_acc += g
        g_acc /= len(batch)
        g_acc += reg * (params - init_params)
        m = beta1 * m + (1 - beta1) * g_acc
        v = beta2 * v + (1 - beta2) * (g_acc * g_acc)
        m_hat = m / (1 - beta1 ** step)
        v_hat = v / (1 - beta2 ** step)
        params -= lr * m_hat / (np.sqrt(v_hat) + eps)
        # Keep params in sane range
        params[0] = np.clip(params[0], math.log(0.4), math.log(12.0))
        params[1] = np.clip(params[1], math.log(0.4), math.log(15.0))
        params[2] = np.clip(params[2], -2.5, 2.5)
        params[3] = np.clip(params[3], -2.5, 2.5)
        params[4] = np.clip(params[4], -2.5, 2.5)
        params[5] = np.clip(params[5], math.log(0.4), math.log(4.0))
        if step % 20 == 0 or step == steps:
            tr = eval_split(params, train_ex)
            te = eval_split(params, test_ex)
            print(f"step={step:3d} train_loss={tr['loss']:.4f} tr_A1={tr['Any@1']*100:.2f}% tr_MRR={tr['MRR@10']:.4f} | test_A1={te['Any@1']*100:.2f}% test_MRR={te['MRR@10']:.4f} | {unpack_params(params)}")
            if tr["MRR@10"] > best_mrr:
                best_mrr = tr["MRR@10"]
                best_params = params.copy()

    print("\n=== BEST (selected by TRAIN MRR@10, evaluated on HELD-OUT TEST 30%) ===")
    print("BEST params:", unpack_params(best_params))
    print("INIT test  :", eval_split(init_params, test_ex))
    print("BEST test  :", eval_split(best_params, test_ex))


if __name__ == "__main__":
    main()
