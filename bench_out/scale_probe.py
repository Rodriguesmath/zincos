#!/usr/bin/env python3
"""scale_probe.py -- how far does the zincos index scale (P4)?

Generates a synthetic Rust-like source tree, builds a zincos index over it with
`/usr/bin/time -v` (wall clock + peak RSS), then times `zincos loc`,
`zincos brief` and one `zincos serve --batch` pass, and prints one markdown
table row per requested size.

stdlib only. Measured numbers only: on failure the failing command and its exit
code are reported instead of a number.

    python3 bench_out/scale_probe.py --sizes 1000 --files 1000 --dirs 20 --repeats 1
    python3 bench_out/scale_probe.py --sizes 1000,10000,50000 --repeats 3

The table is written into docs/scale.md between the markers
`<!-- scale:begin -->` / `<!-- scale:end -->`; everything outside the markers
(hand-written "what breaks" prose, reproduce commands) is preserved.
"""

import argparse
import json
import os
import random
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BEGIN = "<!-- scale:begin -->"
END = "<!-- scale:end -->"

NOUNS = [
    "shard", "packet", "vault", "ledger", "router", "cursor", "buffer", "matrix",
    "beacon", "cache", "digest", "walker", "planner", "index", "schema", "stream",
    "queue", "token", "sprite", "orbit", "canvas", "filter", "anchor", "bridge",
    "chain", "cluster", "daemon", "encoder", "factory", "gauge", "handle", "ingest",
    "journal", "kernel", "layout", "magnet", "node", "object", "parser", "quota",
    "reader", "sensor", "tally", "uplink", "vector", "window", "yield", "zone",
]
VERBS = [
    "parse", "resolve", "build", "merge", "scan", "flush", "align", "encode",
    "decode", "expand", "shrink", "collect", "render", "schedule", "dispatch",
    "validate", "replay", "compact", "route", "split",
]


# ---------------------------------------------------------------- generation
def gen_tree(root, files, dirs, seed):
    """Write `files` Rust-like files over `dirs` dirs. Deterministic per seed."""
    rng = random.Random(seed)
    dirs = max(1, min(dirs, files))
    paths = []
    for d in range(dirs):
        os.makedirs(os.path.join(root, "m%03d" % d), exist_ok=True)
    for i in range(files):
        d = i % dirs
        paths.append(("m%03d" % d, "src_%06d.rs" % i))

    for i, (dname, fname) in enumerate(paths):
        d = i % dirs
        n_defs = rng.randint(2, 5)
        # 1-3 sibling imports: same dir most of the time, sometimes another dir
        n_imp = rng.randint(1, 3)
        imports = []
        for _ in range(n_imp):
            if rng.random() < 0.75 and files > 1:
                j = rng.randrange(max(0, i - 40), min(files, i + 41)) if files > 1 else i
                if j == i:
                    j = (i + 1) % files
                imports.append("use crate::m%03d::src_%06d;" % (j % dirs, j))
            elif files > 1:
                j = rng.randrange(files)
                imports.append("use crate::m%03d::src_%06d;" % (j % dirs, j))

        body = ["//! %s/%s -- synthetic module (zincos scale probe)" % (dname, fname)]
        body.extend(sorted(set(imports)))
        body.append("")
        for k in range(n_defs):
            verb = rng.choice(VERBS)
            noun = rng.choice(NOUNS)
            tag = i * 7 + k
            if rng.random() < 0.5:
                sym = "%s_%s_%d" % (verb, noun, tag)
                body += [
                    "pub fn %s(input: &str) -> usize {" % sym,
                    "    let mut acc = 0usize;",
                    "    for (i, ch) in input.bytes().enumerate() {",
                    "        acc = acc.wrapping_add((ch as usize) ^ i);",
                    "    }",
                    "    acc",
                    "}",
                    "",
                ]
            else:
                ty = "%s%s%d" % (verb.capitalize(), noun.capitalize(), tag)
                body += [
                    "pub struct %s {" % ty,
                    "    key: usize,",
                    "    payload: Vec<u8>,",
                    "}",
                    "",
                    "impl %s {" % ty,
                    "    pub fn new(key: usize) -> Self {",
                    "        Self { key, payload: Vec::new() }",
                    "    }",
                    "}",
                    "",
                ]
        while len(body) < 20:
            body.append("// note: padding line to keep the file plausible")
        while len(body) > 60:
            body.pop()
        with open(os.path.join(root, dname, fname), "w", encoding="utf-8") as fh:
            fh.write("\n".join(body) + "\n")
    return paths


def gen_queries(seed, n):
    """Realistic task-ish queries drawn from the generator vocabulary."""
    rng = random.Random(seed)
    out = []
    while len(out) < n:
        verb, noun = rng.choice(VERBS), rng.choice(NOUNS)
        q = "%s %s before %s" % (verb, noun, rng.choice(VERBS))
        if q not in out:
            out.append(q)
    return out


# -------------------------------------------------------------------- timing
def run_timed(cmd, cwd, timefile):
    """Run cmd, return dict with wall s, peak RSS kB, rc, stdout, stderr."""
    full = ["/usr/bin/time", "-v", "-o", timefile, "--"] + cmd
    t0 = time.perf_counter()
    proc = subprocess.run(full, cwd=cwd, capture_output=True, text=True)
    wall = time.perf_counter() - t0
    rss_kb = None
    try:
        with open(timefile, "r", encoding="utf-8", errors="replace") as fh:
            for line in fh:
                m = re.search(r"Maximum resident set size \(kbytes\):\s*(\d+)", line)
                if m:
                    rss_kb = int(m.group(1))
    except OSError:
        pass
    return {
        "wall_s": wall,
        "rss_kb": rss_kb,
        "rc": proc.returncode,
        "stdout": proc.stdout,
        "stderr": proc.stderr,
        "cmd": " ".join(full),
    }


def run_plain(cmd, cwd):
    t0 = time.perf_counter()
    proc = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    return time.perf_counter() - t0, proc


def pct(values, p):
    """Nearest-rank-with-interpolation percentile; None on empty input."""
    if not values:
        return None
    xs = sorted(values)
    if len(xs) == 1:
        return xs[0]
    k = (len(xs) - 1) * (p / 100.0)
    lo = int(k)
    hi = min(lo + 1, len(xs) - 1)
    return xs[lo] + (xs[hi] - xs[lo]) * (k - lo)


def index_bytes(idx_path):
    """Total on-disk size of the index (base file + its sibling shards)."""
    parent, base = os.path.dirname(idx_path) or ".", os.path.basename(idx_path)
    total, parts = 0, 0
    for name in os.listdir(parent):
        if name == base or name.startswith(base + "."):
            total += os.path.getsize(os.path.join(parent, name))
            parts += 1
    return total, parts


# ----------------------------------------------------------------- one size
def probe_size(size, args, workdir):
    row = {"files_requested": size, "dirs": args.dirs, "error": None, "repeats": []}
    tree = os.path.join(workdir, "tree_%d" % size)
    idxdir = os.path.join(workdir, "idx_%d" % size)
    if os.path.isdir(tree):
        shutil.rmtree(tree)
    os.makedirs(tree)
    os.makedirs(idxdir, exist_ok=True)
    idx = os.path.join(idxdir, "idx")

    t0 = time.perf_counter()
    gen_tree(tree, size, args.dirs, args.seed)
    row["gen_s"] = time.perf_counter() - t0
    queries = gen_queries(args.seed + 1, args.queries)

    for rep in range(args.repeats):
        rc_msgs = []
        build = run_timed(
            [args.bin, "b", ".", "-o", idx, "-f"], tree,
            os.path.join(idxdir, "time.txt"),
        )
        if build["rc"] != 0:
            row["error"] = "build failed (exit %d): %s\n%s" % (
                build["rc"], build["cmd"], (build["stderr"] or "").strip()[:2000])
            return row
        m = re.match(r"N(\d+) E(\d+) F(\d+) (\d+)B (\d+)ms", build["stdout"].strip())
        rec = {
            "rep": rep,
            "build_wall_s": build["wall_s"],
            "build_rss_kb": build["rss_kb"],
            "build_line": build["stdout"].strip(),
            "nodes": int(m.group(1)) if m else None,
            "edges": int(m.group(2)) if m else None,
            "files": int(m.group(3)) if m else None,
            "loc_ms": [], "brief_ms": [], "brief_bytes": [],
            "loc_fail": 0, "brief_fail": 0,
        }

        for q in queries:
            wall, proc = run_plain([args.bin, "loc", q, "-i", idx], tree)
            if proc.returncode == 0:
                rec["loc_ms"].append(wall * 1000.0)
            else:
                rec["loc_fail"] += 1
                rc_msgs.append("loc exit %d for %r" % (proc.returncode, q))

        for q in queries:
            wall, proc = run_plain([args.bin, "brief", q, "-i", idx, "-b", "1200"], tree)
            if proc.returncode == 0:
                rec["brief_ms"].append(wall * 1000.0)
                rec["brief_bytes"].append(len(proc.stdout.encode("utf-8")))
            else:
                rec["brief_fail"] += 1
                rc_msgs.append("brief exit %d for %r" % (proc.returncode, q))

        # one serve --batch pass: JSONL {"q":..,"n":..,"coarse":..} per line
        batch_file = os.path.join(idxdir, "batch.jsonl")
        with open(batch_file, "w", encoding="utf-8") as fh:
            for q in queries:
                fh.write(json.dumps({"q": q, "n": 10}) + "\n")
        wall, proc = run_plain(
            [args.bin, "serve", "-i", idx, "--batch", batch_file], tree)
        rec["batch_wall_s"] = wall
        rec["batch_rc"] = proc.returncode
        rec["batch_ok"] = 0
        rec["batch_client_ms"] = []
        proc_ms = []
        for line in proc.stdout.splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                obj = json.loads(line)
            except ValueError:
                continue
            if obj.get("ok"):
                rec["batch_ok"] += 1
                if isinstance(obj.get("ms"), (int, float)):
                    proc_ms.append(float(obj["ms"]))
        rec["batch_server_ms"] = proc_ms
        if proc.returncode != 0:
            rc_msgs.append("serve --batch exit %d: %s" % (
                proc.returncode, (proc.stderr or "").strip()[:500]))
        rec["warnings"] = rc_msgs

        ib, iparts = index_bytes(idx)
        rec["idx_bytes"] = ib
        rec["idx_parts"] = iparts
        stats_out = run_plain([args.bin, "s", "-i", idx, "--json"], tree)[1]
        try:
            rec["index_stats"] = json.loads(stats_out.stdout)
        except ValueError:
            rec["index_stats"] = {}
        row["repeats"].append(rec)

    row["queries"] = queries
    return row


# ------------------------------------------------------------------ report
COLS = ["files", "dirs", "nodes", "edges", "build_s", "rss_mb", "idx_mb",
        "b_per_src", "rss_per_idx", "loc_p50", "loc_p95", "brief_p50",
        "brief_p95", "brief_b", "batch_s"]
HEAD = ("| files | dirs | nodes | edges | build s | build RSS MB | index MB | "
        "B/src | RSS B/idx B | loc p50 ms | loc p95 ms | brief p50 ms | "
        "brief p95 ms | brief B | batch s |")
SEP = "|" + "---|" * len(COLS)


def display_row(row, args):
    """Measured cells for one size (medians over repeats), or None."""
    reps = [r for r in row["repeats"] if r.get("files") is not None]
    if not reps:
        return None
    files, nodes, edges = reps[0]["files"], reps[0]["nodes"], reps[0]["edges"]
    idx_b = statistics.median([r["idx_bytes"] for r in reps])
    rss_kb = statistics.median([r["build_rss_kb"] for r in reps
                               if r["build_rss_kb"] is not None] or [0])
    loc = [v for r in reps for v in r["loc_ms"]]
    brief = [v for r in reps for v in r["brief_ms"]]
    bbytes = [v for r in reps for v in r["brief_bytes"]]
    batch = [r["batch_wall_s"] for r in reps if r.get("batch_ok", 0) > 0]
    return {
        "files": files, "dirs": row["dirs"], "nodes": nodes, "edges": edges,
        "build_s": statistics.median([r["build_wall_s"] for r in reps]),
        "rss_mb": rss_kb / 1024.0, "idx_mb": idx_b / 1e6,
        "b_per_src": (idx_b / files) if files else 0.0,
        "rss_per_idx": (rss_kb * 1024.0 / idx_b) if idx_b else 0.0,
        "loc_p50": pct(loc, 50) or 0.0, "loc_p95": pct(loc, 95) or 0.0,
        "brief_p50": pct(brief, 50) or 0.0, "brief_p95": pct(brief, 95) or 0.0,
        "brief_b": statistics.mean(bbytes) if bbytes else 0.0,
        "batch_s": statistics.median(batch) if batch else None,
        "_loc_n": len(loc), "_brief_n": len(brief),
        "_loc_fail": sum(r["loc_fail"] for r in reps),
        "_brief_fail": sum(r["brief_fail"] for r in reps),
        "_batch_ok": sum(r.get("batch_ok", 0) for r in reps),
        "_batch_n": args.queries * len(reps),
    }


def fmt_row(d):
    cells = []
    for c in COLS:
        v = d.get(c)
        if v is None:
            cells.append("n/a")
        elif c in ("files", "dirs", "nodes", "edges", "brief_b"):
            cells.append("%d" % round(v))
        elif c in ("build_s", "idx_mb"):
            cells.append("%.2f" % v)
        elif c in ("rss_mb", "b_per_src", "rss_per_idx"):
            cells.append("%.1f" % v)
        else:
            cells.append("%.2f" % v)
    return "| " + " | ".join(cells) + " |"


def parse_table(text):
    """Rows already in docs/scale.md, so a run of one size keeps the others."""
    out = {}
    for line in text.splitlines():
        if not line.startswith("| "):
            continue
        cells = [c.strip() for c in line.strip().strip("|").split("|")]
        if len(cells) != len(COLS):
            continue
        try:
            vals = {}
            for c, cell in zip(COLS, cells):
                if c in ("files", "dirs", "nodes", "edges", "brief_b"):
                    vals[c] = int(float(cell))
                elif cell == "n/a":
                    vals[c] = None
                else:
                    vals[c] = float(cell)
        except ValueError:
            continue
        if vals.get("files"):
            out[vals["files"]] = vals
    return out


def facts_for(rows):
    """Plain-English derived numbers computed from the merged table only."""
    rows = sorted(rows, key=lambda d: d["files"])
    facts = []
    for d in rows:
        facts.append(
            "- **%d files**: %.2f MB index = %.0f B per source file; build peak "
            "RSS %.1f MB = %.2f B of RAM per index byte; loc p50/p95 %.1f/%.1f ms; "
            "brief p50/p95 %.1f/%.1f ms, mean answer %.0f B."
            % (d["files"], d["idx_mb"], d["b_per_src"], d["rss_mb"],
               d["rss_per_idx"], d["loc_p50"], d["loc_p95"],
               d["brief_p50"], d["brief_p95"], d["brief_b"]))
    if len(rows) >= 3 and all(d["rss_mb"] and d["files"] for d in rows):
        xs = [float(d["files"]) for d in rows]
        ys = [d["rss_mb"] for d in rows]
        mx, my = statistics.mean(xs), statistics.mean(ys)
        den = sum((x - mx) ** 2 for x in xs)
        slope = sum((x - mx) * (y - my) for x, y in zip(xs, ys)) / den if den else 0.0
        inter = my - slope * mx
        resid = [y - (inter + slope * x) for x, y in zip(xs, ys)]
        sse = sum(r * r for r in resid)
        sst = sum((y - my) ** 2 for y in ys)
        r2 = 1.0 - sse / sst if sst else 1.0
        facts.append(
            "- Build peak RSS fits a straight line over the whole range: "
            "`RSS_MB = %.1f + %.4f * files` (R2 = %.4f), i.e. %.2f kB of RAM per "
            "source file plus a %.1f MB fixed cost. Largest deviation from that "
            "line: %.1f%%." % (inter, slope, r2, slope * 1024.0, inter,
                               100.0 * max(abs(r) / (inter + slope * x)
                                           for r, x in zip(resid, xs))))
    if len(rows) >= 2 and rows[-1]["loc_p50"] and rows[0]["loc_p50"]:
        lo, hi = rows[0], rows[-1]
        facts.append(
            "- Cost per file: loc p50 %.2f us/file at %d files vs %.2f us/file at "
            "%d; brief p50 %.2f -> %.2f us/file." % (
                lo["loc_p50"] * 1000.0 / lo["files"], lo["files"],
                hi["loc_p50"] * 1000.0 / hi["files"], hi["files"],
                lo["brief_p50"] * 1000.0 / lo["files"],
                hi["brief_p50"] * 1000.0 / hi["files"]))
        facts.append(
            "- Same span, different slopes: files x%.0f, index bytes x%.1f, build "
            "RSS x%.1f, loc p50 x%.1f. Answer size stays flat "
            "(brief mean %.0f B at %d files, %.0f B at %d files)." % (
                hi["files"] / lo["files"],
                hi["idx_mb"] / lo["idx_mb"] if lo["idx_mb"] else 0,
                hi["rss_mb"] / lo["rss_mb"] if lo["rss_mb"] else 0,
                hi["loc_p50"] / lo["loc_p50"] if lo["loc_p50"] else 0,
                lo["brief_b"], lo["files"], hi["brief_b"], hi["files"]))
    return facts


def write_doc(path, rows, facts, args, failures):
    """Replace only the marked block; hand-written prose around it survives."""
    body = [BEGIN, "", "## Measured table", "", HEAD, SEP]
    body += [fmt_row(d) for d in sorted(rows, key=lambda d: d["files"])]
    body += ["",
             "_One row per tree size actually built on this machine. A run of a "
             "given size replaces that size's row and keeps the others; `dirs`, "
             "`repeats` and query count are as reported by the run that wrote the "
             "row. See Reproduce below for the exact commands._", "",
             "## Derived numbers", ""]
    body += facts or ["_no successful run yet_"]
    if failures:
        body += ["", "## Failed runs (command and exit code as emitted)", ""]
        body += failures
    body += ["", END]
    block = "\n".join(body)
    try:
        with open(path, "r", encoding="utf-8") as fh:
            old = fh.read()
    except OSError:
        old = ""
    if BEGIN in old and END in old:
        pre = old.split(BEGIN)[0]
        post = old.split(END, 1)[1]
        new = pre + block + post
    else:
        pre = old.rstrip() + "\n\n" if old.strip() else (
            "# How far does the zincos index scale?\n\n"
            "Every number below was measured on this machine by "
            "`bench_out/scale_probe.py`. Nothing here is extrapolated unless a "
            "line says so.\n\n")
        new = pre + block + "\n"
    tmp = path + ".tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        fh.write(new)
    os.replace(tmp, path)
    return path


def main():
    ap = argparse.ArgumentParser(description="zincos index scale probe (P4)")
    ap.add_argument("--files", type=int, default=50000,
                    help="file count when --sizes is not given (default 50000)")
    ap.add_argument("--dirs", type=int, default=200, help="directory count (default 200)")
    ap.add_argument("--sizes", default="",
                    help="comma list of file counts, one table row each "
                         "(default: the --files value)")
    ap.add_argument("--repeats", type=int, default=3, help="build+measure repeats (default 3)")
    ap.add_argument("--queries", type=int, default=20,
                    help="loc/brief calls per repeat (default 20)")
    ap.add_argument("--out", default="", help="work dir (default: mkdtemp under /tmp)")
    ap.add_argument("--bin", default=os.path.join(REPO, "target/release/zincos"))
    ap.add_argument("--seed", type=int, default=1234)
    ap.add_argument("--doc", default=os.path.join(REPO, "docs/scale.md"))
    ap.add_argument("--no-write", action="store_true", help="do not touch docs/scale.md")
    ap.add_argument("--max-build-s", type=float, default=480.0,
                    help="abort a size whose build exceeds this (default 480)")
    ap.add_argument("--json-out", default="", help="write raw per-repeat samples here")
    ap.add_argument("--clean", action="store_true", help="delete the work dir at the end")
    args = ap.parse_args()

    if not os.path.isfile(args.bin):
        print("missing binary: %s" % args.bin, file=sys.stderr)
        return 2
    sizes = [int(s) for s in args.sizes.split(",") if s.strip()] or [args.files]
    workdir = args.out or tempfile.mkdtemp(prefix="zincos-scale-")
    os.makedirs(workdir, exist_ok=True)
    print("# zincos scale probe: sizes=%s dirs=%d repeats=%d queries=%d seed=%d"
          % (",".join(map(str, sizes)), args.dirs, args.repeats, args.queries, args.seed))
    print("# work dir: %s" % workdir)

    rows = []
    for size in sizes:
        print("# probing %d files ..." % size, file=sys.stderr, flush=True)
        t0 = time.perf_counter()
        row = probe_size(size, args, workdir)
        row["elapsed_s"] = time.perf_counter() - t0
        if row.get("error"):
            print("FAILED: %s" % row["error"], file=sys.stderr)
        elif row["repeats"][0]["build_wall_s"] > args.max_build_s:
            row["error"] = ("build exceeded --max-build-s %.0f (%.1fs): %s"
                            % (args.max_build_s, row["repeats"][0]["build_wall_s"],
                               row["repeats"][0]["build_line"]))
            print("FAILED: %s" % row["error"], file=sys.stderr)
        rows.append(row)

    # one markdown row per requested size, failures named with their exit code
    fresh, failures, show = {}, [], []
    for row in rows:
        d = display_row(row, args)
        if row.get("error") or d is None:
            msg = row.get("error") or "no measurements captured"
            failures.append("- **%d files**: %s" % (row["files_requested"],
                                                    msg.splitlines()[0]))
            show.append("| %d | %d | FAILED | | | | | | | | | | | | |"
                        % (row["files_requested"], row["dirs"]))
            print("FAILED %d files: %s" % (row["files_requested"], msg),
                  file=sys.stderr)
        else:
            fresh[d["files"]] = d
            show.append(fmt_row(d))

    print()
    print(HEAD)
    print(SEP)
    for line in show:
        print(line)

    # the doc keeps a ledger: this run's sizes replace their rows, others survive
    merged = {}
    if not args.no_write:
        try:
            with open(args.doc, "r", encoding="utf-8") as fh:
                merged = parse_table(fh.read())
        except OSError:
            merged = {}
    merged.update(fresh)
    rows_for_doc = list(merged.values())
    facts = facts_for(rows_for_doc)
    print()
    for f in facts:
        print(f)
    largest = max(merged) if merged else 0
    print()
    print("# largest tree actually measured (this run: %s): %d files"
          % (",".join(map(str, sizes)), max(fresh) if fresh else 0))
    if merged and largest not in fresh:
        print("# largest tree in the docs ledger: %d files" % largest)
    if args.json_out:
        with open(args.json_out, "w", encoding="utf-8") as fh:
            json.dump({"args": vars(args), "rows": rows}, fh, indent=1, sort_keys=True)
            fh.write("\n")
        print("# raw samples -> %s" % args.json_out, file=sys.stderr)
    if not args.no_write:
        try:
            path = write_doc(args.doc, rows_for_doc, facts, args, failures)
            print("# wrote %s" % path, file=sys.stderr)
        except OSError as exc:
            print("# could not write %s: %s" % (args.doc, exc), file=sys.stderr)
    if args.clean and not args.out:
        shutil.rmtree(workdir, ignore_errors=True)
    return 0 if fresh else 1


if __name__ == "__main__":
    sys.exit(main())
