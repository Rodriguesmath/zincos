#!/usr/bin/env python3
"""Does the first answer contain the edit, and can the tool say how often?

`Any@k` grades the ranker. An agent pays for a different thing: whether the answer it
receives actually contains the lines that need to change. This measures that directly,
using the gold patch's hunks against the symbols `loc` delivers:

  anchor@1     the first candidate lists a symbol whose span covers a hunk
  anchor@list  any of the delivered candidates does

Spans are reconstructed from the delivered `name@line` pairs: symbol i covers
[line_i, line_i+1), and the last symbol of a file is open-ended. That is exact for the
orderings `loc` prints and slightly generous for the final symbol, which is why the
first-candidate number is the one to trust and the list number is quoted with it.

It also fits `policy::anchor_confidence`. The two inputs -- the top score and its margin
over rank 2 -- are already computed and monotone in the outcome, but a raw score is not
a probability: `1.12` reads as high and is right about half the time. The fit is trained
on the 8 training repos and reported on the 4 held-out ones, so the reliability table is
an out-of-sample claim.

Usage:
    python3 bench_out/anchor_calibration.py [--scored FILE] [--fine FILE] [--rebuild]

    --scored  eval_full_ram.py --save output (needs top10_scores and top10_files)
    --fine    cache of `loc` fine mode per instance; built on first run
    --rebuild rebuild the fine cache

The `FINE_SYMBOLS_PER_PATH` sweep in `policy.rs` is measured by editing that constant,
rebuilding, and re-running this script; the numbers in its doc comment come from here.
"""
import argparse
import collections
import concurrent.futures
import json
import os
import pathlib
import re
import subprocess
import sys

HOME = pathlib.Path.home()
BENCH = HOME / "scratch/zincos_bench"
DATA = BENCH / "data/full.json"
SPLITS = BENCH / "data/splits.json"
IDX_DIR = BENCH / "zinv3_head_idx"
DEFAULT_BIN = str(HOME / "Zincos/target/release/zincos")

FILE_RE = re.compile(r"^diff --git a/(.+?) b/", re.M)
HUNK_RE = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+", re.M)
PATH_RE = re.compile(r"^(\S+) -> (.*)$")
SYM_RE = re.compile(r"([a-zA-Z_]\w*)@(\d+)")


def hunks(patch):
    """{path: [(start, end)]} for the a/ side of the patch, which is the indexed tree."""
    out = collections.defaultdict(list)
    current = None
    for line in patch.splitlines():
        m = FILE_RE.match(line)
        if m:
            current = m.group(1)
            continue
        h = HUNK_RE.match(line)
        if h and current:
            start = int(h.group(1))
            length = int(h.group(2) or 1)
            out[current].append((start, start + max(length, 1)))
    return out


def delivered(out):
    """`path -> f:name@line, ...` into [(path, [(name, line)])] in delivered order."""
    rows = []
    for line in out.splitlines():
        m = PATH_RE.match(line)
        if m:
            rows.append((m.group(1), [(n, int(x)) for n, x in SYM_RE.findall(m.group(2))]))
    return rows


def spans(syms):
    """[(start, end)] per symbol, using the next symbol's start as this one's end."""
    ordered = sorted((line, name) for name, line in syms)
    return [
        (line, ordered[i + 1][0] if i + 1 < len(ordered) else None)
        for i, (line, _) in enumerate(ordered)
    ]


def covers(spans_, hunks_):
    for start, end in spans_:
        for h_start, h_end in hunks_:
            if (end is None and h_start >= start) or (end is not None and start < h_end and h_start < end):
                return True
    return False


def anchor(row, fine, data):
    """(list_at_rank1, covered_anywhere) or None when the patch has no hunks.

    `list_at_rank1` is the top candidate's *symbol list* covering a hunk, not the one body
    the brief prints: with five symbols in hand, some of them covering is a different --
    and much easier -- claim than the one symbol `pick_best_brief_sym` chooses being the
    right one. `pick_at_rank1` measures the second, and the gap between them is the
    headroom in the pick rather than in the ranking.
    """
    h = hunks(data[row["instance_id"]]["patch"])
    rows = delivered(fine.get(row["instance_id"], ""))
    if not h or not rows:
        return None
    first = None
    anywhere = False
    for index, (path, syms) in enumerate(rows):
        hk = h.get(path)
        if not hk or not syms:
            continue
        hit = covers(spans(syms), hk)
        if hit:
            anywhere = True
            if index == 0:
                first = True
            break
    return (bool(first), anywhere)


def covered_within(row, fine, data, k):
    """Does one of the first `k` candidates hold a hunk? The widening curve."""
    h = hunks(data[row["instance_id"]]["patch"])
    rows = delivered(fine.get(row["instance_id"], ""))[:k]
    if not h or not rows:
        return None
    for path, syms in rows:
        hk = h.get(path)
        if hk and syms and covers(spans(syms), hk):
            return True
    return False


def split_ident_tokens(text):
    """Mirror of `dsl::split_ident_tokens`: stop at non-alphanumerics and at camel humps."""
    out, current = [], ""
    chars = list(text)
    for i, c in enumerate(chars):
        if not c.isalnum():
            if current:
                out.append(current.lower())
                current = ""
            continue
        prev_lower = i > 0 and chars[i - 1].islower()
        next_lower = i + 1 < len(chars) and chars[i + 1].islower()
        if c.isupper() and current and (prev_lower or next_lower):
            out.append(current.lower())
            current = ""
        current += c
    if current:
        out.append(current.lower())
    return out


def pick_best_brief_sym(syms_s, goal):
    """Mirror of `brief::pick_best_brief_sym` (12 exact / 4 token / 2 substring, +1 for `f`).

    Kept in step with the Rust by hand, so a change there is a change here. It exists to
    make the brief numbers in `BRIEF_MAX_CANDIDATES` checkable: which body the brief
    slices is a Rust decision, and a benchmark that guessed a different one would report
    a number for a tool nobody ships.
    """
    goal_toks = sorted({t for t in split_ident_tokens(goal) if len(t) >= 2})
    best = None
    for raw in syms_s.split(","):
        entry = raw.strip()
        if "@" not in entry:
            continue
        sym_part, ln_s = entry.rsplit("@", 1)
        try:
            line = int(ln_s.strip())
        except ValueError:
            continue
        if ":" in sym_part:
            kind, label = sym_part.rsplit(":", 1)
            kind, label = kind.strip(), label.strip()
        else:
            kind, label = "", sym_part.strip()
        low = label.lower()
        tokens = split_ident_tokens(label)
        score = 0
        for gt in goal_toks:
            if low == gt:
                score += 12
            elif gt in tokens:
                score += 4
            elif len(gt) >= 4 and (gt in low or any(len(t) >= 4 and t in gt for t in tokens)):
                score += 2
        if score > 0 and kind == "f":
            score += 1
        # Ties keep the one `loc` printed first, which is its own relevance order -- the
        # Rust keeps the first it sees, and adding a line-order tie-break here would hide
        # a divergence between this mirror and the shipped picker.
        if best is None or score > best[2]:
            best = (label, line, score)
    return (best[0], best[1]) if best else None


def delivered_raw(out):
    """[(path, "f:name@line, ...")] keeping the kind prefix `pick_best_brief_sym` reads."""
    rows = []
    for line in out.splitlines():
        m = PATH_RE.match(line)
        if m:
            rows.append((m.group(1), m.group(2).strip()))
    return rows


def pick_at_rank1(row, fine, data):
    """Does the body `brief` would slice from the top candidate hold a hunk?

    Same span rule as `anchor`, but only for the symbol `pick_best_brief_sym` picks. The
    difference between this and `list@1` is what the picker is worth.
    """
    h = hunks(data[row["instance_id"]]["patch"])
    rows = delivered_raw(fine.get(row["instance_id"], ""))
    if not h or not rows:
        return 0
    path, syms_s = rows[0]
    hk = h.get(path)
    if not hk:
        return 0
    picked = pick_best_brief_sym(syms_s, data[row["instance_id"]]["problem_statement"])
    if picked is None:
        return 0
    spans_ = dict((name, (start, end)) for (name, (start, end)) in
                  zip((n for n, _ in syms_of(syms_s)), spans(syms_of(syms_s))))
    span = spans_.get(picked[0])
    if span is None:
        return 0
    start, end = span
    return int(any((end is None and h0 >= start) or (end is not None and start < h1 and h0 < end)
                   for h0, h1 in hk))


def syms_of(syms_s):
    """`f:name@line, ...` -> [(name, line)] in delivered order."""
    return [(n, int(x)) for n, x in SYM_RE.findall(syms_s)]


def brief_slice_holds(row, fine, data, k):
    """Does the body the brief would slice, within the first `k` candidates, hold a hunk?

    The span is reconstructed from the candidate's own symbol list (the next listed
    symbol bounds this one), which is the same proxy the anchor metrics use. It bounds
    the real answer rather than reproducing `extract_from_line`, which needs the tree.
    """
    h = hunks(data[row["instance_id"]]["patch"])
    rows = delivered_raw(fine.get(row["instance_id"], ""))
    if not h or not rows:
        return None
    for path, syms_s in rows[:k]:
        hk = h.get(path)
        picked = pick_best_brief_sym(syms_s, data[row["instance_id"]]["problem_statement"])
        if not hk or not picked:
            continue
        line = picked[1]
        listed = sorted(int(x) for x in re.findall(r"@(\d+)", syms_s))
        later = [x for x in listed if x > line]
        end = later[0] if later else None
        for h_start, h_end in hk:
            if (end is None and h_start >= line) or (end is not None and line < h_end and h_start < end):
                return True
    return False


def build_fine(bin_path, rows, out_path):
    by_repo = collections.defaultdict(list)
    for row in rows:
        by_repo[row["repo"]].append(row)

    def one(repo):
        idx = str(IDX_DIR / repo.replace("/", "__"))
        local = []
        proc = subprocess.Popen(
            [bin_path, "serve", "-i", idx, "--stdio"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        )
        proc.stdin.write('{"cmd":"ping"}\n')
        proc.stdin.flush()
        proc.stdout.readline()
        for row in by_repo[repo]:
            req = json.dumps(
                {"cmd": "loc", "q": row["problem_statement"], "n": 10, "coarse": False}
            )
            proc.stdin.write(req + "\n")
            proc.stdin.flush()
            resp = json.loads(proc.stdout.readline())
            local.append({"instance_id": row["instance_id"], "out": resp.get("out", "")})
        proc.stdin.write('{"cmd":"quit"}\n')
        proc.stdin.flush()
        proc.wait()
        return local

    done = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=min(os.cpu_count() or 1, 6)) as ex:
        for chunk in ex.map(one, sorted(by_repo)):
            done.extend(chunk)
    with open(out_path, "w") as f:
        for row in done:
            f.write(json.dumps(row) + "\n")
    return {r["instance_id"]: r["out"] for r in done}


def fit_logistic(xs, ys, iters=4000, lr=0.5, l2=1e-4):
    """Two-feature logistic by gradient descent, standardized; no dependencies."""
    n = len(ys)
    mu = [sum(x[i] for x in xs) / n for i in range(2)]
    sd = [(sum((x[i] - mu[i]) ** 2 for x in xs) / n) ** 0.5 or 1.0 for i in range(2)]
    w = [0.0, 0.0]
    b = 0.0
    for _ in range(iters):
        gw = [0.0, 0.0]
        gb = 0.0
        for x, y in zip(xs, ys):
            z = w[0] * (x[0] - mu[0]) / sd[0] + w[1] * (x[1] - mu[1]) / sd[1] + b
            p = 1.0 / (1.0 + pow(2.718281828459045, -z))
            g = p - y
            gw[0] += g * (x[0] - mu[0]) / sd[0]
            gw[1] += g * (x[1] - mu[1]) / sd[1]
            gb += g
        w[0] -= lr * (gw[0] / n + l2 * w[0])
        w[1] -= lr * (gw[1] / n + l2 * w[1])
        b -= lr * gb / n
    # back to raw units: z = a0*top + a1*peak + a2
    a0 = w[0] / sd[0]
    a1 = w[1] / sd[1]
    a2 = b - (w[0] * mu[0] / sd[0] + w[1] * mu[1] / sd[1])
    return a0, a1, a2


def reliability(xs, ys, coef, bins=5):
    a0, a1, a2 = coef
    scored = []
    for x, y in zip(xs, ys):
        p = 1.0 / (1.0 + pow(2.718281828459045, -(a0 * x[0] + a1 * x[1] + a2)))
        scored.append((p, y))
    scored.sort()
    size = len(scored) // bins or 1
    rows = []
    for i in range(bins):
        chunk = scored[i * size: (i + 1) * size] if i < bins - 1 else scored[i * size:]
        if not chunk:
            continue
        rows.append(
            (
                sum(p for p, _ in chunk) / len(chunk),
                sum(y for _, y in chunk) / len(chunk),
                len(chunk),
            )
        )
    ece = sum(abs(p - o) * n for p, o, n in rows) / len(scored)
    return rows, ece


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=DEFAULT_BIN)
    ap.add_argument("--scored", default="/tmp/scored.jsonl")
    ap.add_argument("--fine", default="/tmp/fine2294.jsonl")
    ap.add_argument("--rebuild", action="store_true")
    args = ap.parse_args()

    scored_path = pathlib.Path(args.scored)
    if not scored_path.is_file():
        sys.exit(f"missing {scored_path}: run `python3 bench_out/eval_full_ram.py --save {scored_path}`")
    rows = [json.loads(l) for l in open(scored_path) if l.strip()]
    if "answerable" not in rows[0] or "top10_scores" not in rows[0]:
        sys.exit("needs an eval with the servability filter and --scores; re-run eval_full_ram.py")
    rows = [r for r in rows if r["answerable"] and r["top10_scores"]]
    data = {r["instance_id"]: r for r in json.loads(DATA.read_text())}
    holdout = set(json.load(open(SPLITS))["holdout_repos"])

    fine_path = pathlib.Path(args.fine)
    if args.rebuild or not fine_path.is_file():
        print(f"building fine-mode dump for {len(rows)} instances -> {fine_path}")
        fine = build_fine(args.bin, [data[r["instance_id"]] for r in rows], fine_path)
    else:
        fine = {json.loads(l)["instance_id"]: json.loads(l)["out"] for l in open(fine_path) if l.strip()}

    xs, ys, is_holdout = [], [], []
    first_hits = list_hits = picked_hits = 0
    chars = 0
    for row in rows:
        got = anchor(row, fine, data)
        if got is None:
            continue
        first, anywhere = got
        first_hits += first
        list_hits += anywhere
        picked_hits += pick_at_rank1(row, fine, data)
        chars += len(fine.get(row["instance_id"], ""))
        scores = row["top10_scores"]
        if len(scores) < 2 or not scores[0] or not scores[1]:
            continue
        xs.append([scores[0], scores[0] / scores[1]])
        ys.append(1.0 if first else 0.0)
        is_holdout.append(row["repo"] in holdout)

    n = len(rows)
    print(f"delivered answer, {n} answerable queries")
    print(f"  list@1      = {first_hits / n * 100:5.2f}%   (some delivered symbol covers)")
    print(f"  pick@1      = {picked_hits / n * 100:5.2f}%   (the one body brief slices)")
    print(f"  anchor@list = {list_hits / n * 100:5.2f}%")
    print(f"  cost        = {chars / n / 4:.0f} tokens/query (loc lines only)")

    # The low-confidence marker fires below this score, and its advice is a claim about
    # exactly this group: widening the reading list instead of falling back to grep.
    low = [r for r in rows if r["top10_scores"][0] < 0.96]
    if low:
        print(f"\nlow-confidence marker fires (top_score < 0.96), n={len(low)}")
        for k in (1, 3, 10):
            got = [covered_within(r, fine, data, k) for r in low]
            got = [g for g in got if g is not None]
            if got:
                print(f"  anchor within first {k:2d} candidates = {sum(got) / len(got) * 100:5.2f}%")

    # What `brief` delivers: one sliced body, or three once the low-confidence marker
    # tells it to widen (BRIEF_MAX_CANDIDATES).
    print("\nbrief, body the caller receives (proxy: symbol span from the candidate's list)")
    for label, subset in (("all", rows), ("low-confidence group", low)):
        if not subset:
            continue
        for k in (1, 2, 3):
            got = [brief_slice_holds(r, fine, data, k) for r in subset]
            got = [g for g in got if g is not None]
            if got:
                print(f"  {label:20s} k={k}  holds the edit = {sum(got) / len(got) * 100:5.2f}%")

    train = [i for i, h in enumerate(is_holdout) if not h]
    hold = [i for i, h in enumerate(is_holdout) if h]
    coef = fit_logistic([xs[i] for i in train], [ys[i] for i in train])
    print(f"\nfitted logit = {coef[0]:.4f}*top + {coef[1]:.4f}*peak + {coef[2]:.4f}")
    print("  (policy.rs pins these; a change here is a change to the shipped estimate)")
    for label, idx in (("train", train), ("holdout", hold)):
        if not idx:
            continue
        table, ece = reliability([xs[i] for i in idx], [ys[i] for i in idx], coef)
        base = sum(ys[i] for i in idx) / len(idx) * 100
        print(f"\n  {label:8s} n={len(idx):4d}  base={base:5.2f}%  ECE={ece * 100:.2f}pp")
        for predicted, observed, count in table:
            print(f"     predicted {predicted:.3f}  observed {observed * 100:5.2f}%  n={count:4d}")


if __name__ == "__main__":
    main()
