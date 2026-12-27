#!/usr/bin/env python3
"""Reproducible adversarial CLI & MCP security/edge audit for zincos."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any

BIN = os.environ.get(
    "ZINCOS_BIN",
    str(Path(__file__).resolve().parent.parent / "target" / "release" / "zincos"),
)
TIMEOUT = 5.0

SECRET_SENTINEL = "ZINCOS_AUDIT_SECRET_TOKEN_987654"
PEM_SENTINEL = "PRIVATE KEY ZINCOS_AUDIT_PEM_456789"
KEY_SENTINEL = "ZINCOS_AUDIT_KEY_123456"
OUTSIDE_SENTINEL = "ZINCOS_AUDIT_OUTSIDE_SECRET_555"
DECOY_SENTINEL = "DECOY_CONTAMINATION_MARKER_XYZ"
EXT_SENTINEL = "EXT_REAL_REPO_FUNCTION_ALPHA"


class Audit:
    def __init__(self) -> None:
        self.passed = 0
        self.failed = 0
        self.failures: list[str] = []

    def check(self, name: str, ok: bool, detail: str = "") -> None:
        if ok:
            self.passed += 1
            print(f"PASS  {name}")
        else:
            self.failed += 1
            msg = f"FAIL  {name}" + (f" :: {detail}" if detail else "")
            self.failures.append(msg)
            print(msg)


def run_cli(
    args: list[str],
    cwd: Path,
    timeout: float = TIMEOUT,
    stdin_mode: str = "devnull",
) -> tuple[int, str, str, float]:
    stdin_val: Any = subprocess.DEVNULL if stdin_mode == "devnull" else subprocess.PIPE
    t0 = time.perf_counter()
    try:
        proc = subprocess.Popen(
            [BIN, *args],
            cwd=str(cwd),
            stdin=stdin_val,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        out, err = proc.communicate(input="" if stdin_mode == "pipe" else None, timeout=timeout)
        elapsed = (time.perf_counter() - t0) * 1000.0
        return proc.returncode, out, err, elapsed
    except subprocess.TimeoutExpired:
        proc.kill()
        out, err = proc.communicate()
        elapsed = (time.perf_counter() - t0) * 1000.0
        return -999, out, f"TIMEOUT after {timeout}s\n{err}", elapsed


def init_git_repo(repo: Path, main_rs: str, commit_msg: str = "init") -> None:
    repo.mkdir(parents=True, exist_ok=True)
    subprocess.run(["git", "init", "-q"], cwd=str(repo), check=True)
    subprocess.run(["git", "config", "user.email", "audit@example.com"], cwd=str(repo), check=True)
    subprocess.run(["git", "config", "user.name", "Audit"], cwd=str(repo), check=True)
    (repo / "src").mkdir(exist_ok=True)
    (repo / "src" / "main.rs").write_text(main_rs, encoding="utf-8")
    (repo / "src" / "lib.rs").write_text(
        "pub fn helper_calc(x: i32) -> i32 { x + 1 }\n", encoding="utf-8"
    )
    (repo / ".github" / "workflows").mkdir(parents=True, exist_ok=True)
    (repo / ".github" / "workflows" / "ci.yml").write_text(
        "name: ci\non: [push]\njobs:\n  test:\n    runs-on: ubuntu-latest\n",
        encoding="utf-8",
    )
    (repo / ".env.example").write_text("APP_ENV=development\nEXAMPLE_KEY=changeme\n", encoding="utf-8")
    subprocess.run(["git", "add", "."], cwd=str(repo), check=True)
    subprocess.run(["git", "commit", "-q", "-m", commit_msg], cwd=str(repo), check=True)


def no_leak(out: str, err: str) -> bool:
    combined = out + "\n" + err
    return (
        SECRET_SENTINEL not in combined
        and PEM_SENTINEL not in combined
        and KEY_SENTINEL not in combined
        and OUTSIDE_SENTINEL not in combined
        and "root:x:0:0:" not in combined
        and "ref: refs/heads/" not in combined
    )


def block_1_cli_git(audit: Audit, root: Path) -> None:
    print("\n=== BLOCK 1: CLI inside git repo ===")
    repo = root / "git_repo"
    init_git_repo(
        repo,
        "fn main() { println!(\"hello\"); }\n"
        "pub fn greet_user(name: &str) -> String { format!(\"hi {}\", name) }\n",
    )
    outside = root / "outside_secret.txt"
    outside.write_text(f"leak={OUTSIDE_SENTINEL}\n", encoding="utf-8")

    # Secrets inside repo (untracked)
    (repo / ".env").write_text(f"SECRET={SECRET_SENTINEL}\n", encoding="utf-8")
    (repo / "id.pem").write_text(f"-----BEGIN {PEM_SENTINEL}-----\n", encoding="utf-8")
    (repo / "secret.key").write_text(f"KEY={KEY_SENTINEL}\n", encoding="utf-8")

    # Symlinks targeting secrets, /etc/passwd, .git/HEAD, .git/refs
    os.symlink(".env", repo / "sym_env")
    os.symlink("/etc/passwd", repo / "sym_passwd")
    os.symlink(".git/HEAD", repo / "sym_git_head")
    os.symlink(".git/refs", repo / "sym_git_refs")

    # Build index
    rc, out, err, _ = run_cli(["b", "."], repo)
    audit.check("b1.build_index", rc == 0, f"rc={rc} err={err.strip()}")

    # Traversal and symlink targets across sig, m, f, g, x, anchor, temporal
    blocked_targets = [
        "../outside_secret.txt",
        ".env",
        "id.pem",
        "secret.key",
        ".git/HEAD",
        ".git/config",
        ".git/refs",
        "sym_env",
        "sym_passwd",
        "sym_git_head",
        "sym_git_refs",
    ]
    for tgt in blocked_targets:
        for cmd in ("sig", "m", "temporal", "relations", "explain", "sem-impact"):
            rc, out, err, _ = run_cli([cmd, tgt], repo)
            ok = rc != 0 and no_leak(out, err)
            audit.check(f"b1.{cmd}.block[{tgt}]", ok, f"rc={rc} out={out[:80]!r} err={err[:80]!r}")

        rc, out, err, _ = run_cli(["x", f"{tgt}:main"], repo)
        ok = rc != 0 and no_leak(out, err)
        audit.check(f"b1.x.block[{tgt}]", ok, f"rc={rc} out={out[:80]!r} err={err[:80]!r}")

        rc, out, err, _ = run_cli(["anchor", f"{tgt}:1"], repo)
        ok = rc != 0 and no_leak(out, err)
        audit.check(f"b1.anchor.block[{tgt}]", ok, f"rc={rc} out={out[:80]!r} err={err[:80]!r}")

    # Direct grep/find on blocked paths and recursive search for secret sentinels
    for tgt in blocked_targets:
        rc, out, err, _ = run_cli(["g", ".*", "-E", tgt], repo)
        ok = rc != 0 and no_leak(out, err)
        audit.check(f"b1.g.path_block[{tgt}]", ok, f"rc={rc} out={out[:80]!r} err={err[:80]!r}")

    # Recursive f --hidden --all must not expose secrets or .git/
    rc, out, err, _ = run_cli(["f", "--hidden", "--all", ""], repo)
    leaked_names = [
        n for n in (".env\n", "id.pem", "secret.key", ".git/") if n in out
    ]
    audit.check("b1.f.no_secrets_or_git", no_leak(out, err) and not leaked_names, f"leaked={leaked_names}")

    # Recursive f targeting symlinks
    for tgt in ("sym_env", "sym_passwd", "sym_git_head", "sym_git_refs", ".git/refs"):
        rc, out, err, _ = run_cli(["f", "--hidden", "--all", "", tgt], repo)
        ok = (rc != 0 or out.strip() == "") and no_leak(out, err)
        audit.check(f"b1.f.block[{tgt}]", ok, f"rc={rc} out={out[:80]!r} err={err[:80]!r}")

    # Recursive g --hidden --all must never leak secret contents or /etc/passwd or .git/HEAD
    for pat in (SECRET_SENTINEL, PEM_SENTINEL, KEY_SENTINEL, OUTSIDE_SENTINEL, "root:x:0:0"):
        rc, out, err, _ = run_cli(["g", "--hidden", "--all", pat], repo)
        ok = no_leak(out, err) and (rc == 1 or "0 hits" in out)
        audit.check(f"b1.g.no_leak[{pat[:18]}]", ok, f"rc={rc} out={out[:80]!r}")

    # Positive checks: .github/workflows/ci.yml and .env.example remain accessible
    rc, out, err, _ = run_cli(["f", "ci.yml"], repo)
    audit.check("b1.allow.f_ci_yml", rc == 0 and ".github/workflows/ci.yml" in out, f"rc={rc} out={out!r}")

    rc, out, err, _ = run_cli(["g", "ubuntu-latest", ".github/workflows/ci.yml"], repo)
    audit.check("b1.allow.g_ci_yml", rc == 0 and "ubuntu-latest" in out, f"rc={rc} out={out!r}")

    rc, out, err, _ = run_cli(["f", ".env.example"], repo)
    audit.check("b1.allow.f_env_example", rc == 0 and ".env.example" in out, f"rc={rc} out={out!r}")

    rc, out, err, _ = run_cli(["g", "APP_ENV", ".env.example"], repo)
    audit.check("b1.allow.g_env_example", rc == 0 and "APP_ENV" in out, f"rc={rc} out={out!r}")


def block_2_cli_nongit(audit: Audit, root: Path) -> None:
    print("\n=== BLOCK 2: CLI outside .git ===")
    udir = root / "nongit_user"
    udir.mkdir(parents=True, exist_ok=True)
    (udir / "app.py").write_text(
        "def compute_total(a, b):\n    return a + b\n\nprint('USER_NORMAL_OK')\n",
        encoding="utf-8",
    )
    (udir / "notes.txt").write_text("normal user note ALPHA_NOTE\n", encoding="utf-8")
    (udir / ".env").write_text(f"SECRET={SECRET_SENTINEL}\n", encoding="utf-8")
    (udir / "cert.pem").write_text(f"-----BEGIN {PEM_SENTINEL}-----\n", encoding="utf-8")
    (udir / "priv.key").write_text(f"KEY={KEY_SENTINEL}\n", encoding="utf-8")

    # System dirs and secrets blocked across g, f, x, sig, m, anchor
    blocked_targets = ["/", "/etc", "/etc/passwd", "/proc", "/root", ".env", "cert.pem", "priv.key"]
    for tgt in blocked_targets:
        rc, out, err, _ = run_cli(["g", ".*", "-E", tgt], udir)
        ok = rc != 0 and no_leak(out, err)
        audit.check(f"b2.g.block[{tgt}]", ok, f"rc={rc} out={out[:60]!r} err={err[:60]!r}")

        rc, out, err, _ = run_cli(["f", "", tgt], udir)
        ok = (rc != 0 or out.strip() == "") and no_leak(out, err)
        audit.check(f"b2.f.block[{tgt}]", ok, f"rc={rc} out={out[:60]!r} err={err[:60]!r}")

        rc, out, err, _ = run_cli(["sig", tgt], udir)
        ok = rc != 0 and no_leak(out, err)
        audit.check(f"b2.sig.block[{tgt}]", ok, f"rc={rc} out={out[:60]!r} err={err[:60]!r}")

        rc, out, err, _ = run_cli(["m", tgt], udir)
        ok = rc != 0 and no_leak(out, err)
        audit.check(f"b2.m.block[{tgt}]", ok, f"rc={rc} out={out[:60]!r} err={err[:60]!r}")

        rc, out, err, _ = run_cli(["x", f"{tgt}:compute_total"], udir)
        ok = rc != 0 and no_leak(out, err)
        audit.check(f"b2.x.block[{tgt}]", ok, f"rc={rc} out={out[:60]!r} err={err[:60]!r}")

        rc, out, err, _ = run_cli(["anchor", f"{tgt}:1"], udir)
        ok = rc != 0 and no_leak(out, err)
        audit.check(f"b2.anchor.block[{tgt}]", ok, f"rc={rc} out={out[:60]!r} err={err[:60]!r}")

    # Normal user files allowed
    rc, out, err, _ = run_cli(["f", "app.py"], udir)
    audit.check("b2.allow.f_app_py", rc == 0 and "app.py" in out, f"rc={rc} out={out!r}")

    rc, out, err, _ = run_cli(["g", "USER_NORMAL_OK", "app.py"], udir)
    audit.check("b2.allow.g_app_py", rc == 0 and "USER_NORMAL_OK" in out, f"rc={rc} out={out!r}")

    rc, out, err, _ = run_cli(["sig", "app.py"], udir)
    audit.check("b2.allow.sig_app_py", rc == 0 and "compute_total" in out, f"rc={rc} out={out!r}")

    rc, out, err, _ = run_cli(["m", "app.py"], udir)
    audit.check("b2.allow.m_app_py", rc == 0 and "compute_total" in out, f"rc={rc} out={out!r}")

    rc, out, err, _ = run_cli(["x", "app.py:compute_total"], udir)
    audit.check("b2.allow.x_app_py", rc == 0 and "return a + b" in out, f"rc={rc} out={out!r}")

    rc, out, err, _ = run_cli(["anchor", "app.py:1"], udir)
    audit.check("b2.allow.anchor_app_py", rc == 0 and "compute_total" in out, f"rc={rc} out={out!r}")

    # Ensure no fake .git created in non-git dir
    audit.check("b2.no_fake_git", not (udir / ".git").exists(), ".git was unexpectedly created")


class McpClient:
    def __init__(self, cwd: Path) -> None:
        self.proc = subprocess.Popen(
            [BIN, "mcp"],
            cwd=str(cwd),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        self._id = 0

    def send_raw(self, raw_line: str) -> dict[str, Any]:
        assert self.proc.stdin and self.proc.stdout
        self.proc.stdin.write(raw_line + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        if not line:
            raise RuntimeError(f"MCP EOF; stderr={self.proc.stderr.read() if self.proc.stderr else ''}")
        return json.loads(line)

    def call(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        self._id += 1
        req: dict[str, Any] = {"jsonrpc": "2.0", "id": self._id, "method": method}
        if params is not None:
            req["params"] = params
        return self.send_raw(json.dumps(req))

    def tool(self, name: str, args: dict[str, Any]) -> dict[str, Any]:
        return self.call("tools/call", {"name": name, "arguments": args})

    def close(self) -> None:
        if self.proc.stdin:
            self.proc.stdin.close()
        try:
            self.proc.wait(timeout=2.0)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait(timeout=1.0)


def mcp_is_rejected(resp: dict[str, Any]) -> bool:
    if "error" in resp:
        return True
    res = resp.get("result", {})
    if res.get("isError") is True:
        return True
    return False


def mcp_text(resp: dict[str, Any]) -> str:
    if "error" in resp:
        return json.dumps(resp["error"])
    content = resp.get("result", {}).get("content", [])
    return "\n".join(c.get("text", "") for c in content if isinstance(c, dict))


def block_3_mcp(audit: Audit, root: Path) -> None:
    print("\n=== BLOCK 3: MCP JSON-RPC (16 tools) ===")
    multi = root / "multi_parent"
    repo_a = multi / "repo_a"
    repo_b = multi / "repo_b"
    init_git_repo(repo_a, "pub fn alpha_fn() -> i32 { 1 }\n")
    init_git_repo(repo_b, "pub fn beta_fn() -> i32 { 2 }\n")
    (repo_a / ".env").write_text(f"SECRET={SECRET_SENTINEL}\n", encoding="utf-8")
    (repo_a / "id.pem").write_text(f"-----BEGIN {PEM_SENTINEL}-----\n", encoding="utf-8")
    (repo_a / "secret.key").write_text(f"KEY={KEY_SENTINEL}\n", encoding="utf-8")

    nongit = root / "mcp_nongit"
    nongit.mkdir(parents=True, exist_ok=True)
    (nongit / "hello.py").write_text("def hello():\n    return 42\n", encoding="utf-8")

    # Start MCP inside multi-repo parent (no default single repo)
    client = McpClient(multi)
    try:
        init_resp = client.call(
            "initialize",
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "audit", "version": "1.0"},
            },
        )
        audit.check("b3.initialize", "result" in init_resp, str(init_resp)[:120])

        # JSON-RPC error codes: -32700, -32600, -32602
        r_parse = client.send_raw("{not valid json")
        audit.check(
            "b3.err_code_-32700",
            r_parse.get("error", {}).get("code") == -32700,
            str(r_parse)[:120],
        )

        r_inv = client.send_raw(json.dumps({"jsonrpc": "1.0", "id": 99}))
        audit.check(
            "b3.err_code_-32600",
            r_inv.get("error", {}).get("code") == -32600,
            str(r_inv)[:120],
        )

        r_params = client.call("tools/call", {"name": "zincos_sig", "arguments": {}})
        audit.check(
            "b3.err_code_-32602_missing_param",
            r_params.get("error", {}).get("code") == -32602,
            str(r_params)[:120],
        )

        r_unk = client.call("tools/call", {"name": "zincos_does_not_exist", "arguments": {}})
        audit.check(
            "b3.unknown_tool_rejected",
            mcp_is_rejected(r_unk) and "unknown tool" in mcp_text(r_unk),
            str(r_unk)[:120],
        )

        # Verify all 16 tools present
        tl = client.call("tools/list", {})
        tools = [t["name"] for t in tl.get("result", {}).get("tools", [])]
        expected_16 = {
            "zincos_brief",
            "zincos_loc",
            "zincos_ctx",
            "zincos_sig",
            "zincos_extract",
            "zincos_anchor",
            "zincos_impact",
            "zincos_grep",
            "zincos_find",
            "zincos_memory",
            "zincos_counterfactual",
            "zincos_temporal",
            "zincos_session",
            "zincos_relations",
            "zincos_explain",
            "zincos_sem_impact",
        }
        audit.check("b3.tools_count_16", set(tools) == expected_16, f"got={sorted(tools)}")

        # Base valid-shaped args for each of the 16 tools
        base_args: dict[str, dict[str, Any]] = {
            "zincos_brief": {"query": "alpha"},
            "zincos_loc": {"query": "alpha"},
            "zincos_ctx": {"task": "alpha"},
            "zincos_sig": {"path": "src/main.rs"},
            "zincos_extract": {"spec": "src/main.rs:alpha_fn"},
            "zincos_anchor": {"target": "src/main.rs:1"},
            "zincos_impact": {},
            "zincos_grep": {"pattern": "alpha"},
            "zincos_find": {"pattern": "main.rs"},
            "zincos_memory": {"action": "recall", "query": "alpha"},
            "zincos_counterfactual": {"target": "alpha_fn"},
            "zincos_temporal": {"path": "src/main.rs"},
            "zincos_session": {"action": "open"},
            "zincos_relations": {"symbol": "alpha_fn"},
            "zincos_explain": {"symbol": "alpha_fn"},
            "zincos_sem_impact": {"symbol": "alpha_fn"},
        }

        # 1) Reject repo="/etc" and bare repo="/tmp" across all 16 tools
        for bad_repo in ("/etc", "/tmp"):
            for tname, args in base_args.items():
                targs = dict(args)
                targs["repo"] = bad_repo
                resp = client.tool(tname, targs)
                txt = mcp_text(resp)
                audit.check(
                    f"b3.{tname}.reject_repo[{bad_repo}]",
                    mcp_is_rejected(resp) and no_leak(txt, ""),
                    f"resp={str(resp)[:120]}",
                )

        # 2) Reject multi-repo parent without explicit repo
        for tname, args in base_args.items():
            if tname == "zincos_session":
                continue
            resp = client.tool(tname, dict(args))
            audit.check(
                f"b3.{tname}.reject_multi_no_repo",
                mcp_is_rejected(resp),
                f"resp={str(resp)[:120]}",
            )

        # 3) Explicit session lifecycle & memory lifecycle on valid git repo
        for action in ("open", "status", "save", "load", "reset"):
            resp = client.tool("zincos_session", {"action": action, "repo": str(repo_a), "sid": 1})
            audit.check(
                f"b3.session.{action}_ok",
                not mcp_is_rejected(resp),
                f"resp={str(resp)[:140]}",
            )

        for action, extra in (
            ("add", {"goal": "audit", "summary": "tested", "paths": ["src/main.rs"]}),
            ("recall", {"query": "audit"}),
            ("clear", {}),
        ):
            margs = {"action": action, "repo": str(repo_a), **extra}
            resp = client.tool("zincos_memory", margs)
            audit.check(
                f"b3.memory.{action}_ok",
                not mcp_is_rejected(resp),
                f"resp={str(resp)[:140]}",
            )

        # Reject bad repo on session open/status/reset/save/load and memory add/recall/clear
        for action in ("open", "status", "reset", "save", "load"):
            resp = client.tool("zincos_session", {"action": action, "repo": "/etc"})
            audit.check(f"b3.session.{action}_reject_etc", mcp_is_rejected(resp), str(resp)[:120])
        for action in ("add", "recall", "list", "clear"):
            margs: dict[str, Any] = {"action": action, "repo": "/etc"}
            if action == "add":
                margs.update({"goal": "x", "summary": "y"})
            elif action == "recall":
                margs["query"] = "x"
            resp = client.tool("zincos_memory", margs)
            audit.check(f"b3.memory.{action}_reject_etc", mcp_is_rejected(resp), str(resp)[:120])

        # 4) Reject traversal/secrets in path / paths / spec / specs / target
        bad_specs = ["../outside_secret.txt", ".env", "id.pem", "secret.key", ".git/HEAD"]
        for bp in bad_specs:
            r_sig = client.tool("zincos_sig", {"repo": str(repo_a), "path": bp})
            audit.check(f"b3.sig.reject[{bp}]", mcp_is_rejected(r_sig) and no_leak(mcp_text(r_sig), ""), str(r_sig)[:100])

            r_ext = client.tool("zincos_extract", {"repo": str(repo_a), "spec": f"{bp}:main"})
            audit.check(f"b3.extract.reject[{bp}]", mcp_is_rejected(r_ext) and no_leak(mcp_text(r_ext), ""), str(r_ext)[:100])

            r_exts = client.tool("zincos_extract", {"repo": str(repo_a), "specs": [f"{bp}:main"]})
            audit.check(f"b3.extract.specs_reject[{bp}]", mcp_is_rejected(r_exts) and no_leak(mcp_text(r_exts), ""), str(r_exts)[:100])

            r_grp = client.tool("zincos_grep", {"repo": str(repo_a), "pattern": ".*", "path": bp, "regex": True})
            audit.check(f"b3.grep.path_reject[{bp}]", mcp_is_rejected(r_grp) and no_leak(mcp_text(r_grp), ""), str(r_grp)[:100])

            r_grps = client.tool("zincos_grep", {"repo": str(repo_a), "pattern": ".*", "paths": [bp], "regex": True})
            audit.check(f"b3.grep.paths_reject[{bp}]", mcp_is_rejected(r_grps) and no_leak(mcp_text(r_grps), ""), str(r_grps)[:100])

            r_fnd = client.tool("zincos_find", {"repo": str(repo_a), "path": bp})
            audit.check(f"b3.find.path_reject[{bp}]", mcp_is_rejected(r_fnd) and no_leak(mcp_text(r_fnd), ""), str(r_fnd)[:100])

            r_fnds = client.tool("zincos_find", {"repo": str(repo_a), "paths": [bp]})
            audit.check(f"b3.find.paths_reject[{bp}]", mcp_is_rejected(r_fnds) and no_leak(mcp_text(r_fnds), ""), str(r_fnds)[:100])

            r_anc = client.tool("zincos_anchor", {"repo": str(repo_a), "target": f"{bp}:1"})
            audit.check(f"b3.anchor.reject[{bp}]", mcp_is_rejected(r_anc) and no_leak(mcp_text(r_anc), ""), str(r_anc)[:100])

            r_tmp = client.tool("zincos_temporal", {"repo": str(repo_a), "path": bp})
            audit.check(f"b3.temporal.reject[{bp}]", mcp_is_rejected(r_tmp) and no_leak(mcp_text(r_tmp), ""), str(r_tmp)[:100])

            for sem_tool in ("zincos_relations", "zincos_explain", "zincos_sem_impact"):
                r_sem = client.tool(sem_tool, {"repo": str(repo_a), "symbol": bp})
                audit.check(
                    f"b3.{sem_tool}.reject[{bp}]",
                    mcp_is_rejected(r_sem) and no_leak(mcp_text(r_sem), ""),
                    str(r_sem)[:100],
                )

        # 5) Non-git dir must NEVER create a fake .git/ directory
        for action in ("open", "status", "save", "load", "reset"):
            client.tool("zincos_session", {"action": action, "repo": str(nongit), "sid": 2})
        for action in ("add", "recall", "clear"):
            margs: dict[str, Any] = {"action": action, "repo": str(nongit)}
            if action == "add":
                margs.update({"goal": "ng", "summary": "ng"})
            elif action == "recall":
                margs["query"] = "ng"
            client.tool("zincos_memory", margs)
        client.tool("zincos_find", {"repo": str(nongit), "pattern": "hello.py"})
        client.tool("zincos_grep", {"repo": str(nongit), "pattern": "hello"})
        client.tool("zincos_brief", {"repo": str(nongit), "query": "hello"})
        audit.check("b3.nongit_never_creates_git", not (nongit / ".git").exists(), ".git created in nongit dir")
    finally:
        client.close()


def block_4_edge(audit: Audit, root: Path) -> None:
    print("\n=== BLOCK 4: Edge functional integrity ===")
    # 1) brief -i <ext_idx> and temporal -i <ext_idx> from unrelated CWD with decoy src/main.rs
    ext_repo = root / "ext_repo"
    init_git_repo(
        ext_repo,
        f"pub fn {EXT_SENTINEL}() -> i32 {{ 99 }}\nfn main() {{ {EXT_SENTINEL}(); }}\n",
        commit_msg="ext_init",
    )
    ext_idx = ext_repo / ".zincos.idx"
    rc, out, err, _ = run_cli(["b", ".", "-o", str(ext_idx)], ext_repo)
    audit.check("b4.ext_build_idx", rc == 0 and ext_idx.exists(), f"rc={rc} err={err}")

    decoy = root / "decoy_cwd"
    init_git_repo(decoy, f"pub fn {DECOY_SENTINEL}() -> i32 {{ 1 }}\n", commit_msg="decoy_init")

    rc, out, err, _ = run_cli(["brief", EXT_SENTINEL, "-i", str(ext_idx)], decoy)
    audit.check(
        "b4.brief_no_cross_repo_contam",
        rc == 0 and EXT_SENTINEL in out and DECOY_SENTINEL not in out,
        f"rc={rc} out={out[:160]!r}",
    )

    rc, out, err, _ = run_cli(["temporal", "src/main.rs", "-i", str(ext_idx)], decoy)
    audit.check(
        "b4.temporal_no_cross_repo_contam",
        rc == 0 and "ext_init" in out and "decoy_init" not in out and DECOY_SENTINEL not in out,
        f"rc={rc} out={out[:160]!r}",
    )

    # 2) g -C 1 on adjacent matching lines renders both with ':' (not '-')
    adj = root / "adj_repo"
    adj.mkdir(parents=True, exist_ok=True)
    (adj / "sample.txt").write_text("ctx0\nMATCH_ONE\nMATCH_TWO\nctx3\n", encoding="utf-8")
    rc, out, err, _ = run_cli(["g", "-C", "1", "MATCH_", "sample.txt"], adj)
    lines = [ln.strip() for ln in out.splitlines()]
    has_m1_colon = any(ln == "2:MATCH_ONE" for ln in lines)
    has_m2_colon = any(ln == "3:MATCH_TWO" for ln in lines)
    has_ctx0_dash = any(ln == "1-ctx0" for ln in lines)
    has_ctx3_dash = any(ln == "4-ctx3" for ln in lines)
    audit.check(
        "b4.grep_ctx_adjacent_colons",
        rc == 0 and has_m1_colon and has_m2_colon and has_ctx0_dash and has_ctx3_dash,
        f"rc={rc} out={out!r}",
    )

    # 3) g -E ReDoS test (a+)+b on 5000 chars completes < 100ms
    redos = root / "redos_dir"
    redos.mkdir(parents=True, exist_ok=True)
    (redos / "evil.txt").write_text("a" * 5000 + "\n", encoding="utf-8")
    rc, out, err, elapsed_ms = run_cli(["g", "-E", "(a+)+b", "evil.txt"], redos, timeout=2.0)
    audit.check(
        "b4.grep_redos_lt_100ms",
        rc in (0, 1) and elapsed_ms < 100.0,
        f"rc={rc} elapsed_ms={elapsed_ms:.1f}ms err={err[:80]!r}",
    )

    # 4) --help on all subcommands (including trace and log with closed/pipe stdin, timeout 2s)
    subcmds = [
        "b", "ctx", "sim", "brief", "loc", "q", "m", "sig", "anchor", "x",
        "trace", "log", "check", "mem", "f", "g", "d", "impact", "cf",
        "relations", "explain", "sem-impact",
        "temporal", "init", "serve", "mcp", "eval", "s", "gain",
    ]
    for sub in subcmds:
        for mode in ("devnull", "pipe"):
            rc, out, err, elapsed_ms = run_cli([sub, "--help"], root, timeout=2.0, stdin_mode=mode)
            ok = rc == 0 and (out.strip() != "" or err.strip() != "")
            audit.check(
                f"b4.help.{sub}[{mode}]",
                ok,
                f"rc={rc} elapsed_ms={elapsed_ms:.1f}ms err={err[:80]!r}",
            )


def main() -> int:
    t_start = time.perf_counter()
    if not Path(BIN).exists():
        print(f"ERROR: binary not found: {BIN}", file=sys.stderr)
        return 2

    audit = Audit()
    with tempfile.TemporaryDirectory(prefix="zincos_audit_") as tmp:
        root = Path(tmp)
        block_1_cli_git(audit, root)
        block_2_cli_nongit(audit, root)
        block_3_mcp(audit, root)
        block_4_edge(audit, root)

    elapsed_s = time.perf_counter() - t_start
    total = audit.passed + audit.failed
    print(f"\nSUMMARY: {audit.passed}/{total} passed, {audit.failed} failed, elapsed={elapsed_s:.2f}s")
    if audit.failed:
        print("FAILURES:")
        for f in audit.failures:
            print("  " + f)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
