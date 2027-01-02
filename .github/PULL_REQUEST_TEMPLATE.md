# Pull request

## What this changes

<!-- One paragraph: the old behavior, why it was wrong, the new behavior. Name the failing input. -->

## Gates

Paste the commands and their result. All five must pass before review.

- [ ] `cargo fmt --all --check`
- [ ] `cargo clippy --locked --all-targets -- -D warnings`
- [ ] `cargo test --locked`
- [ ] `bash scripts/check_invariants.sh`
- [ ] `python3 scripts/smoke_surfaces.py` (after `cargo build --release --locked`)

## CHANGELOG

- [ ] A bullet is added under `## [Unreleased]` in `CHANGELOG.md` (user-visible or agent-visible change)
- [ ] No bullet needed: test-only, formatting, or internal refactor with no output change

## Benchmark

- [ ] A benchmark number moved, and the before/after is in the CHANGELOG bullet with its script, `n`, and corpus
- [ ] No benchmark number moved, or this PR does not touch ranking, packing, slicing, doc extraction, or answer text

Script or path used: <!-- e.g. bench_out/brief_slice_span.py n=40 sympy+django -->

## Contract

- [ ] No answer line format, CLI flag, MCP tool name, MCP input schema, index format, or envelope field changed
- [ ] One of those changed, `docs/SEMVER.md` was applied, and this PR states whether it is breaking
- [ ] `scripts/smoke_surfaces.py` has a case for every command or flag added or renamed here

## Size

- [ ] This PR is one behavior change, reviewable in one sitting
- [ ] If it touches only documentation, it is under 150 changed lines

## Notes for review

<!-- Anything a reviewer should not have to rediscover: the fixture, the platform you ran it on, the gate you could not run locally and why. -->
