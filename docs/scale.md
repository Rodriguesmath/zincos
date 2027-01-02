# How far does the zincos index scale?

Every number below came from a run on this machine (6 cores, 15.9 GB RAM): the
binary at `target/release/zincos`, indexing a synthetic Rust-like tree generated
by `bench_out/scale_probe.py`. Where a figure is an extrapolation rather than a
measurement, it is labelled **× extrapolated** and the measured value it comes
from is named. The tree is 787 B per file on average, has no git history (so no
co-change or history signal) and no test files, and every file is 20-60 lines.

**Verdict:** nothing broke up to **200 000 files / 338.62 MB of index**, which is
the largest tree I actually built. Build 12.93 s and 1 377 MB peak RSS, `loc`
p50/p95 309/380 ms, `brief` p50/p95 197/236 ms, `serve --batch` 20/20 queries
answered. Zero failed calls at every size: loc 0/260, brief 0/260, batch 260/260
across the five runs. The two limits that bite are **RAM** (~7 kB per source file at
build, ~1.6 B of RAM per index byte for the resident daemon) and **per-query
latency** (~1-1.5 us per source file, because a query scans the whole index).

<!-- scale:begin -->

## Measured table

| files | dirs | nodes | edges | build s | build RSS MB | index MB | B/src | RSS B/idx B | loc p50 ms | loc p95 ms | brief p50 ms | brief p95 ms | brief B | batch s |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 1000 | 20 | 6242 | 14226 | 0.04 | 13.1 | 1.62 | 1620.9 | 8.5 | 1.90 | 2.27 | 1.89 | 2.15 | 1664 | 0.01 |
| 10000 | 200 | 62718 | 142596 | 0.46 | 86.7 | 16.59 | 1659.5 | 5.5 | 10.20 | 12.00 | 8.57 | 10.24 | 1696 | 0.06 |
| 50000 | 200 | 312811 | 712869 | 2.77 | 341.4 | 84.24 | 1684.8 | 4.3 | 48.55 | 54.34 | 39.23 | 42.94 | 1779 | 0.30 |
| 100000 | 400 | 625467 | 1425032 | 5.73 | 658.7 | 168.99 | 1689.9 | 4.1 | 100.59 | 103.84 | 76.61 | 83.13 | 1705 | 0.71 |
| 200000 | 800 | 1250223 | 2848054 | 12.93 | 1376.9 | 338.62 | 1693.1 | 4.3 | 309.43 | 380.45 | 197.06 | 235.65 | 1699 | 2.16 |

_One row per tree size actually built on this machine. A run of a given size replaces that size's row and keeps the others; `dirs`, `repeats` and query count are as reported by the run that wrote the row. See Reproduce below for the exact commands._

## Derived numbers

- **1000 files**: 1.62 MB index = 1621 B per source file; build peak RSS 13.1 MB = 8.49 B of RAM per index byte; loc p50/p95 1.9/2.3 ms; brief p50/p95 1.9/2.2 ms, mean answer 1664 B.
- **10000 files**: 16.59 MB index = 1660 B per source file; build peak RSS 86.7 MB = 5.50 B of RAM per index byte; loc p50/p95 10.2/12.0 ms; brief p50/p95 8.6/10.2 ms, mean answer 1696 B.
- **50000 files**: 84.24 MB index = 1685 B per source file; build peak RSS 341.4 MB = 4.30 B of RAM per index byte; loc p50/p95 48.5/54.3 ms; brief p50/p95 39.2/42.9 ms, mean answer 1779 B.
- **100000 files**: 168.99 MB index = 1690 B per source file; build peak RSS 658.7 MB = 4.10 B of RAM per index byte; loc p50/p95 100.6/103.8 ms; brief p50/p95 76.6/83.1 ms, mean answer 1705 B.
- **200000 files**: 338.62 MB index = 1693 B per source file; build peak RSS 1376.9 MB = 4.30 B of RAM per index byte; loc p50/p95 309.4/380.4 ms; brief p50/p95 197.1/235.7 ms, mean answer 1699 B.
- Build peak RSS fits a straight line over the whole range: `RSS_MB = 4.6 + 0.0068 * files` (R2 = 0.9992), i.e. 6.96 kB of RAM per source file plus a 4.6 MB fixed cost. Largest deviation from that line: 19.4%.
- Cost per file: loc p50 1.90 us/file at 1000 files vs 1.55 us/file at 200000; brief p50 1.89 -> 0.99 us/file.
- Same span, different slopes: files x200, index bytes x208.9, build RSS x104.9, loc p50 x163.1. Answer size stays flat (brief mean 1664 B at 1000 files, 1699 B at 200000 files).

<!-- scale:end -->

## What breaks

Measured facts only, in the order they hurt.

**1. Build RAM grows linearly at ~7 kB per source file.** Fitting the five
measured points gives `RSS_MB = 4.6 + 0.0068 * files` (R2 = 0.9992), i.e.
6.96 kB of RAM per source file plus a 4.6 MB floor. At 1 000 files that is
about 13 MB, at 200 000 files 1 377 MB. The fit is linear from 1 k to 200 k; the
19.5% worst deviation is at 1 000-10 000 files, where the fixed floor dominates
(13.4 kB/file at 1 k, 7.0 kB/file at 200 k). **× extrapolated** from that slope:
1 M files would need ~7 GB at build time, which is half this box's RAM.

**2. The resident daemon pays again, in RAM, for the whole index.** One
`serve --batch` over 20 queries on the 200 k index peaked at 553 572 kB
(541 MB) RSS for a 338.62 MB index, i.e. **1.63 B of RAM per index byte**, and
it used 292% CPU (it does spread over cores). **× extrapolated** at that ratio,
a 1 M-file repo (~1.7 GB index) would hold ~2.8 GB resident.
For comparison one `loc` process peaked at 182 772 kB (179 MB) on the same
index and took 0.36 s wall.

**3. Per-query latency is linear in repo size, so it is the hard wall.** `loc`
p50 goes 2.0 -> 10.2 -> 48.5 -> 100.6 -> 309.4 ms at 1 k/10 k/50 k/100 k/
200 k files: ~2 us per source file at 1 k (fixed cost dominates), then
0.97-1.55 us from 10 k to 200 k. The tail is worse than the median at
the top end (p95/p50 is 1.03 at 100 k but **1.23 at 200 k**; p95 jumps from 103.8 ms at
100 k to 380.4 ms at 200 k). **× extrapolated**: 1 M files
would put `loc` p50 near 1.5 s and p95 near 1.9 s, which is past the point where
an agent loop can afford it per step.

**4. The incremental path only skips a rebuild when nothing changed.** On the
200 k tree: a no-op `zincos b . -o idx` (no `-f`) answered
`UP2DATE N1250223 E2848054 F200000 72242096B 928ms` in 1.01 s wall / 415 756 kB
RSS, but `touch`ing **one** file made the next build a full rebuild: 12.96 s
wall, 1 410 328 kB RSS. So the 12.9 s build cost is paid on every single edit at
this size, not just the first.

**5. The build does not use the cores.** `/usr/bin/time -v` reports
"Percent of CPU this job got: 121%" for the 200 k build (117% at 50 k), i.e.
one core plus I/O. Five of six cores sit idle while the index is built.

**6. Answer size does not grow, only the time to produce it.** Mean `brief`
answer is 1 667 B at 1 k files and 1 699 B at 200 k files with `-b 1200`: the
budget caps it, so quality does not degrade with repo size, but the briefing
also does not get richer. What grows is the wait.

**7. Parallel batch buys throughput, not latency.** At 200 k, 20 queries through
`serve --batch` took 1.92-2.40 s wall with 20/20 answered, i.e. ~10 queries/s
(292% CPU), against ~3.2 queries/s for one `loc` process after another. But the
per-query server-side p50 rose to 380.6 ms versus 309.4 ms for a lone `loc`
call, so each query runs slower under 6-way contention on the same index.

**Not measured, read from code:** `FlatInv3.term_meta` stores postings offsets
as `u32` (`src/intel/inv/flat.rs:23`), so the flat RAM index is bounded at 4 GiB
of postings. Reaching that would need a tree well past the 200 k I ran, so it is
unverified here.

**What this does not measure.** Real repositories have bigger files, git history
(the synthetic tree has none, `hist: false`), tests and vendored code; absolute
bytes per repo will differ. The transferable results are the ratios: 1.69 kB of
index per source file, 2.15x the source bytes, 6.96 kB of build RAM per file,
~1.6 B of daemon RAM per index byte, ~1 us of `loc` per file.

Index composition at 200 k files (338.62 MB total): `.bnd` 165.89 MB (49%),
base `idx` 72.24 MB (21%), `.ninv` 69.26 MB (20%), `.inv` 24.39 MB (7%),
`.mtimes` 6.85 MB (2%).

## Reproduce

```bash
cd /home/rodrigues/Zincos

# the contract table, one row per size, 3 repeats, 20 loc + 20 brief per repeat
python3 bench_out/scale_probe.py --sizes 1000,10000,50000 --dirs 200 --repeats 3 \
    --out /tmp/zspA --json-out /tmp/zspA/raw.json

# single-size form used for the verification gate
python3 bench_out/scale_probe.py --sizes 1000 --files 1000 --dirs 20 --repeats 1

# the two sizes past the contract default (200 k goes to real disk: /tmp is tmpfs)
python3 bench_out/scale_probe.py --sizes 100000 --dirs 400 --repeats 2 --out /tmp/zspB
python3 bench_out/scale_probe.py --sizes 200000 --dirs 800 --repeats 2 \
    --out /home/rodrigues/scale_tmp
```

Each run writes its sizes' rows into the table above and leaves the other rows
alone, so the ledger accumulates. `--no-write` keeps the doc untouched.

Raw single-command equivalents behind the numbers above:

```bash
cd /tmp/zspA/tree_50000
/usr/bin/time -v -o t.txt ~/Zincos/target/release/zincos b . -o /tmp/zspA/idx_50000/idx -f
/usr/bin/time -v ~/Zincos/target/release/zincos loc "parse shard before merge" \
    -i /tmp/zspA/idx_50000/idx
/usr/bin/time -v ~/Zincos/target/release/zincos brief "parse shard before merge" \
    -i /tmp/zspA/idx_50000/idx -b 1200
printf '{"q":"parse shard before merge","n":10}\n' > b.jsonl
/usr/bin/time -v ~/Zincos/target/release/zincos serve -i /tmp/zspA/idx_50000/idx --batch b.jsonl

# incremental-build behaviour at 200 k
# the probe run above creates this scratch tree (regenerate it if you deleted it)
cd /home/rodrigues/scale_tmp/tree_200000
/usr/bin/time -v ~/Zincos/target/release/zincos b . -o /home/rodrigues/scale_tmp/idx_200000/idx
touch m000/src_000000.rs
/usr/bin/time -v ~/Zincos/target/release/zincos b . -o /home/rodrigues/scale_tmp/idx_200000/idx
```

`zincos b` treats the working directory as the repo root, so it must be run from
inside the tree; `-o` may point anywhere.
