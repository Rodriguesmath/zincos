# Contributing

`zincos` is a deterministic code localization engine written against `std` alone. The constraints are
the product: zero external crates, no LLM, no network, no GPU. A patch that relaxes one of them is not
a smaller patch, it is a different project.

Read `README.md` sections 7 and 8 before changing an answer format, and `docs/SEMVER.md` before
changing anything an agent parses.

## Platform and toolchain

- Linux and Windows only. macOS is not supported and there is no plan to support it; do not add
  `cfg(target_os = "macos")` branches, CI legs, or install instructions for it.
- `rust-toolchain.toml` pins `1.101.0` with `rustfmt` and `clippy`. CI runs the same version on
  `ubuntu-latest` and `windows-latest`.
- MSRV is `1.88`, declared in `Cargo.toml` and checked in CI with `cargo check --locked`.
- Bumping the toolchain means editing `rust-toolchain.toml` and `.github/workflows/ci.yml` together
  in one commit, and fixing the new lints in that same commit.

## Build

```bash
cargo build --release --locked        # target/release/zincos
./target/release/zincos --help        # the command list this repo actually ships
```

## Gates

Every pull request must pass these six, in this order, on your machine before it is opened:

```bash
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
bash scripts/check_invariants.sh
python3 scripts/smoke_surfaces.py     # needs target/release/zincos: cargo build --release --locked
python3 scripts/perf_gate.py --gate   # order-of-magnitude latency/build regressions only
```

`smoke_surfaces.py` runs one plausible call per command against this repository and fails when a call
exits non-zero without being a documented refusal. It asserts nothing about the content — it is the
floor. If your change adds or renames a command or a flag, add its case there in the same PR.

`perf_gate.py` is a smoke alarm, not a benchmark: its budgets are ten times the measured
value, so it fails when a fast path is lost or a per-query scan appears, not when a shared
runner is noisy. CI runs it on Linux only, because a Windows runner's timing is not comparable.

CI additionally parses every `docs/figures/*.svg` and runs `cargo check --locked` on 1.88.

## Invariants

`scripts/check_invariants.sh` is the source of truth; CI runs the same file. It enforces three:

1. **Zero external crates.** `Cargo.lock` lists exactly one `[[package]]`, `zincos`.
2. **Bounded `unsafe`.** Production code (`src/`, excluding test files) stays at or under 10
   `unsafe fn` / `unsafe impl` / `unsafe {` sites. Raising the number is a deliberate edit to the
   budget in the script, argued in the PR, never a byproduct.
3. **Release unwinds.** `Cargo.toml` keeps `panic = "unwind"`. `abort` would kill `serve` and `mcp`
   without answering the client, which is worse than a lost request.

## Do not add dependencies

The crate is `std` only, on purpose. No `[dependencies]`, no `[build-dependencies]`, no
`dev-dependencies`, no vendored crate, no `build.rs` that pulls one in. Tests use `std` and the
fixtures in `tests/fixtures/`. If something seems to need a crate, the answer is a smaller scope or a
hand-written implementation — this includes argument parsing, JSON, regex, and hashing, all of which
already exist in `src/`.

## Commit style

Conventional Commits, with a scope naming the surface: `feat`, `fix`, `docs`, `test`, then
`(scope):`, then a sentence stating the behavior change in the present or past tense, lowercase,
no trailing period. The subject describes what the binary does differently, not which file moved.
Real examples from this repository:

```
feat(doc): Ruby `#` comments document sig and ctx
fix(mcp): zincos_ctx answered a bare 0hit
feat(brief): slice the sibling that has a body
docs(readme): the tool roster matches the binary again
test(smoke): one call per surface, and the flag reflex sig refused
```

One commit, one claim. A body is optional; when present it explains the failure and, if a number
moved, cites the number.

## Every increment is measured and gated

A change to ranking, packing, slicing, doc extraction, or any answer text is not accepted on
reasoning alone. It carries:

- A **before/after measurement** from a script under `bench_out/` (or `scripts/`), with `n`, the
  corpus, and the seed, so the number can be replayed.
- **Gates green**: the five commands above, plus `cargo test --locked` covering the regression. A
  ranking change without a test that fails on the old behavior is a claim, not a fix.

If the measurement does not support the change, the change does not land — say so in the PR and close
it. Negative results stay valuable: state them in the CHANGELOG bullet or the PR, do not delete them.

## Benchmarks and where numbers live

- `bench_out/*.py` are the measuring scripts; `bench_out/*.jsonl` are sealed result logs, one record
  per instance. Do not hand-edit a JSONL log — rerun the script.
- `scripts/bench_vs_rg.py` is the token benchmark against ripgrep; `bench_out/eval_full_ram.py` is the
  full 2,294-instance screening sweep.
- Written analyses live in `docs/` (`docs/stateful-benchmark.md`, `docs/v1.7-baseline.md`,
  `docs/v1.7-known-limits.md`). A figure in `docs/figures/` is generated by
  `scripts/gen_readme_figures.py` from those logs; regenerate rather than redraw.
- Quote a number with its denominator (`9/68 (13.2%)`) and the script that produced it.

## CHANGELOG

Every user-visible change gets a bullet under `## [Unreleased]` at the top of `CHANGELOG.md`, inside
an existing `### Added`, `### Changed`, `### Fixed`, or `### Removed` section, creating one only if it
does not exist. A bullet is one dense paragraph: what the old behavior was, why it was wrong, what it
does now, and the measured delta with its reproduction command. Formatting-only and test-only changes
do not need a bullet.

At release, `[Unreleased]` becomes `[1.7.x]` with the date; nothing else in the section is rewritten.

## Pull request size

A PR that touches only documentation may not exceed **150 changed lines**. Past that, split it by
topic — a reviewer can hold one argument at a time. Code PRs are held to the same spirit: one
behavior change, one reviewable diff, and no reformatting of files the change does not need.

## What a good PR contains

- The smallest diff that fixes the actual failure, with the failing input named.
- A test that fails before and passes after; contract-level answers belong in `tests/` or
  `src/serve/tests/`, unit-level ones in a `#[cfg(test)]` module next to the code.
- The gate output, pasted or summarized with the command that produced it.
- A CHANGELOG bullet when a user or an agent can observe the difference.

License: contributions are MIT, matching `LICENSE`. There is no CLA.
