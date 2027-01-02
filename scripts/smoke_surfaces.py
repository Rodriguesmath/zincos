#!/usr/bin/env python3
"""Does every surface still answer?

Each fix in this repository touches a shared helper -- the span builder, the hint decorator,
the index loader -- and the failure it causes shows up on a surface nobody re-read: `anchor`
lost bare-symbol resolution for weeks because the positional spec was read as an index path,
and no unit test looked at that command.

This runs one plausible call per command against the repository itself and fails when a call
exits non-zero without being one of the documented refusals (`0hit`, `0chg`, `0frame`, an
empty eval set). It asserts nothing about the content: it is the floor, not the ceiling.

Usage:
    python3 scripts/smoke_surfaces.py [--bin PATH] [--idx PATH]

Takes a few seconds; builds the index into a temporary file unless --idx names one.
"""

import argparse
import json
import pathlib
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
REPO = "src/tools/brief.rs"

# (argv, allowed_exit_codes)
CASES = [
    (["--help"], {0}),
    # `help <cmd>` is the reflex; it used to be an unknown command.
    (["help", "loc"], {0}),
    (["--version", "--json"], {0}),
    # `doctor` fails on a missing index and passes on the repo's own, so both codes are
    # legitimate here: the case proves the surface answers instead of crashing.
    (["doctor"], {0, 1}),
    (["doctor", "--json"], {0, 1}),
    # `watch --once` is the CI-shaped form: one incremental rebuild, then exit.
    (["watch", "--once"], {0, 1}),
    (["s"], {0}),
    (["gain"], {0}),
    (["loc", "scoped envelope delta", "-n", "3"], {0}),
    (["loc", "scoped envelope delta", "--json"], {0}),
    (["loc", "refusing zebra kiwi"], {0}),
    (["brief", "scoped envelope delta"], {0}),
    (["brief", "refusing zebra kiwi"], {0}),
    (["ctx", "scoped envelope delta", "-b", "600"], {0}),
    (["m", ".", "5"], {0}),
    (["m", REPO], {0}),
    (["sig", "src/tools/loc/policy.rs"], {0}),
    (["sig", "src/tools/loc/policy.rs", "--compact"], {0}),
    # `-i` is the reflex every other command rewards; `sig` must name the flag it refused.
    # A usage error answers 2, "nothing matched" answers 1: the two are different problems.
    (["sig", "src/tools/loc/policy.rs", "-i", "x"], {2}),
    (["sig"], {2}),
    (["x", "src/tools/brief.rs:cmd_map"], {0}),
    (["x", "src/tools/brief.rs:cmd_map", "--lean"], {0}),
    (["x", "src/tools/brief.rs:100-140"], {0}),
    (["anchor", "cmd_map"], {0}),
    (["anchor", f"{REPO}:cmd_map"], {0}),
    (["impact"], {0}),
    (["d"], {0}),
    (["q", "#hubs"], {0}),
    (["relations", "cmd_brief"], {0}),
    (["explain", "cmd_brief"], {0}),
    (["sem-impact", "cmd_brief"], {0}),
    (["cf", REPO], {0}),
    (["temporal", REPO], {0}),
    (["sim", "cmd_map"], {0}),
    (["f", "brief"], {0}),
    (["g", "fnv1a64", "-l"], {0}),
    (["trace"], {0}),
    (["mem", "q", "x"], {0}),
    (["init", "agents", "--print"], {0}),
    # A directory is a documented refusal for both tools.
    (["x", "src"], {1, 2}),
    (["sig", "src"], {1, 2}),
]


# Only these read an index; the rest take files, patterns or nothing, and appending `-i`
# would test the flag parser instead of the surface.
TAKES_INDEX = {
    "s",
    "loc",
    "brief",
    "ctx",
    "q",
    "impact",
    "relations",
    "explain",
    "sem-impact",
    "cf",
    "temporal",
    "sim",
    "trace",
    "eval",
}


def run(bin_path, args, idx):
    argv = [str(bin_path)] + args
    if idx and args and args[0] in TAKES_INDEX:
        argv += ["-i", str(idx)]
    return subprocess.run(argv, cwd=ROOT, capture_output=True, text=True)


def mcp_roundtrip(bin_path, idx):
    """tools/list must parse, and the two no-index/no-cache calls must answer."""
    lines = [
        json.dumps(
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": "smoke", "version": "1"},
                },
            }
        ),
        json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json.dumps(
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {"name": "zincos_map", "arguments": {"limit": 3}},
            }
        ),
        json.dumps(
            {
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {"name": "zincos_loc", "arguments": {"query": "scoped envelope delta"}},
            }
        ),
    ]
    proc = subprocess.run(
        [str(bin_path), "mcp", str(idx)],
        cwd=ROOT,
        input="\n".join(lines) + "\n",
        capture_output=True,
        text=True,
    )
    out = [l for l in proc.stdout.splitlines() if l.strip()]
    if len(out) != 4:
        return f"expected 4 responses, got {len(out)}"
    tools = json.loads(out[1])["result"]["tools"]
    if len(tools) < 18:
        return f"tools/list has {len(tools)} tools"
    for line in out[2:]:
        payload = json.loads(line)
        if "error" in payload:
            return f"tool call failed: {payload['error']}"
        if payload["result"].get("isError"):
            return f"tool call returned isError: {payload['result']['content'][0]['text'][:80]}"
    return None


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", default=str(ROOT / "target/release/zincos"))
    ap.add_argument("--idx", default="")
    args = ap.parse_args()
    bin_path = pathlib.Path(args.bin)
    if not bin_path.is_file():
        sys.exit(f"missing binary {bin_path}: cargo build --release")

    tmp = None
    if args.idx:
        idx = pathlib.Path(args.idx)
    else:
        tmp = tempfile.NamedTemporaryFile(suffix=".idx", delete=False)
        tmp.close()
        idx = pathlib.Path(tmp.name)
        build = subprocess.run(
            [str(bin_path), "b", ".", "-o", str(idx)],
            cwd=ROOT,
            capture_output=True,
            text=True,
        )
        if build.returncode != 0:
            sys.exit(f"index build failed: {build.stderr[:300]}")

    failures = []
    for argv, allowed in CASES:
        proc = run(bin_path, argv, idx if "--help" not in argv else None)
        label = " ".join(argv)
        if proc.returncode not in allowed:
            head = (proc.stderr or proc.stdout).strip().splitlines()
            failures.append((label, proc.returncode, head[0][:140] if head else ""))
            print(f"FAIL {label}")
        else:
            print(f"ok   {label}")

    err = mcp_roundtrip(bin_path, idx)
    print(("ok   " if not err else "FAIL ") + "mcp tools/list + map + loc")
    if err:
        failures.append(("mcp", err, ""))

    if tmp:
        pathlib.Path(tmp.name).unlink(missing_ok=True)
    print(f"\n{len(CASES) + 1 - len(failures)}/{len(CASES) + 1} surfaces answered")
    for label, code, msg in failures:
        print(f"  {label}: exit {code} {msg}")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
