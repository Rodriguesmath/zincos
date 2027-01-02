# Roadmap

Seven gaps between what `zincos` measures and what it takes for someone to use it. They are ordered by
what blocks adoption first, not by what is most interesting to build. Status is a fact about this
repository, not an estimate.

Nothing here carries a date. An item moves when the work lands with a measurement and the gates
green (`CONTRIBUTING.md`); until then the status stays as written. Status describes the released 1.7.0
artifact, not the working tree: work in progress counts when it ships.

| Gap | Name | Status |
| :-- | :--- | :----- |
| P0 | Distribution (installer, musl, docker, action, attestation) | **Done** — `scripts/install.sh`, `scripts/install.ps1`, musl leg, `SHA256SUMS`, provenance, `Dockerfile`, `action.yml`, README `## Install` |
| P1 | First contact (doctor, help examples, exit codes) | **Done** — `zincos doctor` (0/1, `--json`), `help <cmd>`, first-turn help footer, `--version --json`, exit-code contract |
| P2 | Confidence (codec fuzzing, bench gate in CI, coverage) | **Done** — `src/robustness.rs` (900 mutated cases over the three codecs, found and fixed two panics), `scripts/perf_gate.py --gate` on the Linux CI leg. Line coverage is still not measured |
| P3 | Governance (this batch) | **Done** |
| P4 | Scale (measure beyond 4k files, RSS of `serve`) | **Done** — `bench_out/scale_probe.py` + `docs/scale.md`, measured to 200 000 files (build RSS linear, daemon 1.63 B per index byte, latency the wall) |
| P5 | Multi-language benchmark | **Done** — `bench_out/multilang_recall.py` + `docs/multilang-benchmark.md` (Go .80, Java .867, Rust .85, Python .617, JS .265 at @5) |
| P6 | Integration (watch, MCP resources/cancellation, editor) | **Partial** — `zincos watch` shipped; MCP `resources`/`list` and an editor client are still planned |

## P0 — Distribution (installer, musl, docker, action, attestation)

What exists: `.github/workflows/release.yml` builds `x86_64-unknown-linux-gnu`,
`aarch64-unknown-linux-gnu`, and `x86_64-pc-windows-msvc` on every `v*` tag, packages a `.tar.gz`,
writes a `.sha256` beside it, and publishes a GitHub Release. A PGO build recipe lives in README
section 7.

What is missing from the 1.7.0 release: a one-line install script; `x86_64-unknown-linux-musl` (and,
if it builds, the aarch64 musl target) so the binary does not track a glibc floor; an image and its
entrypoint; a composite action that runs `b` and the gate commands; and build provenance attestation
on the published artifacts, so a downloaded tarball can be checked back to a commit. README currently
tells a reader to `cargo build --release`, which is a contributor path, not a user path.

Done when: a reader with no Rust toolchain installs a pinned 1.7.x on Linux or Windows from a command
that verifies a checksum, and the release notes say which commit each artifact came from.

## P1 — First contact (doctor, help examples, exit codes)

What exists: `zincos --help` prints one line per command, with flags, and `zincos --version` prints
`zincos 1.7.0`. Every tool answers on the repository itself, enforced by
`scripts/smoke_surfaces.py`. `s` and `gain` report index state and savings.

What is missing from the 1.7.0 release: `zincos doctor` — there is no single call that reports
toolchain, index presence, index staleness, whether `.git` was found, which sidecars (`.inv`,
`.ninv`, `.bnd`, `.sem`) are current, and why an index is being ignored. `--help` carries no example
line per command, so the first answer a user reads is the one they guessed at. Exit codes are `0`
success, `1` failure, `2` usage, and nothing distinguishes "no index yet" from "no results" from
"refused by policy" at the code level, only in the text.

Done when: a bug report can be answered by the output of one command, and `--help` shows a runnable
example for each of the documented commands. The bug-report template already asks for `doctor` output
"if available"; that clause disappears when it ships.

## P2 — Confidence (codec fuzzing, bench gate in CI, coverage)

What exists: `Z2C`, `ZINV3`, `NINV1`, `ZBND1`, and `ZSEM1` decoders reject bad magic, wrong schema,
truncation, and corruption, with hand-written tests (`src/graph/tests.rs`, `src/intel/tests.rs`, and
`src/serve/tests/bundle.rs`) and adversarial cases in `src/serve/tests/security.rs`.

What is missing: no fuzz harness — corruption is tested by fixtures, not by generated input; a bench
number can regress without CI noticing, because `.github/workflows/ci.yml` runs fmt, clippy, the
invariant script, tests, a release build, and SVG validation, and no benchmark; and there is no
coverage measurement, so "which surface has no test" is answered by reading the tree.

Done when: a decoder target fuzzes on every push, a ranking benchmark runs as a gate with a stated
threshold, and coverage is reported per module.

## P3 — Governance (this batch) — Done

Landed in one commit, because none of it changes an answer:

- `SECURITY.md` — private reporting through GitHub Security Advisories, supported versions, in-scope
  surfaces (index parsing, path containment, daemons, injection), and the explicit out-of-scope list.
- `CONTRIBUTING.md` — build, the five gates, the invariants from `scripts/check_invariants.sh`, the
  commit style this repository uses, the measured-increment rule, the CHANGELOG convention, and the
  150-line cap on a documentation-only PR.
- `CODE_OF_CONDUCT.md` — Contributor Covenant 2.1, enforcement by the repository maintainer.
- `.github/ISSUE_TEMPLATE/bug_report.yml`, `.github/ISSUE_TEMPLATE/feature_request.yml`,
  `.github/PULL_REQUEST_TEMPLATE.md` — the questions a report must answer, and the gates a PR must
  show.
- `docs/ROADMAP.md` and `docs/SEMVER.md` — this file and the contract that decides what is breaking.

Done. No follow-up work is tracked here; a change to any of these files is a normal pull request.

## P4 — Scale (measure beyond 4k files, RSS of `serve`)

What exists: measured latency and memory on a 1,707-file repository (`.sem` sidecar ~2.5 MB against a
715 KB `Z2C` index, in `docs/v1.7-known-limits.md`), and the full 2,294-instance SWE-bench sweep
through `bench_out/eval_full_ram.py`.

What is missing: no published curve past roughly 4k files — the shape of build time, index size, and
query latency at 20k and 100k files is unknown, and the flat CSR plus per-node SoA layout is exactly
what would change if it is super-linear. Resident memory of `serve` and `mcp` under a long session is
not reported either; the daemons mmap a `ZBND1` bundle, and nobody has written down the RSS a
maintainer should expect.

Done when: build time, query latency, and RSS are measured at several tree sizes with the scripts
committed, and the numbers are in `docs/`, not in a commit message.

## P5 — Multi-language benchmark

What exists: `bench_out/deepswe113/` holds a DeepSWE-113 run (`run_deepswe113.py`, `results.jsonl`)
across languages, and the README references it.

What is missing: a per-language breakdown with the same rigor as the Python-heavy SWE-bench numbers —
recall by language, with `n` per language large enough to mean something, and an honest statement of
which languages the extractors handle well (Rust and C have specialist extractors; the rest use the
shared brace/indent extractors).

Done when: a table in `docs/` states recall per language with its denominator, and README section 4
cites it instead of one aggregate number.

## P6 — Integration (watch, MCP resources/cancellation, editor)

What exists: 18 MCP tools over JSON-RPC 2.0 stdio, stateful `sid` sessions with a delta envelope,
`serve --stdio/--sock/--batch`, and `zincos init claude|gemini|vibe|codex|agents` writing an agent
instruction snippet.

What is missing: no `watch` — the index is rebuilt when a caller asks, not when a file changes; the
MCP surface implements tools only, with no resources, no progress notifications, and no
`notifications/cancelled` handling, so a long `ctx` cannot be abandoned; and editor integration is
limited to pasting a snippet, with no LSP or native plugin.

Done when: an index can be kept warm without polling, a long MCP call can be cancelled without
killing the session, and at least one editor consumes the server without a hand-written config.
