#!/usr/bin/env python3
"""A/B of the three BM25F field weights, through the fast screen -- one at a time.

The weights are compiled constants (`intel/inv/query.rs` for the disk path,
`intel/inv/flat.rs` for the RAM path, both mirrored from the same numbers). To run a
point, patch both, `cargo build --release`, and run `bench_out/eval_full_ram.py`; the
rows below are what it printed. An earlier revision of this experiment carried a
`ZINCOS_W_*` environment override; it was removed once the sweep showed no effect
worth keeping a backdoor in the ranking hot path for.

Measured 2027-01-02, fast screen n=2197 answerable, 4.0s per point:

    W_PATH   Any@1    Any@5    Any@10   MRR    uncited@1
      2.8    59.35%   85.12%   90.94%  .7026     43.97%
      2.2    59.31%   84.98%   90.90%  .7020     44.08%
      1.6    59.35%   84.98%   90.94%  .7023     44.20%
      1.0    59.44%   84.89%   90.90%  .7025     44.42%

    W_SYM    Any@1    Any@5    Any@10   MRR    uncited@1
      3.2    59.44%   85.21%   90.81%  .7029     44.42%
      2.2    59.35%   85.12%   90.94%  .7026     43.97%
      1.4    59.54%   84.89%   90.85%  .7030     44.42%

    W_BODY   Any@1    Any@5    Any@10   MRR    uncited@1
      1.6    58.76%   84.25%   90.76%  .6972     43.86%
      1.0    59.35%   85.12%   90.94%  .7026     43.97%
      0.6    59.76%   85.12%   91.03%  .7046     44.64%

Read: a rank-1 rate moves 0.1-0.6pp across a 3x change in a field weight, and the
sampling error of the screen at this n is about 1pp. The surface is flat, so the
weights are not where the remaining loss is: the miss is structural (a file that no
field mentions), not a misallocation between fields. Do not spend more time here
without a new feature in the index.

A second structural attempt, also inside the noise
--------------------------------------------------

`apply_directory_spread` -- lift the weaker members of a directory by a fraction of its
best score, motivated by the `39.9%` of rank-2/3 misses that have a same-directory
sibling at rank 1 -- measured:

    factor   Any@1    Any@5    Any@10   MRR
      0.00   59.35%   85.12%   90.94%  .7026     (mechanism off; reproduces the baseline)
      0.10   59.49%   85.48%   90.81%  .7043
      0.20   59.54%   85.30%   90.99%  .7042

The direction is right at both non-zero points and the size is `0.15-0.19pp`, which is a
fifth of the screen's own sampling error (`~1pp` at n=2197). It was not shipped: a live
ranking stage needs evidence, and two points inside the noise on one corpus are not
evidence. The honest reading is that the screen cannot resolve an effect this small, so
any future structural term must either be much larger or wait for a bigger corpus.

What this closes: lexical ranking, field weighting and directory proximity all sit at
`~59%` rank 1. The remaining loss is a file that the issue text and the file's own terms
do not connect at all -- which needs a signal the index does not have today, not a
redistribution of the signals it does.
"""

import sys


def main():
    print(__doc__)
    return 0


if __name__ == "__main__":
    sys.exit(main())
