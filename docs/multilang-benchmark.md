# Multi-language recall benchmark (P5)

`zincos loc` is measured on four non-Python languages and one Python
control, on public repositories, with **no hand-labelled ground truth**.

There is no issue-text corpus here: the query for each symbol is its own
doc/comment sentence (the first sentence `zincos sig` extracts), or, when a
symbol has no doc, its name split into words. The gold answer is the file
that holds the symbol, so what is measured is *identifier/doc recall* — can
the ranker put the file that documents a concept on top — **not** bug
localization.

## Corpus

| repo | path | how it got here | commit | src files | language |
|---|---|---|---|---:|---|
| gin | `/tmp/mlr/gin` | `git clone --depth 1 https://github.com/gin-gonic/gin` | `bbe83de687` | 108 | go |
| spring-petclinic | `/tmp/mlr/spring-petclinic` | `git clone --depth 1 https://github.com/spring-projects/spring-petclinic` | `3be767b4d6` | 50 | java |
| express | `/tmp/mlr/express` | `git clone --depth 1 https://github.com/expressjs/express` | `2b40687138` | 148 | js |
| flask | `/tmp/mlr/flask` | `git clone --depth 1 https://github.com/pallets/flask` | `49943b5a94` | 84 | python |
| tokio | `/tmp/mlr/tokio` | `git clone --depth 1 https://github.com/tokio-rs/tokio` | `a5f315c9d0` | 824 | rust |

Rejected because they do not hold enough source files, so nothing was
measured on them:

- `airflow` (`/home/rodrigues/airflow`): only 0 recognised source files
- `koboldcpp` (`/home/rodrigues/koboldcpp`): only 2 recognised source files

## Results

| language | repo | commit | src files | n | doc q | @1 | @5 | @10 | MRR@10 | @5 prod (n) |
|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| go | gin | `bbe83de687` | 108 | 60 | 29 | 0.3167 | 0.8000 | 0.8833 | 0.4966 | 0.9630 (27) |
| java | spring-petclinic | `3be767b4d6` | 50 | 60 | 9 | 0.4667 | 0.8667 | 0.9000 | 0.6312 | 1.0000 (34) |
| js | express | `2b40687138` | 148 | 34 | 2 | 0.2059 | 0.2647 | 0.2647 | 0.2279 | 0.5833 (12) |
| python | flask | `49943b5a94` | 84 | 60 | 20 | 0.2667 | 0.6167 | 0.6667 | 0.4046 | 0.7600 (25) |
| rust | tokio | `a5f315c9d0` | 824 | 60 | 31 | 0.5500 | 0.8500 | 0.9500 | 0.6766 | 0.8500 (60) |

Scored over the file that contains the query's symbol: `@k` is the share of
queries whose gold file appears in the top *k* of `zincos loc -n 10`, and
`MRR@10` is the mean of `1/rank` over the same 10. `doc q` is how many of
the queries came from a doc/comment sentence rather than a name split: a
repository with thin comments (petclinic has javadoc on a handful of files)
gets name-only queries, which are the harder half of the measure.

`@5 prod (n)` is recall@5 restricted to the *n* queries whose gold file is
production code, i.e. not under `test/`, `tests/`, `spec/`, `tests-build/`,
`tests-integration/` or named `*_test.*` / `*.spec.*`. Repositories differ
wildly in how much of their high-value symbol set is test code (express: 22
of 34 golds; tokio: 0 of 60), so the plain `@5` compares different mixes.
This column is the fairer cross-language reading; `@5` is the required one.

### Stability: a second draw of the same pool

Same repositories, same index, same n, but the symbol pool is sorted by
a `hashlib` key (seed 7) before the n cut-off, so a different subset of
the pool is measured. `@k` is set-based, so reordering alone could never
move these numbers: every delta below comes from the truncation.

| repo | @5 (rank order) | @5 (seed 7) | delta |
|---|---:|---:|---:|
| gin | 0.8000 | 0.6500 | -0.1500 |
| spring-petclinic | 0.8667 | 0.6833 | -0.1833 |
| express | 0.2647 | 0.2647 | +0.0000 |
| flask | 0.6167 | 0.7167 | +0.1000 |
| tokio | 0.8500 | 0.8500 | +0.0000 |

Largest shift: 0.1833. Read the main table with that in mind: a difference between two languages smaller than it is not a difference.

### Per-language roll-up

| language | repos | n | @1 | @5 | @10 | MRR@10 |
|---|---:|---:|---:|---:|---:|---:|
| go | 1 | 60 | 0.3167 | 0.8000 | 0.8833 | 0.4966 |
| java | 1 | 60 | 0.4667 | 0.8667 | 0.9000 | 0.6312 |
| js | 1 | 34 | 0.2059 | 0.2647 | 0.2647 | 0.2279 |
| python | 1 | 60 | 0.2667 | 0.6167 | 0.6667 | 0.4046 |
| rust | 1 | 60 | 0.5500 | 0.8500 | 0.9500 | 0.6766 |

Notes from this run:

- gin: queries from doc/comment sentences: 29; from name split: 31
- gin gold files: 33 under test/spec paths (recall@5 0.6667) and 27 in production code (recall@5 0.9630).
- spring-petclinic: 3 non-source rows (config/docs) excluded from the symbol pool
- spring-petclinic: queries from doc/comment sentences: 9; from name split: 51
- spring-petclinic gold files: 26 under test/spec paths (recall@5 0.6923) and 34 in production code (recall@5 1.0000).
- express: queries from doc/comment sentences: 2; from name split: 32
- express asked for 60 queries and produced 34: the rest of the index's top symbols are single-word names (fn1, accept, View) or duplicates that cannot form a non-trivial query.
- express gold files: 22 under test/spec paths (recall@5 0.0909) and 12 in production code (recall@5 0.5833). A low overall @5 with a high production-only @5 means the pool, not the ranker, is the problem.
- flask: 5 non-source rows (config/docs) excluded from the symbol pool
- flask: queries from doc/comment sentences: 20; from name split: 40
- flask gold files: 35 under test/spec paths (recall@5 0.5143) and 25 in production code (recall@5 0.7600).
- tokio: queries from doc/comment sentences: 31; from name split: 29
- `zincos loc -n 10` returned fewer than 10 files for 51 of 274 queries (it prunes its own list); @10 is scored over the files that came back, so a gold file missing from a 3-file list is a miss at @10.

## How to reproduce

```sh
# from the repository root, with the release binary already built
python3 bench_out/multilang_recall.py --n 60 --sensitivity 7 \
    --write-doc docs/multilang-benchmark.md
```

The script clones `gin-gonic/gin`, `expressjs/express`,
`spring-projects/spring-petclinic`, `tokio-rs/tokio` and `pallets/flask`
(`git clone --depth 1`) into `/tmp/mlr/<name>` on first use and skips any
clone that fails within 60s. For each repository it runs
`zincos b <tree> -o /tmp/mlr/<name>.idx -f`, then `zincos m <tree> 200` to
pick the highest-value symbols, then `zincos loc "<query>" -n 10 -i <idx>`.
Run it against any checkout of your own with `--repos name=/path`
(repeatable); use `--json` for machine-readable rows.

Determinism: no wall clock appears in the output, every iteration is
sorted, and selection is rank order — there is no random sampling, so no
seed is involved in the numbers above. `--shuffle --seed N` swaps the rank
order for a `hashlib` key *before* the n cut-off, which changes which
symbols make the set: run it and compare against the table to see how much
the top-n truncation moves the result.

## Threats to validity

**The order between languages is a coin toss at this sample size.** In the
rank-order draw the languages rank java 0.8667 > rust 0.8500 > go 0.8000 > python 0.6167 > js 0.2647. In the second draw they rank rust 0.8500 > python 0.7167 > java 0.6833 > go 0.6500 > js 0.2647.
The largest single-repository shift from that reordering is 0.1833, which is larger than the smallest gap between neighbouring languages (0.0167)
— so the ranking is not a finding, while 'it answers in every language we
tried' is. Use the per-repo rows; the per-language order needs several
repositories per language before it means anything.

**Doc-sentence queries are easier than issue text.** A doc comment sits in
the same file as the answer and shares its vocabulary, and library authors
tend to name things consistently, so this over-reports what a buyer will see
when they paste a bug report. Issue bodies mention symptoms, wrong
behaviour and stack traces; those queries are far harder and are not
represented here. Treat these numbers as a ceiling.

**This measures identifier/doc recall, not bug localization.** The gold is
the file that holds the symbol; the task is 'find the file that documents
this concept'. Nothing here checks whether the right *lines* or the right
*fix site* were ranked, so the numbers do not transfer to SWE-bench-style
localization and must not be compared against the SWE-bench or DeepSWE-113
figures in this repository.

**Correlated queries.** Symbols are taken round-robin across the files the
index ranks highest, but a large file can still supply several queries and
a single lucky ranking can move several of them at once. Queries are not
independent draws, so a binomial confidence interval on @k would be
over-confident. The honest error bar here is the measured one in the
stability table above, which comes from a second draw of the same pool.

**File-level, not symbol-level.** A gold file with many symbols is easier
to hit than a gold file with one. Repositories differ in how evenly they
spread concepts across files (petclinic is a handful of files; tokio is
hundreds), so the per-language numbers are not an apples-to-apples
comparison of language difficulty — only of 'does it answer at all'.

**The query set is filtered, and the filter is a judgement call.** Queries
shorter than three words, queries containing the gold file's own name, and
duplicate query texts are dropped. This removes trivially-passable queries,
which lowers the scores, but the thresholds are ours.

**Test code and production code are not equally findable.** The candidate
pool follows the index's own value ranking, which in JavaScript and Python
repositories surfaces test helpers early. Test helpers carry generic English
names (`should have body`, `create app`, `get cookie`) whose terms appear in
every file, so the ranker has almost nothing to discriminate on. This is not
exclusion — the test files are indexed and retrievable, e.g. `zincos loc
"test helper to skip a query string" -n 10 -i /tmp/mlr/express.idx` returns
`test/support/utils.js` at rank 3 — it is vocabulary ambiguity. The `@5 prod`
column isolates it: express goes from 0.26 overall to 0.58 on production
gold files, gin from 0.80 to 0.96.

**`zincos loc` returns short lists.** For many queries it answers with fewer
than the 10 files asked for, and @10 is then scored over a 3- or 4-file list.
That depresses @10 relative to a system that always returns 10 candidates,
and it is the tool's own behaviour, not a scoring artefact we introduced.

**One repository per language.** Each language column is one repo, one
commit, one code style. A second Go or Java codebase could easily move @5 by
ten points in either direction; treat a language row as an existence proof
('it answers in Go') rather than as that language's score.

**Index quality is confounded with recall.** The extractor is shared, but
each language gets its own symbol grammar. Where extraction is weaker (see
the per-repo `src files` column against a `git ls-files` count) a low score
means 'the index saw less of the tree', not 'the ranker is worse'.

**Pinned, shallow, public, and small.** Every repository is a `--depth 1`
clone of the commit in the table, so a rerun after upstream moves will not
reproduce these rows. Four non-Python languages is a sample, not a survey:
dynamic-typed and macro-heavy codebases are under-represented.

_Text and table generated by `python3 bench_out/multilang_recall.py --write-doc docs/multilang-benchmark.md`._
