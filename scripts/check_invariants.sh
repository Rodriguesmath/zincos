#!/usr/bin/env bash
# Invariants this project promises, enforced instead of documented.
#
#   1. Zero external crates: `Cargo.lock` may list only `zincos`.
#   2. Bounded `unsafe`: production code stays at the audited budget.
#   3. Release unwinds: `panic = "abort"` would defeat `serve`/`mcp` panic recovery.
#
# Run locally with `./scripts/check_invariants.sh`; CI runs the same file.
set -euo pipefail

fail() {
  echo "FAIL: $*" >&2
  exit 1
}

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

# 1. Zero external crates.
packages=$(grep -c '^\[\[package\]\]' Cargo.lock || true | tr -d '[:space:]')
if [ "$packages" -ne 1 ]; then
  fail "Cargo.lock lists $packages packages; zincos ships with zero external crates"
fi
echo "ok: 1 package in Cargo.lock (zero external crates)"

# 2. Unsafe budget. Counts real unsafe items/blocks in production code only, so
# comments, string literals ("unsafe ") and test harnesses do not skew the number.
unsafe_budget=10
unsafe_used=$(grep -rhoE '\bunsafe (fn|impl|\{)' src \
  --include='*.rs' --exclude-dir=tests --exclude='tests*.rs' | wc -l | tr -d '[:space:]')
if [ "$unsafe_used" -gt "$unsafe_budget" ]; then
  fail "src/ has $unsafe_used production 'unsafe' sites, budget is $unsafe_budget (raise it deliberately)"
fi
echo "ok: $unsafe_used/$unsafe_budget production 'unsafe' sites"

# 3. Release profile must unwind so daemon handlers can turn a panic into an error.
if ! grep -qE '^\s*panic\s*=\s*"unwind"' Cargo.toml; then
  fail 'release profile must set panic = "unwind"; "abort" kills serve/mcp without a response'
fi
echo 'ok: release profile uses panic = "unwind"'

echo "all invariants hold"
