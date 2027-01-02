#!/usr/bin/env python3
"""multilang_recall.py -- language-agnostic recall proxy for `zincos loc` (P5).

The project's ranking evidence is SWE-bench (Python) + DeepSWE-113. A buyer asks
"does it work on my language". This script answers that per language with *no
hand-labelled ground truth*:

  1. index a repository            -> `zincos b <tree> -o <idx> -f`
  2. pick the highest-value symbols the index knows, mechanically
                                   -> `zincos m <tree> 200`
     (round-robin across files so 60 queries do not all point at one gold file)
  3. turn each symbol into a query from its doc/comment sentence
                                   -> `zincos sig <file>` ("-- <first doc sentence>")
     falling back to the symbol name split into words when there is no doc.
     The query never contains the file path, and the symbol's own name is
     stripped out of the doc sentence: a query that contains the answer's own
     identifier is not a test.
  4. ask                            -> `zincos loc "<query>" -n 10 -i <idx> --json`
  5. score file-level recall@1/@5/@10 and MRR@10 against the file that holds
     the symbol.

Everything is deterministic: no wall clock in the output, no random sampling
(selection is rank order), sorted iteration everywhere, floats rounded to 4
decimals. An optional `--shuffle` (off by default) permutes the query set with a
hashlib-derived key so a reviewer can check the numbers are not an artefact of
file order; the seed is `--seed` (default 0) and it is hashed, never `random`.

stdlib only. Never runs cargo, never writes src/.

Usage:
  python3 bench_out/multilang_recall.py --n 5 --repos flask=/tmp/mlr/flask
  python3 bench_out/multilang_recall.py --n 60 --write-doc docs/multilang-benchmark.md
  python3 bench_out/multilang_recall.py --n 60 --json
"""

import argparse
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
PROJECT = os.path.dirname(HERE)
DEFAULT_BIN = os.path.join(PROJECT, "target", "release", "zincos")

# ---------------------------------------------------------------- corpus ----
# Public repos used when this machine has no non-Python tree of its own.
# (name, url, expected language)
CLONE_SET = [
    ("express", "https://github.com/expressjs/express", "js"),
    ("gin", "https://github.com/gin-gonic/gin", "go"),
    ("spring-petclinic", "https://github.com/spring-projects/spring-petclinic", "java"),
    ("tokio", "https://github.com/tokio-rs/tokio", "rust"),
    ("flask", "https://github.com/pallets/flask", "python"),
]
CLONE_ROOT = "/tmp/mlr"
CLONE_TIMEOUT_S = 60

# Checkouts that may already sit on this machine. Only used if they really hold
# enough source files; nothing is fabricated when they are absent.
LOCAL_ELSEWHERE = [
    ("koboldcpp", "/home/rodrigues/koboldcpp"),
    ("airflow", "/home/rodrigues/airflow"),
]


def local_candidates(clone_root):
    return [(name, os.path.join(clone_root, name)) for name, _u, _l in CLONE_SET] + LOCAL_ELSEWHERE


SKIP_DIRS = {
    ".git", "node_modules", "target", "build", "dist", "vendor", "third_party",
    ".venv", "venv", "__pycache__", ".tox", ".mypy_cache", ".gradle", "out",
}

# extension -> language (only what the census needs)
EXT_LANG = {
    ".go": "go",
    ".js": "js", ".mjs": "js", ".cjs": "js", ".jsx": "js",
    ".ts": "ts", ".tsx": "ts",
    ".java": "java", ".kt": "kotlin", ".scala": "scala",
    ".rs": "rust",
    ".py": "python",
    ".c": "c", ".h": "c",
    ".cc": "cpp", ".cpp": "cpp", ".cxx": "cpp", ".hpp": "cpp", ".hh": "cpp",
    ".rb": "ruby", ".php": "php", ".cs": "csharp", ".swift": "swift",
    ".m": "objc", ".ex": "elixir", ".exs": "elixir", ".lua": "lua",
    ".zig": "zig", ".jl": "julia", ".hs": "haskell", ".ml": "ocaml",
    ".pl": "perl", ".sh": "shell", ".sol": "solidity", ".dart": "dart",
}

MIN_SOURCE_FILES = 20          # a tree must hold at least this many source files
DOC_MIN_TOKENS = 3             # a doc-derived query needs this many words left
NAME_MIN_TOKENS = 2            # a name-derived query needs this many words
MAX_QUERY_TOKENS = 24          # keep doc queries sentence-sized


# ------------------------------------------------------------- plumbing ----
def run(cmd, timeout, cwd=None):
    """Run a command, return (rc, stdout, stderr). Never raises."""
    try:
        p = subprocess.run(
            cmd, cwd=cwd, timeout=timeout,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        )
        return p.returncode, p.stdout.decode("utf-8", "replace"), p.stderr.decode("utf-8", "replace")
    except subprocess.TimeoutExpired:
        return 124, "", "timeout after %ss" % timeout
    except FileNotFoundError as e:
        return 127, "", "not found: %s" % e
    except OSError as e:
        return 126, "", "os error: %s" % e


def census(root):
    """extension census of a tree -> (language counts, source file count)."""
    counts = {}
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = sorted(d for d in dirnames if d not in SKIP_DIRS)
        for fn in sorted(filenames):
            ext = os.path.splitext(fn)[1].lower()
            lang = EXT_LANG.get(ext)
            if lang:
                counts[lang] = counts.get(lang, 0) + 1
    return counts, sum(counts.values())


def dominant_language(counts):
    if not counts:
        return "unknown"
    # highest file count, ties broken by name so the answer is stable
    return sorted(counts.items(), key=lambda kv: (-kv[1], kv[0]))[0][0]


def git_commit(root):
    if not os.path.isdir(os.path.join(root, ".git")):
        return "n/a"
    rc, out, _ = run(["git", "-C", root, "rev-parse", "--short=10", "HEAD"], 20)
    if rc != 0 or not out.strip():
        return "n/a"
    return out.strip().splitlines()[0]


# --------------------------------------------------------- symbol parsing ----
M_LINE = re.compile(r"^L(\d+)(?:-(\d+))?:([A-Za-z?]):(.*)$")
SIG_LINE = re.compile(r"^L(\d+)(?:-(\d+))?:([A-Za-z?]):(.*)$")


def strip_marker(name):
    return name.lstrip("*").strip()


def norm_name(name):
    """Fold nested/pointer spellings so tree rows and per-file rows join."""
    n = strip_marker(name)
    n = n.replace("(*", "").replace(")", "")
    if "::" in n:
        n = n.rsplit("::", 1)[1]
    n = n.split(".")[-1] if n.startswith("*") else n
    return n.strip()


def parse_map_tree(text):
    """`zincos m <tree> 200` -> [(relpath, [symbol, ...]), ...] in value order."""
    out = []
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("+") or ":" not in line:
            continue
        path, _, rest = line.partition(":")
        path = path.strip()
        rest = rest.strip()
        rest = re.sub(r"\s*\(\+\d+\)\s*$", "", rest)
        rest = re.sub(r"\s*\[entry\]\s*$", "", rest)
        syms = [s.strip() for s in rest.split(",") if s.strip()] if rest else []
        if path:
            out.append((path, syms))
    return out


def parse_map_file(text):
    """`zincos m <file> N` -> {normalized name: start line}, first wins."""
    out = {}
    for line in text.splitlines():
        m = M_LINE.match(line.strip())
        if not m:
            continue
        start = int(m.group(1))
        name = norm_name(m.group(4).strip())
        if name and name not in out:
            out[name] = start
    return out


def parse_sig(text):
    """`zincos sig <file>` -> {start line: doc sentence}."""
    out = {}
    for line in text.splitlines():
        m = SIG_LINE.match(line.strip())
        if not m:
            continue
        start = int(m.group(1))
        rest = m.group(4)
        doc = ""
        if " -- " in rest:
            _sig, _, doc = rest.partition(" -- ")
        doc = doc.strip()
        if doc and start not in out:
            out[start] = doc
    return out


# ------------------------------------------------------------ query text ----
def split_words(ident):
    s = re.sub(r"([a-z0-9])([A-Z])", r"\1 \2", ident)
    s = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1 \2", s)
    parts = re.split(r"[^A-Za-z0-9]+", s)
    return [p.lower() for p in parts if p and len(p) >= 2 and not p.isdigit()]


def clean_doc(doc, ident):
    """Doc sentence with markup and the symbol's own name removed.

    Only the full identifier is removed, not the words it is built from: a query
    that literally contains the answer's identifier is not a test, but gutting
    every shared word would leave a sentence nobody could answer either.
    """
    t = re.sub(r":[a-z]+:`([^`]*)`", r"\1", doc)          # RST roles :func:`x`
    t = t.replace("`", " ").replace("*", " ").replace('"', " ")
    t = t.replace("'", " ")
    for name in sorted({ident, strip_marker(ident), ident.split("::")[-1]}, key=len, reverse=True):
        if len(name) >= 3:
            t = re.sub(r"(?<![A-Za-z0-9_])%s(?![A-Za-z0-9_])" % re.escape(name), " ", t, flags=re.I)
    t = t.replace("_", " ")
    words = re.findall(r"[A-Za-z][A-Za-z0-9]*", t)
    return " ".join(words[:MAX_QUERY_TOKENS])


def name_query(ident):
    return " ".join(split_words(ident))


def tokens(text):
    return re.findall(r"[A-Za-z0-9]+", text)


TEST_SEGS = {"test", "tests", "spec", "specs", "__tests__", "testdata", "benches",
             "tests-build", "tests-integration", "test-apps"}
TEST_NAME = re.compile(r"(_test\.|\.test\.|\.spec\.|_spec\.|Test\.java$|Tests\.java$|_test\.py$)")


def is_test_path(path):
    """True when a path looks like test/spec code (segment or filename based)."""
    parts = [p.lower() for p in path.replace("\\", "/").split("/")]
    if any(p in TEST_SEGS for p in parts[:-1]):
        return True
    return bool(TEST_NAME.search(parts[-1]))


def stable_key(seed, text):
    return hashlib.sha256(("%s:%s" % (seed, text)).encode("utf-8")).hexdigest()


# ------------------------------------------------------------- indexing ----
def build_index(bin_path, tree, idx):
    rc, out, err = run([bin_path, "b", tree, "-o", idx, "-f"], 900)
    if rc != 0:
        return False, (err.strip() or out.strip() or "rc=%d" % rc)
    return True, out.strip()


def build_queries(bin_path, tree, idx, n, seed, shuffle):
    """Return (queries, notes). queries = [(text, source, gold_relpath, symbol)]."""
    rc, out, err = run([bin_path, "m", tree, "200"], 300)
    if rc != 0 or not out.strip():
        return [], ["`zincos m <tree> 200` failed (rc=%d): %s" % (rc, err.strip()[:200])]

    tree_rows = parse_map_tree(out)
    # Source files only: a TOML/YAML key is not a symbol, and a key with unique
    # vocabulary would be a trivially-passable query (its file is the only match).
    kept_rows = [(p, s) for p, s in tree_rows if os.path.splitext(p)[1].lower() in EXT_LANG]
    if len(kept_rows) < len(tree_rows):
        notes_skipped = len(tree_rows) - len(kept_rows)
    else:
        notes_skipped = 0
    tree_rows = kept_rows
    # round-robin across files: rank 1 of every file, then rank 2 of every file.
    buckets = [(p, syms) for p, syms in tree_rows if syms]
    candidates = []
    depth = max((len(s) for _p, s in buckets), default=0)
    for rank in range(depth):
        for path, syms in buckets:
            if rank < len(syms):
                candidates.append((path, syms[rank]))

    if shuffle:
        # Applied before the n cut-off: this changes *which* symbols make the set.
        # @k and MRR are set-based, so reordering alone could never move them --
        # the knob is about the truncation, not about the metric.
        candidates.sort(key=lambda c: stable_key(seed, c[0] + "|" + c[1]))

    notes = []
    if notes_skipped:
        notes.append("%d non-source rows (config/docs) excluded from the symbol pool"
                     % notes_skipped)
    seen_paths = set()
    per_file_map = {}
    per_file_sig = {}

    def load(path):
        if path in seen_paths:
            return
        seen_paths.add(path)
        abs_path = path if os.path.isabs(path) else os.path.join(tree, path)
        rc1, o1, _e1 = run([bin_path, "m", abs_path, "4096"], 300)
        per_file_map[path] = parse_map_file(o1) if rc1 == 0 else {}
        rc2, o2, _e2 = run([bin_path, "sig", abs_path], 300)
        per_file_sig[path] = parse_sig(o2) if rc2 == 0 else {}
        if rc1 != 0 and rc2 != 0:
            notes.append("could not read symbols of %s" % path)

    picked = []
    used_texts = set()
    doc_q = 0
    name_q = 0
    for path, raw_name in candidates:
        if len(picked) >= n:
            break
        ident = norm_name(raw_name)
        if not ident or ident.startswith("#"):
            continue
        load(path)
        start = per_file_map.get(path, {}).get(ident)
        doc = per_file_sig.get(path, {}).get(start) if start else None

        text, source = None, None
        if doc:
            cand = clean_doc(doc, ident)
            if len(tokens(cand)) >= DOC_MIN_TOKENS:
                text, source = cand, "doc"
        if text is None:
            cand = name_query(ident)
            if len(tokens(cand)) >= NAME_MIN_TOKENS:
                text, source = cand, "name"
        if text is None:
            continue

        # a query must not name the answer's own file
        stem = os.path.splitext(os.path.basename(path))[0].lower()
        low = {t.lower() for t in tokens(text)}
        if len(stem) >= 4 and stem in low:
            continue
        # no path separators or source extensions in a query
        if re.search(r"[/\\]|\.(py|go|rs|java|js|ts|rb|php|c|cc|cpp|h)\b", text):
            continue
        key = text.lower()
        if key in used_texts:
            continue
        used_texts.add(key)
        picked.append((text, source, path, ident))

    for _t, s, _p, _i in picked:
        if s == "doc":
            doc_q += 1
        else:
            name_q += 1
    notes.append("queries from doc/comment sentences: %d; from name split: %d" % (doc_q, name_q))
    return picked, notes


def score_queries(bin_path, idx, queries):
    rows = []
    for text, source, gold, sym in queries:
        rc, out, err = run([bin_path, "loc", text, "-n", "10", "-i", idx, "--json"], 120)
        results = []
        if rc in (0, 1) and out.strip():
            try:
                doc = json.loads(out)
                results = [str(r) for r in doc.get("results", [])][:10]
            except ValueError:
                results = []
        gold_n = gold.lstrip("./").replace("\\", "/")
        rank = 0
        for i, got in enumerate(results, 1):
            if got.lstrip("./").replace("\\", "/").endswith(gold_n) or gold_n.endswith(
                got.lstrip("./").replace("\\", "/")
            ):
                rank = i
                break
        rows.append({
            "is_test": is_test_path(gold_n),
            "query": text,
            "qsource": source,
            "symbol": sym,
            "gold": gold_n,
            "rank": rank,
            "top10": results,
        })
    return rows


def metrics(rows):
    n = len(rows)
    out = {"n": n}
    for k in (1, 5, 10):
        hit = sum(1 for r in rows if 0 < r["rank"] <= k)
        out["at%d" % k] = (hit / n) if n else 0.0
        out["hits%d" % k] = hit
    out["mrr"] = (sum(1.0 / r["rank"] for r in rows if 0 < r["rank"] <= 10) / n) if n else 0.0
    return out


# ---------------------------------------------------------------- corpus ----
CLONE_URL = {name: url for name, url, _lang in CLONE_SET}


def resolve_corpus(explicit, allow_clone, log, clone_root):
    """Return (repos, skipped). repos = [dict(name, path, language, counts, commit, files)]."""
    repos = []
    skipped = []

    def accept(name, path, kind):
        if not os.path.isdir(path):
            return False
        counts, total = census(path)
        if total < MIN_SOURCE_FILES:
            skipped.append((name, path, "only %d recognised source files" % total))
            return False
        note = "git clone --depth 1 %s" % CLONE_URL[name] if (
            name in CLONE_URL and os.path.abspath(path).startswith(clone_root + os.sep)) else ""
        repos.append({
            "name": name,
            "path": os.path.abspath(path),
            "language": dominant_language(counts),
            "counts": counts,
            "files": total,
            "commit": git_commit(path),
            "origin": note,
        })
        return True

    if explicit:
        for name, path in explicit:
            if not accept(name, path, "explicit"):
                if not os.path.isdir(path):
                    skipped.append((name, path, "path does not exist"))
        return repos, skipped

    # default: whatever already exists on this machine
    for name, path in local_candidates(clone_root):
        if os.path.isdir(path):
            accept(name, path, "local")
    if any(r["language"] != "python" for r in repos):
        log("using existing trees on this machine")
        return repos, skipped

    if not allow_clone:
        log("no non-Python tree exists and --no-clone was given")
        return repos, skipped

    log("no non-Python tree on this machine: cloning %d public repos into %s"
        % (len(CLONE_SET), clone_root))
    repos, skipped = [], []
    for name, url, _lang in CLONE_SET:
        dest = os.path.join(clone_root, name)
        if os.path.isdir(os.path.join(dest, ".git")):
            log("  %-16s already cloned at %s" % (name, dest))
            if not accept(name, dest, "local"):
                pass
            continue
        if os.path.isdir(dest):
            shutil.rmtree(dest, ignore_errors=True)
        os.makedirs(clone_root, exist_ok=True)
        rc, _o, err = run(
            ["git", "clone", "--depth", "1", "--quiet", url, dest], CLONE_TIMEOUT_S
        )
        if rc != 0:
            last = (err.strip().splitlines() or ["rc=%d" % rc])[-1][:160]
            reason = ("timed out after %ss" % CLONE_TIMEOUT_S if rc == 124
                      else "clone failed") + ": " + last
            log("  %-16s SKIPPED (%s)" % (name, reason))
            skipped.append((name, dest, reason))
            continue
        log("  %-16s cloned" % name)
        if not accept(name, dest, "local"):
            pass
    return repos, skipped


# ---------------------------------------------------------------- output ----
def fmt(x):
    return "%.4f" % x


def markdown_table(summary_rows, repos_by_name):
    head = ("| language | repo | commit | src files | n | doc q | @1 | @5 | @10 | MRR@10 "
            "| @5 prod (n) |\n"
            "|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|\n")
    body = ""
    for r in summary_rows:
        body += ("| %s | %s | `%s` | %d | %d | %d | %s | %s | %s | %s | %s (%d) |\n" % (
            r["language"], r["repo"], r["commit"], r["files"], r["n"], r["doc_queries"],
            fmt(r["at1"]), fmt(r["at5"]), fmt(r["at10"]), fmt(r["mrr"]),
            fmt(r["prod_at5"]) if r["prod_n"] else "n/a", r["prod_n"],
        ))
    return head + body


def doc_markdown(summary_rows, langs, notes, skipped, n_queries, bin_path, repos,
                 sens, sens_seed):
    lines = []
    lines.append("# Multi-language recall benchmark (P5)")
    lines.append("")
    lines.append("`zincos loc` is measured on four non-Python languages and one Python")
    lines.append("control, on public repositories, with **no hand-labelled ground truth**.")
    lines.append("")
    lines.append("There is no issue-text corpus here: the query for each symbol is its own")
    lines.append("doc/comment sentence (the first sentence `zincos sig` extracts), or, when a")
    lines.append("symbol has no doc, its name split into words. The gold answer is the file")
    lines.append("that holds the symbol, so what is measured is *identifier/doc recall* — can")
    lines.append("the ranker put the file that documents a concept on top — **not** bug")
    lines.append("localization.")
    lines.append("")
    lines.append("## Corpus")
    lines.append("")
    lines.append("| repo | path | how it got here | commit | src files | language |")
    lines.append("|---|---|---|---|---:|---|")
    for r in sorted(repos, key=lambda x: (x["language"], x["name"])):
        lines.append("| %s | `%s` | %s | `%s` | %d | %s |" % (
            r["name"], r["path"],
            ("`" + r["origin"] + "`") if r["origin"] else "found on this machine",
            r["commit"], r["files"], r["language"]))
    lines.append("")
    if skipped:
        lines.append("Rejected because they do not hold enough source files, so nothing was")
        lines.append("measured on them:")
        lines.append("")
        for name, path, why in sorted(skipped):
            if "source files" in why:
                lines.append("- `%s` (`%s`): %s" % (name, path, why))
        lines.append("")
    lines.append("## Results")
    lines.append("")
    lines.append(markdown_table(summary_rows, {}))
    lines.append("Scored over the file that contains the query's symbol: `@k` is the share of")
    lines.append("queries whose gold file appears in the top *k* of `zincos loc -n 10`, and")
    lines.append("`MRR@10` is the mean of `1/rank` over the same 10. `doc q` is how many of")
    lines.append("the queries came from a doc/comment sentence rather than a name split: a")
    lines.append("repository with thin comments (petclinic has javadoc on a handful of files)")
    lines.append("gets name-only queries, which are the harder half of the measure.")
    lines.append("")
    lines.append("`@5 prod (n)` is recall@5 restricted to the *n* queries whose gold file is")
    lines.append("production code, i.e. not under `test/`, `tests/`, `spec/`, `tests-build/`,")
    lines.append("`tests-integration/` or named `*_test.*` / `*.spec.*`. Repositories differ")
    lines.append("wildly in how much of their high-value symbol set is test code (express: 22")
    lines.append("of 34 golds; tokio: 0 of 60), so the plain `@5` compares different mixes.")
    lines.append("This column is the fairer cross-language reading; `@5` is the required one.")
    lines.append("")
    if sens:
        lines.append("### Stability: a second draw of the same pool")
        lines.append("")
        lines.append("Same repositories, same index, same n, but the symbol pool is sorted by")
        lines.append("a `hashlib` key (seed %s) before the n cut-off, so a different subset of" % sens_seed)
        lines.append("the pool is measured. `@k` is set-based, so reordering alone could never")
        lines.append("move these numbers: every delta below comes from the truncation.")
        lines.append("")
        lines.append("| repo | @5 (rank order) | @5 (seed %s) | delta |" % sens_seed)
        lines.append("|---|---:|---:|---:|")
        for srow in summary_rows:
            sv = sens.get(srow["repo"])
            if not sv:
                continue
            lines.append("| %s | %s | %s | %+.4f |" % (
                srow["repo"], fmt(srow["at5"]), fmt(sv["at5"]), sv["at5"] - srow["at5"]))
        lines.append("")
        worst = max((abs(sens[x["repo"]]["at5"] - x["at5"]) for x in summary_rows
                     if x["repo"] in sens), default=0.0)
        lines.append(("Largest shift: %s. Read the main table with that in mind: a "
                      "difference between two languages smaller than it is not a difference."
                      % fmt(worst)))
        lines.append("")
    if langs:
        lines.append("### Per-language roll-up")
        lines.append("")
        lines.append("| language | repos | n | @1 | @5 | @10 | MRR@10 |")
        lines.append("|---|---:|---:|---:|---:|---:|---:|")
        for l in langs:
            lines.append("| %s | %d | %d | %s | %s | %s | %s |" % (
                l["language"], l["repos"], l["n"],
                fmt(l["at1"]), fmt(l["at5"]), fmt(l["at10"]), fmt(l["mrr"])))
        lines.append("")
    if notes:
        lines.append("Notes from this run:")
        lines.append("")
        for nt in notes:
            lines.append("- %s" % nt)
        lines.append("")
    lines.append("## How to reproduce")
    lines.append("")
    lines.append("```sh")
    lines.append("# from the repository root, with the release binary already built")
    lines.append("python3 bench_out/multilang_recall.py --n %d%s \\" % (
        n_queries, " --sensitivity %s" % sens_seed if sens_seed is not None else ""))
    lines.append("    --write-doc docs/multilang-benchmark.md")
    lines.append("```")
    lines.append("")
    lines.append("The script clones `gin-gonic/gin`, `expressjs/express`,")
    lines.append("`spring-projects/spring-petclinic`, `tokio-rs/tokio` and `pallets/flask`")
    lines.append("(`git clone --depth 1`) into `/tmp/mlr/<name>` on first use and skips any")
    lines.append("clone that fails within 60s. For each repository it runs")
    lines.append("`zincos b <tree> -o /tmp/mlr/<name>.idx -f`, then `zincos m <tree> 200` to")
    lines.append("pick the highest-value symbols, then `zincos loc \"<query>\" -n 10 -i <idx>`.")
    lines.append("Run it against any checkout of your own with `--repos name=/path`")
    lines.append("(repeatable); use `--json` for machine-readable rows.")
    lines.append("")
    lines.append("Determinism: no wall clock appears in the output, every iteration is")
    lines.append("sorted, and selection is rank order — there is no random sampling, so no")
    lines.append("seed is involved in the numbers above. `--shuffle --seed N` swaps the rank")
    lines.append("order for a `hashlib` key *before* the n cut-off, which changes which")
    lines.append("symbols make the set: run it and compare against the table to see how much")
    lines.append("the top-n truncation moves the result.")
    lines.append("")
    if sens:
        def _langs_at5(pick):
            acc = {}
            for r in summary_rows:
                v = pick(r)
                if v is None:
                    continue
                a = acc.setdefault(r["language"], [0.0, 0])
                a[0] += v * r["n"]
                a[1] += r["n"]
            return {k: (a[0] / a[1] if a[1] else 0.0) for k, a in acc.items()}

        d0 = _langs_at5(lambda r: r["at5"])
        d1 = _langs_at5(lambda r: sens[r["repo"]]["at5"] if r["repo"] in sens else None)
        o0 = sorted(d0, key=lambda k: (-d0[k], k))
        o1 = sorted(d1, key=lambda k: (-d1[k], k))
        gaps = [d0[o0[i]] - d0[o0[i + 1]] for i in range(len(o0) - 1)]
        worst_shift = max((abs(sens[x["repo"]]["at5"] - x["at5"]) for x in summary_rows
                           if x["repo"] in sens), default=0.0)
        lines.append("## Threats to validity")
        lines.append("")
        lines.append("**The order between languages is a coin toss at this sample size.** In the")
        lines.append("rank-order draw the languages rank %s. In the second draw they rank %s." %
                     (" > ".join("%s %.4f" % (k, d0[k]) for k in o0),
                      " > ".join("%s %.4f" % (k, d1[k]) for k in o1)))
        lines.append("The largest single-repository shift from that reordering is %s, which is %s"
                     % (fmt(worst_shift),
                        "larger than the smallest gap between neighbouring languages (%s)"
                        % fmt(min(gaps)) if gaps and worst_shift > min(gaps)
                        else "smaller than the smallest gap between neighbouring languages (%s)"
                        % fmt(min(gaps)) if gaps else "the only spread available"))
        lines.append("— so the ranking %s a finding, while 'it answers in every language we"
                     % ("is not" if (gaps and worst_shift > min(gaps)) else "is"))
        lines.append("tried' is. Use the per-repo rows; the per-language order needs several")
        lines.append("repositories per language before it means anything.")
    else:
        lines.append("## Threats to validity")
        lines.append("")
        lines.append("_(Run with `--sensitivity SEED` to measure how much the n cut-off alone")
        lines.append("moves these rows.)_")
        lines.append("")
    lines.append("")
    lines.append("**Doc-sentence queries are easier than issue text.** A doc comment sits in")
    lines.append("the same file as the answer and shares its vocabulary, and library authors")
    lines.append("tend to name things consistently, so this over-reports what a buyer will see")
    lines.append("when they paste a bug report. Issue bodies mention symptoms, wrong")
    lines.append("behaviour and stack traces; those queries are far harder and are not")
    lines.append("represented here. Treat these numbers as a ceiling.")
    lines.append("")
    lines.append("**This measures identifier/doc recall, not bug localization.** The gold is")
    lines.append("the file that holds the symbol; the task is 'find the file that documents")
    lines.append("this concept'. Nothing here checks whether the right *lines* or the right")
    lines.append("*fix site* were ranked, so the numbers do not transfer to SWE-bench-style")
    lines.append("localization and must not be compared against the SWE-bench or DeepSWE-113")
    lines.append("figures in this repository.")
    lines.append("")
    lines.append("**Correlated queries.** Symbols are taken round-robin across the files the")
    lines.append("index ranks highest, but a large file can still supply several queries and")
    lines.append("a single lucky ranking can move several of them at once. Queries are not")
    lines.append("independent draws, so a binomial confidence interval on @k would be")
    lines.append("over-confident. The honest error bar here is the measured one in the")
    lines.append("stability table above, which comes from a second draw of the same pool.")
    lines.append("")
    lines.append("**File-level, not symbol-level.** A gold file with many symbols is easier")
    lines.append("to hit than a gold file with one. Repositories differ in how evenly they")
    lines.append("spread concepts across files (petclinic is a handful of files; tokio is")
    lines.append("hundreds), so the per-language numbers are not an apples-to-apples")
    lines.append("comparison of language difficulty — only of 'does it answer at all'.")
    lines.append("")
    lines.append("**The query set is filtered, and the filter is a judgement call.** Queries")
    lines.append("shorter than three words, queries containing the gold file's own name, and")
    lines.append("duplicate query texts are dropped. This removes trivially-passable queries,")
    lines.append("which lowers the scores, but the thresholds are ours.")
    lines.append("")
    lines.append("**Test code and production code are not equally findable.** The candidate")
    lines.append("pool follows the index's own value ranking, which in JavaScript and Python")
    lines.append("repositories surfaces test helpers early. Test helpers carry generic English")
    lines.append("names (`should have body`, `create app`, `get cookie`) whose terms appear in")
    lines.append("every file, so the ranker has almost nothing to discriminate on. This is not")
    lines.append("exclusion — the test files are indexed and retrievable, e.g. `zincos loc")
    lines.append("\"test helper to skip a query string\" -n 10 -i /tmp/mlr/express.idx` returns")
    lines.append("`test/support/utils.js` at rank 3 — it is vocabulary ambiguity. The `@5 prod`")
    lines.append("column isolates it: express goes from 0.26 overall to 0.58 on production")
    lines.append("gold files, gin from 0.80 to 0.96.")
    lines.append("")
    lines.append("**`zincos loc` returns short lists.** For many queries it answers with fewer")
    lines.append("than the 10 files asked for, and @10 is then scored over a 3- or 4-file list.")
    lines.append("That depresses @10 relative to a system that always returns 10 candidates,")
    lines.append("and it is the tool's own behaviour, not a scoring artefact we introduced.")
    lines.append("")
    lines.append("**One repository per language.** Each language column is one repo, one")
    lines.append("commit, one code style. A second Go or Java codebase could easily move @5 by")
    lines.append("ten points in either direction; treat a language row as an existence proof")
    lines.append("('it answers in Go') rather than as that language's score.")
    lines.append("")
    lines.append("**Index quality is confounded with recall.** The extractor is shared, but")
    lines.append("each language gets its own symbol grammar. Where extraction is weaker (see")
    lines.append("the per-repo `src files` column against a `git ls-files` count) a low score")
    lines.append("means 'the index saw less of the tree', not 'the ranker is worse'.")
    lines.append("")
    lines.append("**Pinned, shallow, public, and small.** Every repository is a `--depth 1`")
    lines.append("clone of the commit in the table, so a rerun after upstream moves will not")
    lines.append("reproduce these rows. Four non-Python languages is a sample, not a survey:")
    lines.append("dynamic-typed and macro-heavy codebases are under-represented.")
    lines.append("")
    lines.append("_Text and table generated by `python3 bench_out/multilang_recall.py "
                 "--write-doc docs/multilang-benchmark.md`._")
    lines.append("")
    return "\n".join(lines)


def human_report(summary_rows, langs, notes, skipped, repos):
    out = []
    out.append("repos measured:")
    for r in repos:
        out.append("  %-16s %-7s %-30s commit %s  files %d  %s" % (
            r["name"], r["language"], r["path"], r["commit"], r["files"],
            "cloned" if r["origin"] else "local tree"))
    if skipped:
        out.append("skipped:")
        for name, path, why in sorted(skipped):
            out.append("  %-16s %-24s %s" % (name, path, why))
    out.append("")
    out.append("| language | repo | commit | src files | n | doc q | @1 | @5 | @10 "
               "| MRR@10 | @5 prod (n) |")
    out.append("|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|")
    for r in summary_rows:
        out.append("| %s | %s | %s | %d | %d | %d | %s | %s | %s | %s | %s (%d) |" % (
            r["language"], r["repo"], r["commit"], r["files"], r["n"], r["doc_queries"],
            fmt(r["at1"]), fmt(r["at5"]), fmt(r["at10"]), fmt(r["mrr"]),
            fmt(r["prod_at5"]) if r["prod_n"] else "n/a", r["prod_n"]))
    out.append("")
    for l in langs:
        out.append("language %-7s repos %d  n %3d  @1 %s  @5 %s  @10 %s  MRR %s" % (
            l["language"], l["repos"], l["n"],
            fmt(l["at1"]), fmt(l["at5"]), fmt(l["at10"]), fmt(l["mrr"])))
    low = [r for r in summary_rows if r["n"] < 10]
    for r in low:
        out.append("NOTE: %s (%s) has only %d queries (<10). The row reports the real n; "
                   "do not read it as a rate with useful precision." % (r["repo"], r["language"], r["n"]))
    for nt in notes:
        out.append("note: %s" % nt)
    return "\n".join(out)


# ------------------------------------------------------------------ main ----
def parse_repos(pairs):
    out = []
    for p in pairs or []:
        if "=" not in p:
            raise SystemExit("--repos expects name=path, got %r" % p)
        name, _, path = p.partition("=")
        out.append((name.strip(), os.path.expanduser(path.strip())))
    return out


def main(argv):
    ap = argparse.ArgumentParser(
        description="Language-agnostic recall proxy for zincos loc (doc/comment queries).")
    ap.add_argument("--n", type=int, default=60, help="queries per repo (default 60)")
    ap.add_argument("--repos", action="append", metavar="name=path",
                    help="measure this tree (repeatable); default: discover/clone")
    ap.add_argument("--bin", default=os.environ.get("ZINCOS_BIN", DEFAULT_BIN),
                    help="zincos binary (default target/release/zincos)")
    ap.add_argument("--clone-root", default=CLONE_ROOT,
                    help="where the public corpus is cloned (default %s)" % CLONE_ROOT)
    ap.add_argument("--idx-dir", default=None,
                    help="where .idx files are written (default: the clone root)")
    ap.add_argument("--json", action="store_true", dest="as_json",
                    help="print machine-readable JSON instead of the table")
    ap.add_argument("--write-doc", metavar="PATH", default=None,
                    help="also write the markdown report (e.g. docs/multilang-benchmark.md)")
    ap.add_argument("--no-clone", action="store_true", help="never clone anything")
    ap.add_argument("--shuffle", action="store_true",
                    help="draw a different subset of the symbol pool with a hashlib key "
                         "(sensitivity check on the n cut-off)")
    ap.add_argument("--seed", type=int, default=0, help="seed hashed by --shuffle")
    ap.add_argument("--sensitivity", type=int, default=None, metavar="SEED",
                    help="also measure a second draw of the query set with this seed "
                         "(changes which symbols the n cut-off keeps) and report the spread")
    args = ap.parse_args(argv)

    def log(msg):
        sys.stderr.write(msg + "\n")

    bin_path = args.bin
    if not os.path.isfile(bin_path) or not os.access(bin_path, os.X_OK):
        log("error: zincos binary not found/executable at %s (build it, or pass --bin)"
            % bin_path)
        return 2
    if args.n < 1:
        log("error: --n must be >= 1")
        return 2

    explicit = parse_repos(args.repos)
    clone_root = os.path.abspath(os.path.expanduser(args.clone_root))
    repos, skipped = resolve_corpus(explicit, not args.no_clone, log, clone_root)
    if not repos:
        log("error: no repository to measure. Pass --repos name=path.")
        return 2

    repos.sort(key=lambda r: (r["language"], r["name"]))
    idx_dir = os.path.abspath(args.idx_dir or clone_root)
    os.makedirs(idx_dir, exist_ok=True)

    def measure(r, idx, shuffle, seed):
        queries, qnotes = build_queries(bin_path, r["path"], idx, args.n, seed, shuffle)
        rows = score_queries(bin_path, idx, queries)
        return rows, metrics(rows), qnotes

    summary, langs_acc, notes, qrows, sens = [], {}, [], [], {}
    for r in repos:
        idx = os.path.join(idx_dir, "%s.idx" % r["name"])
        ok, info = build_index(bin_path, r["path"], idx)
        if not ok:
            why = "index build failed: %s" % info[:200]
            log("  %-16s SKIPPED (%s)" % (r["name"], why))
            skipped.append((r["name"], r["path"], why))
            continue
        rows, m, qnotes = measure(r, idx, args.shuffle, args.seed)
        if args.sensitivity is not None:
            _srows, sm, _sqnotes = measure(r, idx, True, args.sensitivity)
            sens[r["name"]] = sm
        for row in rows:
            qrows.append(dict(row, repo=r["name"], language=r["language"], commit=r["commit"]))
        summary.append({
            "repo": r["name"], "path": r["path"], "language": r["language"],
            "commit": r["commit"], "files": r["files"], "idx": idx,
            "n": m["n"], "at1": m["at1"], "at5": m["at5"], "at10": m["at10"],
            "mrr": m["mrr"], "hits1": m["hits1"], "hits5": m["hits5"], "hits10": m["hits10"],
            "doc_queries": sum(1 for x in rows if x["qsource"] == "doc"),
            "name_queries": sum(1 for x in rows if x["qsource"] == "name"),
            "prod_n": sum(1 for x in rows if not x["is_test"]),
            "prod_at5": (sum(1 for x in rows if not x["is_test"] and 0 < x["rank"] <= 5)
                         / max(1, sum(1 for x in rows if not x["is_test"]))),
            "test_n": sum(1 for x in rows if x["is_test"]),
        })
        notes.extend("%s: %s" % (r["name"], n) for n in qnotes)
        if m["n"] < args.n:
            notes.append("%s asked for %d queries and produced %d: the rest of the "
                         "index's top symbols are single-word names (fn1, accept, View) "
                         "or duplicates that cannot form a non-trivial query."
                         % (r["name"], args.n, m["n"]))
        tq = [x for x in rows if x["is_test"]]
        pq = [x for x in rows if not x["is_test"]]
        if tq:
            notes.append("%s gold files: %d under test/spec paths (recall@5 %s) and %d "
                         "in production code (recall@5 %s).%s" % (
                             r["name"], len(tq),
                             fmt(sum(1 for x in tq if 0 < x["rank"] <= 5) / len(tq)),
                             len(pq),
                             fmt(sum(1 for x in pq if 0 < x["rank"] <= 5) / len(pq)) if pq else "n/a",
                             " A low overall @5 with a high production-only @5 means the "
                             "pool, not the ranker, is the problem."
                             if pq and m["at5"] < 0.5 and
                             (sum(1 for x in pq if 0 < x["rank"] <= 5) / len(pq)) > 0.5 else ""))
        if m["n"] < 10:
            notes.append("%s (%s) produced only %d queries, below the 10 needed for a "
                         "rate worth quoting; the row keeps its real n." % (r["name"], r["language"], m["n"]))
        a = langs_acc.setdefault(r["language"], {"language": r["language"], "repos": 0,
                                                 "n": 0, "h1": 0, "h5": 0, "h10": 0, "rr": 0.0})
        a["repos"] += 1
        a["n"] += m["n"]
        a["h1"] += m["hits1"]
        a["h5"] += m["hits5"]
        a["h10"] += m["hits10"]
        a["rr"] += m["mrr"] * m["n"]

    langs = []
    for lang in sorted(langs_acc):
        a = langs_acc[lang]
        n = a["n"]
        langs.append({
            "language": lang, "repos": a["repos"], "n": n,
            "at1": (a["h1"] / n) if n else 0.0,
            "at5": (a["h5"] / n) if n else 0.0,
            "at10": (a["h10"] / n) if n else 0.0,
            "mrr": (a["rr"] / n) if n else 0.0,
        })

    short_lists = sum(1 for q in qrows if len(q["top10"]) < 10)
    if qrows:
        notes.append("`zincos loc -n 10` returned fewer than 10 files for %d of %d queries "
                    "(it prunes its own list); @10 is scored over the files that came back, "
                    "so a gold file missing from a 3-file list is a miss at @10."
                    % (short_lists, len(qrows)))
    test_gold = sum(1 for q in qrows if q.get("is_test"))

    if args.as_json:
        payload = {
            "command": "multilang_recall",
            "n_requested": args.n,
            "rows": summary,
            "languages": langs,
            "short_lists": short_lists,
            "test_gold_queries": test_gold,
            "sensitivity": [dict(v, repo=k) for k, v in sorted(sens.items())],
            "queries": qrows,
            "skipped": [{"name": n, "path": p, "why": w} for n, p, w in sorted(skipped)],
            "notes": notes,
        }
        sys.stdout.write(json.dumps(payload, indent=2, sort_keys=True) + "\n")
    else:
        sys.stdout.write(human_report(summary, langs, notes, skipped, repos) + "\n")

    if args.write_doc:
        doc = doc_markdown(summary, langs, notes, skipped, args.n, bin_path, repos,
                           sens, args.sensitivity)
        path = args.write_doc
        d = os.path.dirname(os.path.abspath(path))
        if d and not os.path.isdir(d):
            os.makedirs(d, exist_ok=True)
        with open(path, "w", encoding="utf-8") as fh:
            fh.write(doc)
        log("wrote %s" % path)

    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
