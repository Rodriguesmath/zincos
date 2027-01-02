# Security Policy

`zincos` reads untrusted repositories and answers to programs. Both are attack surface.

## Supported versions

| Version | Supported |
| :------ | :-------- |
| 1.7.x   | Yes       |
| < 1.7   | No — upgrade to 1.7.x |

Only the latest 1.7.x release receives fixes. Builds from `main` are development builds; report
against a tagged release and say which one (`zincos --version`).

## Reporting a vulnerability

Use GitHub Security Advisories on this repository:
<https://github.com/Rodriguesmath/zincos/security/advisories/new>

Do not open a public issue containing a working exploit, a malicious index file, or a path that
escapes containment. If the advisory form is unavailable to you, open an issue that says only that
you have a security report and asks for a private channel — no details in the issue body.

Include, as far as you have them:

- `zincos --version` and the target triple or OS (`uname -a` / `winver`).
- The exact command line, and whether it ran as CLI, `serve`, `mcp`, or through an editor integration.
- A minimal input: the repository shape, the fixture file, or the crafted index/bundle bytes.
- What you expected, what happened, and whether it is reachable from an untrusted repository without
  a second user action.

## Scope

In scope:

- **Index and bundle parsing of untrusted repositories.** `Z2C` (`src/graph/codec.rs`), `ZINV3` /
  `NINV1` (`src/intel/inv/`, validated in `src/tools/loc/disk.rs`), `ZBND1` (`src/serve/bundle.rs`),
  `ZSEM1` (`src/semantic/codec.rs`).
  A crafted or truncated file must be rejected, not read past its bounds, not panic in a way that
  takes down a daemon, and not allocate an unbounded amount from a small input. Out-of-bounds reads,
  integer-overflow-backed slicing, and unbounded allocation from a header field are all in scope.
- **Path containment and secret exclusion** (`src/security.rs`): a repository path or query that
  reaches outside the indexed root, into `.git`, or into a file the exclusion list is supposed to
  deny (`.env`, `*.key`, `*.pem`), including through symlinks, `..` components, globs, or
  Windows-specific path spellings.
- **The MCP and serve daemons** (`src/serve/`): `mcp` over stdio, `serve --stdio`, `--sock` (Unix
  domain socket), `--batch`. Cross-session leakage between `sid` values, answering with another
  repository's contents, a handler panic that leaves the client without a JSON-RPC response, and
  JSON escaping in any answer field.
- **Command injection or argument confusion** where a repository-controlled value (file name, symbol
  name, diff hunk) ends up interpreted as a flag, a path, or shell syntax.
- **Denial of service from a crafted file**, as distinct from a large but honest tree: a few hundred
  bytes that cause super-linear work or a crash is a bug; indexing a repository you chose is not.

Out of scope:

- **No network access exists by design.** The crate is `std` only, with zero external crates, no HTTP
  client, and no telemetry or phone-home of any kind. There is nothing to intercept, so "network
  egress" and "telemetry" reports cannot be actioned — but a dependency or an outbound connection
  appearing in a build is a supply-chain report and is in scope.
- Absent features: no macOS support, no PCRE2 / lookaround / backreferences in `g`, no `--no-ignore`
  flag. These are documented limits (`docs/v1.7-known-limits.md`), not vulnerabilities.
- Benchmark and ranking numbers, answer quality, and token counts.
- Anything that requires an attacker to already control the user's shell, the `zincos` binary, or the
  index directory.
- Findings from a scanner with no reproduction.

## Response expectations

This is a single-maintainer project. Reports are handled on a best-effort basis:

- Acknowledgement and a first assessment when available; no fixed timeline, no SLA.
- A fix lands on the supported 1.7.x line with a regression test that fails before it and passes
  after, plus a CHANGELOG entry. Where a format or answer change is unavoidable, `docs/SEMVER.md`
  decides whether it is a breaking change and what the version bump must be.
- Credit in the CHANGELOG entry unless you ask to stay anonymous.
- **No bug bounty.** There is no payment, and no program that pays for reports.

Good-faith research on your own repositories and on test fixtures is welcome. Do not run
exploitation against infrastructure you do not own; this project has none, so the only systems
involved are yours.

## Disclosure

Coordinated disclosure: the advisory stays private while a fix is prepared, then is published with
the release. If a report is declined as out of scope, the reason is stated in the advisory thread.
