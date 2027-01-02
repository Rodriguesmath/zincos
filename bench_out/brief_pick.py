#!/usr/bin/env python3
"""Which of the symbols already in hand should `brief` slice?

`loc` hands over up to five symbols per file and `brief` prints one body. That body holds
the edited lines `19.53%` of the time, while *some* symbol in the same five-name list
covers them `55.71%` of the time. The `36pp` between those two numbers is the pick, and
this script asks whether any structure-only rule can claim it.

Every rule is scored twice. The first uses the span rule every other benchmark here uses
(symbol *i* covers up to symbol *i+1*, line-ordered, last one open-ended). The second is
strict: the open-ended last symbol is treated as one line, because that rule is an
artifact of the proxy and a rule that wins loosely and loses strictly has won nothing.

The answer is that they all lose: the gap between consecutive *delivered* names is a
median of one line, so "widest span" degenerates to "last symbol", and what survives is
the text-overlap picker already shipped (`+2.8pp` over taking `loc`'s rank 1). The picker
is at chance against a `1/5` file because the index stores a definition line and no end
line. Extents are the fix; a scoring rule is not.

Usage:
    python3 bench_out/brief_pick.py [--fine FILE] [--scored FILE]
"""

import argparse
import collections
import json
import pathlib
import re

HOME = pathlib.Path.home()
BENCH = HOME / "scratch/zincos_bench"
DATA = BENCH / "data/full.json"
SPLITS = BENCH / "data/splits.json"

FILE_RE = re.compile(r"^diff --git a/(.+?) b/", re.M)
HUNK_RE = re.compile(r"^@@ -(\d+)(?:,(\d+))? \+", re.M)
PATH_RE = re.compile(r"^(\S+) -> (.*)$")
SYM_RE = re.compile(r"(?:([a-zA-Z_]\w*):)?([a-zA-Z_]\w*)@(\d+)")
INF = 1 << 60


def hunks(patch):
    """{path: [(start, end)]} for the a/ side, which is the indexed tree."""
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
    """`path -> f:name@line, ...` into [(path, [(kind, name, line)])] in delivered order."""
    rows = []
    for line in out.splitlines():
        m = PATH_RE.match(line)
        if m:
            rows.append(
                (m.group(1), [(k or "", n, int(x)) for k, n, x in SYM_RE.findall(m.group(2))])
            )
    return rows


def split_ident_tokens(text):
    """Mirror of `dsl::split_ident_tokens`: split at non-alphanumerics and camel humps."""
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
    return [t for t in out if len(t) >= 2]


def text_score(label, goal):
    """The scoring in `brief::pick_best_brief_sym`: 12 exact, 4 token, 2 substring.

    The `+1` for a function kind only applies when the score is nonzero, so it lives at
    the call sites rather than here.
    """
    goal_toks = set(split_ident_tokens(goal))
    low = label.lower()
    stoks = split_ident_tokens(label)
    score = 0
    for gt in goal_toks:
        if low == gt:
            score += 12
        elif gt in stoks:
            score += 4
        elif len(gt) >= 4 and (gt in low or any(len(s) >= 4 and s in gt for s in stoks)):
            score += 2
    return score


def span_end(syms, ln, strict):
    later = [x for _, _, x in syms if x > ln]
    if later:
        return min(later)
    return ln + 1 if strict else INF


def covers(syms, picked, hs, strict):
    ln = picked[2]
    end = span_end(syms, ln, strict)
    return any(ln < h1 and h0 < end for h0, h1 in hs)


def span_len(syms, picked, strict):
    return span_end(syms, picked[2], strict) - picked[2]


def s_text_skip_single_line(syms, goal):
    """Text overlap, but never a symbol whose consecutive-name span is a single line.

    A one-line span is what a type alias or a stub looks like next to the declaration it
    sits above, and slicing it returns the alias instead of the code. Falling through to
    the next-best sibling costs nothing when the alternative is a body with no answer in it.
    """
    if not syms:
        return None
    wide = [s for s in syms if span_len(syms, s, False) > 1] or syms
    best = None
    for s in wide:
        sc = text_score(s[1], goal) + (1 if s[0] == "f" and text_score(s[1], goal) > 0 else 0)
        if best is None or sc > best[0]:
            best = (sc, s)
    return best[1] if best else None


def s_rank1(syms, goal):
    return syms[0] if syms else None


def s_text(syms, goal):
    best = None
    for s in syms:
        sc = text_score(s[1], goal) + (1 if s[0] == "f" and text_score(s[1], goal) > 0 else 0)
        if best is None or sc > best[0]:
            best = (sc, s)
    return best[1] if best else None


def s_widest(syms, goal):
    return max(syms, key=lambda s: span_len(syms, s, False)) if syms else None


def s_text_then_wide(syms, goal):
    scored = [(text_score(s[1], goal), s) for s in syms]
    top = max(sc for sc, _ in scored)
    return max((s for sc, s in scored if sc == top), key=lambda s: span_len(syms, s, False))


def s_wide_then_text(syms, goal):
    return max(syms, key=lambda s: (span_len(syms, s, False), text_score(s[1], goal)))


def s_text_times_wide(syms, goal):
    return max(syms, key=lambda s: (text_score(s[1], goal) + 1) * span_len(syms, s, False))


def s_exact_name(syms, goal):
    toks = set(split_ident_tokens(goal))
    named = [s for s in syms if s[1].lower() in toks]
    return max(named or syms, key=lambda s: span_len(syms, s, False))


STRATEGIES = {
    "rank 1 (loc's order)": s_rank1,
    "text overlap (shipped)": s_text,
    "text, skip 1-line spans": s_text_skip_single_line,
    "widest span": s_widest,
    "text, then widest": s_text_then_wide,
    "widest, then text": s_wide_then_text,
    "text x widest": s_text_times_wide,
    "exact name, then widest": s_exact_name,
}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--fine", default="/tmp/fine2294.jsonl")
    ap.add_argument("--scored", default="/tmp/final.jsonl")
    args = ap.parse_args()

    gold = {r["instance_id"]: r for r in json.loads(DATA.read_text())}
    def rows_of(path):
        for line in open(path):
            if line.strip():
                yield json.loads(line)

    fine = {r["instance_id"]: r["out"] for r in rows_of(args.fine)}
    scored = {r["instance_id"]: r for r in rows_of(args.scored)}
    holdout = set(json.load(open(SPLITS))["holdout_repos"])

    rows = []
    for iid, out in fine.items():
        r, s = gold.get(iid), scored.get(iid)
        if r is None or s is None or not (s.get("servable_gold") or []):
            continue
        dl = delivered(out)
        if not dl or not dl[0][1]:
            continue
        path, syms = dl[0]
        hs = hunks(r["patch"]).get(path, [])
        rows.append((r["repo"] in holdout, r["problem_statement"], syms, hs))

    print(f"{len(rows)} answerable queries, top candidate's symbol list")
    ceiling = sum(1 for _, _, syms, hs in rows if any(covers(syms, s, hs, False) for s in syms))
    print(f"ceiling: some symbol covers the hunk = {100 * ceiling / len(rows):5.2f}%"
          f"  (n={len(rows)}; `anchor_calibration.py` reports list@1 for the same claim)\n")
    header = f"{'picker':26s} {'loose':>7s} {'strict':>7s} {'holdout':>8s}"
    print(header)
    print("-" * len(header))
    for name, fn in STRATEGIES.items():
        loose = strict = hold = 0
        for is_hold, goal, syms, hs in rows:
            p = fn(syms, goal)
            if p is None or not hs:
                continue
            if covers(syms, p, hs, False):
                loose += 1
                strict += covers(syms, p, hs, True)
                hold += is_hold
        n = len(rows)
        print(f"{name:26s} {100 * loose / n:6.2f}% {100 * strict / n:6.2f}% {100 * hold / n:7.2f}%")


if __name__ == "__main__":
    main()
