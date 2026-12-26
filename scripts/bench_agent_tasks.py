#!/usr/bin/env python3
"""G7 Agent Task Economy Benchmark (T08).

Compares 3 fair, honest arms across the 9 frozen golden tasks:
  - Arm A (Fair Baseline): `rg` + bounded file slice reads (no .env, respects .gitignore).
  - Arm B (`zincos` CLI): `brief`/`loc` -> `sig` -> `x --lean` -> `g`.
  - Arm B-Stateful (`zincos mcp` + `zincos_session` + `DeltaEnvelope`):
      2-turn stateful sequence measuring Turn 2 follow-up delta wire-byte/token savings
      vs an equivalent stateless Turn 2 `zincos_brief`.

All 3 target repositories are accessed READ-ONLY. Temporary indexes are written to
`/tmp/t08_*.idx` and cleaned up in a `finally` block.
"""

from __future__ import annotations

import json
import os
import statistics
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

REPORT_PATH = Path(
    os.environ.get(
        "T08_REPORT_PATH",
        "/home/rodrigues/.gemini/antigravity-cli/brain/eac19411-a333-4966-b27a-b6c2c11c2d06/scratch/t08_agent_economy.md",
    )
)

REPOS: dict[str, Path] = {
    "ferrum": Path("/home/rodrigues/ferrum-media-center"),
    "stm32": Path("/home/rodrigues/stm32f411_bmp280"),
    "mth": Path("/home/rodrigues/Documentos/mytrustyhealth"),
}

TMP_INDEXES: dict[str, Path] = {
    "ferrum": Path("/tmp/t08_ferrum.idx"),
    "stm32": Path("/tmp/t08_stm32.idx"),
    "mth": Path("/tmp/t08_mth.idx"),
}


@dataclass
class StepResult:
    cmd: str
    stdout: str
    elapsed_ms: float
    rc: int = 0


@dataclass
class ArmResult:
    arm: str
    payload: str
    tool_calls: int
    latency_ms: float
    steps: list[dict[str, Any]] = field(default_factory=list)
    coverage_hits: list[str] = field(default_factory=list)
    coverage_misses: list[str] = field(default_factory=list)
    coverage_pct: float = 0.0
    utf8_bytes: int = 0
    words: int = 0
    tokens: int = 0


@dataclass
class StatefulResult:
    turn1_bytes: int
    turn1_tokens: int
    turn1_ms: float
    turn2_stateless_bytes: int
    turn2_stateless_tokens: int
    turn2_stateless_ms: float
    turn2_delta_bytes: int
    turn2_delta_tokens: int
    turn2_delta_ms: float
    turn2_delta_mode: str
    turn2_savings_bytes_pct: float
    turn2_savings_tokens_pct: float
    turn2_same_delta_bytes: int
    turn2_same_delta_tokens: int
    turn2_same_savings_bytes_pct: float
    unchanged_count_same: int
    tool_calls: int
    total_ms: float


# ---------------------------------------------------------------------------
# Tokenization (exact tiktoken cl100k_base preferred; honest fallback)
# ---------------------------------------------------------------------------
def tokenize_batch(texts: list[str]) -> tuple[str, list[int]]:
    try:
        import tiktoken  # type: ignore

        enc = tiktoken.get_encoding("cl100k_base")
        return "tiktoken:cl100k_base", [len(enc.encode(t, disallowed_special=())) for t in texts]
    except Exception:
        pass

    # Try cached uv offline tiktoken (keeps `python3 bench_agent_tasks.py` exact)
    helper = (
        "import json, sys, tiktoken\n"
        "enc = tiktoken.get_encoding('cl100k_base')\n"
        "data = json.load(sys.stdin)\n"
        "json.dump([len(enc.encode(t, disallowed_special=())) for t in data], sys.stdout)\n"
    )
    try:
        proc = subprocess.run(
            ["uv", "run", "--offline", "--with", "tiktoken", "python3", "-c", helper],
            input=json.dumps(texts),
            text=True,
            capture_output=True,
            timeout=30,
        )
        if proc.returncode == 0:
            counts = json.loads(proc.stdout)
            if isinstance(counts, list) and len(counts) == len(texts):
                return "tiktoken:cl100k_base", [int(c) for c in counts]
    except Exception:
        pass

    return "approx_bytes_div_4", [max(1, (len(t.encode("utf-8")) + 3) // 4) if t else 0 for t in texts]


# ---------------------------------------------------------------------------
# Read-only helpers
# ---------------------------------------------------------------------------
def run_cmd(cmd: list[str], cwd: Path, timeout: int = 30) -> StepResult:
    t0 = time.perf_counter()
    proc = subprocess.run(cmd, cwd=cwd, text=True, capture_output=True, timeout=timeout)
    dt = (time.perf_counter() - t0) * 1000.0
    out = proc.stdout if proc.stdout else proc.stderr
    return StepResult(cmd=" ".join(cmd), stdout=out, elapsed_ms=dt, rc=proc.returncode)


def read_slice(repo: Path, rel_path: str, start_line: int, end_line: int) -> StepResult:
    if Path(rel_path).name == ".env":
        raise RuntimeError(f"Refusing to read secret file: {rel_path}")
    full = repo / rel_path
    t0 = time.perf_counter()
    lines = full.read_text(encoding="utf-8", errors="replace").splitlines()
    s = max(1, start_line)
    e = min(len(lines), end_line)
    chunk = [f"{i}|{lines[i - 1]}" for i in range(s, e + 1)]
    header = f"{rel_path}#{s}-{e}\n"
    dt = (time.perf_counter() - t0) * 1000.0
    return StepResult(cmd=f"read_slice({rel_path}:{s}-{e})", stdout=header + "\n".join(chunk), elapsed_ms=dt)


def rg_cmd(pattern: str, paths: list[str] | None = None, files_only: bool = False, max_lines: int = 60) -> list[str]:
    cmd = ["rg", "--no-heading", "--color=never", "--glob=!.env", "--glob=!.git"]
    if files_only:
        cmd.append("-l")
    else:
        cmd.extend(["-n", "--max-count=8"])
    cmd.append(pattern)
    if paths:
        cmd.extend(paths)
    return cmd


def cap_lines(step: StepResult, max_lines: int) -> StepResult:
    lines = step.stdout.splitlines()
    if len(lines) > max_lines:
        step.stdout = "\n".join(lines[:max_lines]) + f"\n...[truncated {len(lines) - max_lines}L]"
    return step


def check_coverage(payload: str, required: list[str]) -> tuple[list[str], list[str], float]:
    hits = [tok for tok in required if tok in payload]
    misses = [tok for tok in required if tok not in payload]
    pct = 100.0 * len(hits) / len(required) if required else 100.0
    return hits, misses, round(pct, 1)


# ---------------------------------------------------------------------------
# Persistent MCP client for Arm B-Stateful
# ---------------------------------------------------------------------------
class ZincosMcpClient:
    def __init__(self, idx_path: Path, repo_root: Path):
        self.repo_root = str(repo_root)
        self.proc = subprocess.Popen(
            ["zincos", "mcp", "-i", str(idx_path)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            bufsize=1,
        )
        self._id = 0
        self.sid: int | None = None
        self._rpc(
            "initialize",
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "t08-bench", "version": "1.0"},
            },
        )
        assert self.proc.stdin is not None
        self.proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        self.proc.stdin.flush()

    def _rpc(self, method: str, params: dict[str, Any] | None = None) -> tuple[dict[str, Any], float]:
        assert self.proc.stdin is not None and self.proc.stdout is not None
        self._id += 1
        msg: dict[str, Any] = {"jsonrpc": "2.0", "id": self._id, "method": method}
        if params is not None:
            msg["params"] = params
        t0 = time.perf_counter()
        self.proc.stdin.write(json.dumps(msg) + "\n")
        self.proc.stdin.flush()
        line = self.proc.stdout.readline()
        dt = (time.perf_counter() - t0) * 1000.0
        if not line:
            raise RuntimeError("zincos mcp EOF")
        return json.loads(line), dt

    def open_session(self) -> int:
        res, _ = self._rpc(
            "tools/call",
            {"name": "zincos_session", "arguments": {"action": "open", "repo": self.repo_root}},
        )
        txt = res["result"]["content"][0]["text"]
        for tok in txt.split():
            if tok.startswith("sid="):
                self.sid = int(tok.split("=", 1)[1])
                return self.sid
        raise RuntimeError(f"Could not parse sid from: {txt!r}")

    def call_brief(self, **kwargs: Any) -> tuple[str, float]:
        args: dict[str, Any] = {"repo": self.repo_root}
        args.update(kwargs)
        res, dt = self._rpc("tools/call", {"name": "zincos_brief", "arguments": args})
        txt = res["result"]["content"][0]["text"]
        return txt, dt

    def close(self) -> None:
        if self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                self.proc.kill()


# ---------------------------------------------------------------------------
# 9 Frozen Golden Tasks (T05 §4)
# ---------------------------------------------------------------------------
def build_tasks() -> list[dict[str, Any]]:
    return [
        # ---- FERRUM MEDIA CENTER ----
        {
            "id": "Ferrum-1",
            "repo": "ferrum",
            "category": "Localization",
            "description": "Locate player video recovery & audio track selection",
            "evidence": [
                "app/src/actions.rs",
                "crates/player-engine/src/lib.rs",
                "crates/app-core/src/player.rs",
                "recover_video",
                "set_audio_track",
            ],
            "arm_a": lambda r: [
                cap_lines(run_cmd(rg_cmd("recover_video|set_audio_track"), r), 50),
                read_slice(r, "crates/player-engine/src/lib.rs", 905, 935),
                read_slice(r, "crates/player-engine/src/lib.rs", 1070, 1085),
                read_slice(r, "crates/app-core/src/player.rs", 1, 35),
            ],
            "arm_b": lambda r, idx: [
                run_cmd(["zincos", "brief", "player video recovery audio track selection", "-i", str(idx), "-n", "3", "-b", "800"], r),
            ],
            "stateful": {
                "turn1_query": "player video recovery audio track selection",
                "turn2_query": "player video recovery audio cycle_track MpvPlayer",
                "budget": 900,
            },
        },
        {
            "id": "Ferrum-2",
            "repo": "ferrum",
            "category": "Interface/Caller",
            "description": "Trace MpvPlayer::new definition and callers across crates",
            "evidence": [
                "crates/player-engine/src/lib.rs",
                "MpvPlayer::new",
                "pub fn new()",
                "app/src/main.rs",
            ],
            "arm_a": lambda r: [
                # Symmetric search: both Arm A and Arm B query `MpvPlayer::new` (no artificial broadening).
                cap_lines(run_cmd(rg_cmd(r"MpvPlayer::new"), r), 60),
                read_slice(r, "crates/player-engine/src/lib.rs", 75, 106),
            ],
            "arm_b": lambda r, idx: [
                run_cmd(["zincos", "x", "crates/player-engine/src/lib.rs:MpvPlayer::new", "--lean", "-i", str(idx)], r),
                run_cmd(["zincos", "g", "-n", "MpvPlayer::new", "crates", "app"], r),
            ],
            "stateful": {
                "turn1_query": "MpvPlayer new PlayerEngine initialization",
                "turn2_query": "MpvPlayer new wait_until_ready shutdown embedded",
                "budget": 800,
            },
        },
        {
            "id": "Ferrum-3",
            "repo": "ferrum",
            "category": "Symbol+UI",
            "description": "Inspect AppWindow/HistoryRow in app.slint and Drop impls in player-engine",
            "evidence": [
                "HistoryRow",
                "AppWindow",
                "StartGuard",
                "fn drop(&mut self)",
                "app/ui/app.slint",
                "crates/player-engine/src/lib.rs",
            ],
            "arm_a": lambda r: [
                cap_lines(run_cmd(rg_cmd(r"export struct HistoryRow|export component AppWindow", ["app/ui"]), r), 25),
                cap_lines(run_cmd(rg_cmd(r"impl Drop for|fn drop\(&mut self\)", ["crates/player-engine"]), r), 25),
                read_slice(r, "app/ui/app.slint", 40, 50),
                read_slice(r, "crates/player-engine/src/lib.rs", 44, 52),
                read_slice(r, "crates/player-engine/src/lib.rs", 1094, 1110),
            ],
            "arm_b": lambda r, idx: [
                run_cmd(["zincos", "g", "-n", "component AppWindow|struct HistoryRow", "app/ui/app.slint"], r),
                run_cmd(["zincos", "x", "app/ui/app.slint:HistoryRow", "--lean", "-i", str(idx)], r),
                run_cmd(["zincos", "x", "crates/player-engine/src/lib.rs:StartGuard::drop@45", "--lean", "-i", str(idx)], r),
                run_cmd(["zincos", "x", "crates/player-engine/src/lib.rs:MpvPlayer::drop@1095", "--lean", "-i", str(idx)], r),
            ],
            "stateful": {
                "turn1_query": "AppWindow HistoryRow slint UI",
                "turn2_query": "AppWindow HistoryRow StartGuard MpvPlayer drop",
                "budget": 800,
            },
        },
        # ---- STM32F411 BMP280 ----
        {
            "id": "STM32-1",
            "repo": "stm32",
            "category": "Localization",
            "description": "Locate BMP280 temperature calibration and register read path",
            "evidence": [
                "Core/Inc/bmp280.h",
                "Core/Src/bmp280.c",
                "bmp280_calib_t",
                "bmp280_read_raw",
                "bmp280_read_data",
            ],
            "arm_a": lambda r: [
                cap_lines(run_cmd(rg_cmd(r"bmp280_calib_t|bmp280_read_raw|bmp280_read_data", ["Core"]), r), 50),
                read_slice(r, "Core/Inc/bmp280.h", 110, 128),
                read_slice(r, "Core/Src/bmp280.c", 148, 195),
            ],
            "arm_b": lambda r, idx: [
                run_cmd(["zincos", "brief", "bmp280 temperature calibration register read", "-i", str(idx), "-n", "3", "-b", "800"], r),
            ],
            "stateful": {
                "turn1_query": "bmp280 temperature calibration register read",
                "turn2_query": "bmp280 temperature calibration compensate_T read_data",
                "budget": 800,
            },
        },
        {
            "id": "STM32-2",
            "repo": "stm32",
            "category": "Interface/Caller",
            "description": "Trace HAL_SPI_Transmit usage in BMP280 driver without HAL noise",
            "evidence": [
                "Core/Src/bmp280.c",
                "HAL_SPI_Transmit",
                "420",
                "449",
                "453",
            ],
            "arm_a": lambda r: [
                # Symmetric discovery: both arms scope to `Core` to list matching files, then inspect bmp280.c.
                cap_lines(run_cmd(rg_cmd("HAL_SPI_Transmit", ["Core"], files_only=True), r), 50),
                run_cmd(rg_cmd("HAL_SPI_Transmit", ["Core/Src/bmp280.c"]), r),
            ],
            "arm_b": lambda r, idx: [
                run_cmd(["zincos", "g", "-l", "HAL_SPI_Transmit", "Core"], r),
                run_cmd(["zincos", "g", "-n", "HAL_SPI_Transmit", "Core/Src/bmp280.c"], r),
            ],
            "stateful": {
                "turn1_query": "HAL_SPI_Transmit bmp280 spi write read",
                "turn2_query": "HAL_SPI_Transmit bmp280_spi_write bmp280_init_default_spi",
                "budget": 700,
            },
        },
        {
            "id": "STM32-3",
            "repo": "stm32",
            "category": "Symbol+Struct",
            "description": "Inspect bmp280_calib_t layout and bmp280_init declaration+impl",
            "evidence": [
                "bmp280_calib_t",
                "dig_T1",
                "dig_P9",
                "bmp280_init",
                "BMP280_REG_CHIP_ID",
            ],
            "arm_a": lambda r: [
                read_slice(r, "Core/Inc/bmp280.h", 112, 126),
                read_slice(r, "Core/Inc/bmp280.h", 189, 196),
                read_slice(r, "Core/Src/bmp280.c", 81, 147),
            ],
            "arm_b": lambda r, idx: [
                run_cmd(["zincos", "x", "Core/Inc/bmp280.h:bmp280_calib_t", "--lean", "-i", str(idx)], r),
                run_cmd(["zincos", "x", "Core/Inc/bmp280.h:bmp280_init", "--lean", "-i", str(idx)], r),
                run_cmd(["zincos", "x", "Core/Src/bmp280.c:bmp280_init", "--lean", "-i", str(idx)], r),
            ],
            "stateful": {
                "turn1_query": "bmp280_calib_t struct layout dig_T1",
                "turn2_query": "bmp280_calib_t bmp280_init chip id reset",
                "budget": 800,
            },
        },
        # ---- MYTRUSTYHEALTH ----
        {
            "id": "MTH-1",
            "repo": "mth",
            "category": "Localization",
            "description": "Locate clinical safety gate service and verdict models",
            "evidence": [
                "marketplace/src/domain/services/safety_gate_service.py",
                "packages/clinical-contracts/src/clinical_contracts/clinical/verdict.py",
                "ClinicalSafetyGateService",
                "ClinicalVerdict",
            ],
            "arm_a": lambda r: [
                cap_lines(run_cmd(rg_cmd(r"class ClinicalSafetyGateService|class ClinicalVerdict", ["marketplace", "packages", "runtime"]), r), 40),
                read_slice(r, "packages/clinical-contracts/src/clinical_contracts/clinical/verdict.py", 1, 50),
                read_slice(r, "marketplace/src/domain/services/safety_gate_service.py", 18, 56),
            ],
            "arm_b": lambda r, idx: [
                run_cmd(["zincos", "brief", "clinical safety gate service verdict", "-i", str(idx), "-n", "3", "-b", "800"], r),
            ],
            "stateful": {
                "turn1_query": "clinical safety gate service verdict",
                "turn2_query": "clinical safety gate service ClinicalVerdict allergen_synonyms",
                "budget": 900,
            },
        },
        {
            "id": "MTH-2",
            "repo": "mth",
            "category": "Interface/Caller",
            "description": "Trace set_db_allergen_synonyms definition and container/test callers",
            "evidence": [
                "marketplace/src/domain/services/safety_gate_service.py",
                "marketplace/src/infrastructure/container.py",
                "set_db_allergen_synonyms",
                "190",
            ],
            "arm_a": lambda r: [
                cap_lines(run_cmd(rg_cmd("set_db_allergen_synonyms", ["marketplace", "packages", "runtime", "tests"]), r), 40),
                read_slice(r, "marketplace/src/domain/services/safety_gate_service.py", 42, 58),
                read_slice(r, "marketplace/src/infrastructure/container.py", 185, 200),
            ],
            "arm_b": lambda r, idx: [
                run_cmd(["zincos", "g", "-n", "set_db_allergen_synonyms", "marketplace", "packages", "runtime", "tests"], r),
                run_cmd(["zincos", "x", "marketplace/src/domain/services/safety_gate_service.py:set_db_allergen_synonyms", "--lean", "-i", str(idx)], r),
            ],
            "stateful": {
                "turn1_query": "set_db_allergen_synonyms container safety_service",
                "turn2_query": "set_db_allergen_synonyms allergen_synonyms strict",
                "budget": 700,
            },
        },
        {
            "id": "MTH-3",
            "repo": "mth",
            "category": "Symbol+TS/Py",
            "description": "Inspect @property/@setter allergen_synonyms and TS union ResultadoDeApagar",
            "evidence": [
                "allergen_synonyms",
                "@property",
                "@allergen_synonyms.setter",
                "ResultadoDeApagar",
                "apagado",
            ],
            "arm_a": lambda r: [
                read_slice(r, "marketplace/src/domain/services/safety_gate_service.py", 32, 43),
                read_slice(r, "mobile/src/perfil.ts", 132, 140),
            ],
            "arm_b": lambda r, idx: [
                run_cmd(["zincos", "x", "marketplace/src/domain/services/safety_gate_service.py:allergen_synonyms@33", "--lean", "-i", str(idx)], r),
                run_cmd(["zincos", "x", "marketplace/src/domain/services/safety_gate_service.py:allergen_synonyms@37", "--lean", "-i", str(idx)], r),
                run_cmd(["zincos", "x", "mobile/src/perfil.ts:ResultadoDeApagar", "--lean", "-i", str(idx)], r),
            ],
            "stateful": {
                "turn1_query": "allergen_synonyms property setter safety_gate_service",
                "turn2_query": "allergen_synonyms ResultadoDeApagar perfil",
                "budget": 700,
            },
        },
    ]


# ---------------------------------------------------------------------------
# Runner
# ---------------------------------------------------------------------------
def build_indexes() -> dict[str, float]:
    times: dict[str, float] = {}
    for key, repo in REPOS.items():
        idx = TMP_INDEXES[key]
        if idx.exists():
            idx.unlink()
        step = run_cmd(["zincos", "b", str(repo), "-o", str(idx)], repo, timeout=60)
        if step.rc != 0:
            raise RuntimeError(f"Failed to index {key}: {step.stdout}")
        times[key] = round(step.elapsed_ms, 1)
    return times


def cleanup_tmp() -> None:
    for p in Path("/tmp").glob("t08_*"):
        try:
            p.unlink()
        except OSError:
            pass


def main() -> int:
    try:
        idx_times = build_indexes()
        tasks = build_tasks()

        # Open one persistent MCP client per repo for Arm B-Stateful
        mcp_clients: dict[str, ZincosMcpClient] = {}
        for key, repo in REPOS.items():
            client = ZincosMcpClient(TMP_INDEXES[key], repo)
            client.open_session()
            mcp_clients[key] = client

        raw_records: list[dict[str, Any]] = []
        texts_to_tokenize: list[str] = []

        try:
            for t in tasks:
                repo_key = t["repo"]
                repo = REPOS[repo_key]
                idx = TMP_INDEXES[repo_key]
                ev = t["evidence"]

                # --- Arm A ---
                steps_a = t["arm_a"](repo)
                payload_a = "\n\n".join(s.stdout for s in steps_a)
                hits_a, miss_a, pct_a = check_coverage(payload_a, ev)
                arm_a = ArmResult(
                    arm="A_rg",
                    payload=payload_a,
                    tool_calls=len(steps_a),
                    latency_ms=round(sum(s.elapsed_ms for s in steps_a), 2),
                    steps=[{"cmd": s.cmd, "ms": round(s.elapsed_ms, 2), "bytes": len(s.stdout.encode("utf-8"))} for s in steps_a],
                    coverage_hits=hits_a,
                    coverage_misses=miss_a,
                    coverage_pct=pct_a,
                    utf8_bytes=len(payload_a.encode("utf-8")),
                    words=len(payload_a.split()),
                )

                # --- Arm B (zincos CLI) ---
                steps_b = t["arm_b"](repo, idx)
                payload_b = "\n\n".join(s.stdout for s in steps_b)
                hits_b, miss_b, pct_b = check_coverage(payload_b, ev)
                arm_b = ArmResult(
                    arm="B_zincos",
                    payload=payload_b,
                    tool_calls=len(steps_b),
                    latency_ms=round(sum(s.elapsed_ms for s in steps_b), 2),
                    steps=[{"cmd": s.cmd, "ms": round(s.elapsed_ms, 2), "bytes": len(s.stdout.encode("utf-8"))} for s in steps_b],
                    coverage_hits=hits_b,
                    coverage_misses=miss_b,
                    coverage_pct=pct_b,
                    utf8_bytes=len(payload_b.encode("utf-8")),
                    words=len(payload_b.split()),
                )

                # --- Arm B-Stateful (zincos mcp + DeltaEnvelope) ---
                client = mcp_clients[repo_key]
                sf_cfg = t["stateful"]
                # Open fresh session per task so Turn 1 is truly cold for that task
                sid = client.open_session()

                t1_txt, t1_ms = client.call_brief(
                    query=sf_cfg["turn1_query"],
                    sid=sid,
                    budget=sf_cfg["budget"],
                    envelope=True,
                    mode="full",
                )
                env1 = json.loads(t1_txt)
                seq1 = int(env1["sequence"])

                # Exact same-query delta (demonstrates pure cache/ack dedup)
                t2_same_txt, _ = client.call_brief(
                    query=sf_cfg["turn1_query"],
                    sid=sid,
                    ack_seq=seq1,
                    budget=sf_cfg["budget"],
                    envelope=True,
                    mode="delta",
                )
                env2_same = json.loads(t2_same_txt)
                seq2 = int(env2_same["sequence"])
                unchanged_same = int(env2_same.get("unchanged_count", 0))

                # Follow-up related query in delta mode
                t2_delta_txt, t2_delta_ms = client.call_brief(
                    query=sf_cfg["turn2_query"],
                    sid=sid,
                    ack_seq=seq2,
                    budget=sf_cfg["budget"],
                    envelope=True,
                    mode="delta",
                )
                env2_delta = json.loads(t2_delta_txt)
                t2_mode = str(env2_delta.get("mode", "unknown"))

                # Apples-to-apples stateless Turn 2 (no envelope, full payload)
                t2_stateless_txt, t2_stateless_ms = client.call_brief(
                    query=sf_cfg["turn2_query"],
                    sid=sid,
                    budget=sf_cfg["budget"],
                    envelope=False,
                    mode="full",
                )

                # Queue texts for exact tokenization
                base_idx = len(texts_to_tokenize)
                texts_to_tokenize.extend([payload_a, payload_b, t1_txt, t2_stateless_txt, t2_delta_txt, t2_same_txt])

                raw_records.append(
                    {
                        "id": t["id"],
                        "repo": repo_key,
                        "category": t["category"],
                        "description": t["description"],
                        "arm_a": arm_a,
                        "arm_b": arm_b,
                        "sf_raw": {
                            "t1_txt": t1_txt,
                            "t1_ms": t1_ms,
                            "t2_stateless_txt": t2_stateless_txt,
                            "t2_stateless_ms": t2_stateless_ms,
                            "t2_delta_txt": t2_delta_txt,
                            "t2_delta_ms": t2_delta_ms,
                            "t2_mode": t2_mode,
                            "t2_same_txt": t2_same_txt,
                            "unchanged_same": unchanged_same,
                        },
                        "tok_offset": base_idx,
                    }
                )
        finally:
            for c in mcp_clients.values():
                c.close()

        tokenizer_name, token_counts = tokenize_batch(texts_to_tokenize)

        tasks_out: list[dict[str, Any]] = []
        for rec in raw_records:
            off = rec["tok_offset"]
            arm_a: ArmResult = rec["arm_a"]
            arm_b: ArmResult = rec["arm_b"]
            sf = rec["sf_raw"]

            arm_a.tokens = token_counts[off + 0]
            arm_b.tokens = token_counts[off + 1]
            t1_tok = token_counts[off + 2]
            t2s_tok = token_counts[off + 3]
            t2d_tok = token_counts[off + 4]
            t2same_tok = token_counts[off + 5]

            t1_b = len(sf["t1_txt"].encode("utf-8"))
            t2s_b = len(sf["t2_stateless_txt"].encode("utf-8"))
            t2d_b = len(sf["t2_delta_txt"].encode("utf-8"))
            t2same_b = len(sf["t2_same_txt"].encode("utf-8"))

            sf_res = StatefulResult(
                turn1_bytes=t1_b,
                turn1_tokens=t1_tok,
                turn1_ms=round(sf["t1_ms"], 2),
                turn2_stateless_bytes=t2s_b,
                turn2_stateless_tokens=t2s_tok,
                turn2_stateless_ms=round(sf["t2_stateless_ms"], 2),
                turn2_delta_bytes=t2d_b,
                turn2_delta_tokens=t2d_tok,
                turn2_delta_ms=round(sf["t2_delta_ms"], 2),
                turn2_delta_mode=sf["t2_mode"],
                turn2_savings_bytes_pct=round(100.0 * (1.0 - (t2d_b / t2s_b)), 1) if t2s_b else 0.0,
                turn2_savings_tokens_pct=round(100.0 * (1.0 - (t2d_tok / t2s_tok)), 1) if t2s_tok else 0.0,
                turn2_same_delta_bytes=t2same_b,
                turn2_same_delta_tokens=t2same_tok,
                turn2_same_savings_bytes_pct=round(100.0 * (1.0 - (t2same_b / t1_b)), 1) if t1_b else 0.0,
                unchanged_count_same=sf["unchanged_same"],
                tool_calls=2,
                total_ms=round(sf["t1_ms"] + sf["t2_delta_ms"], 2),
            )

            tok_savings_pct = round(100.0 * (1.0 - (arm_b.tokens / arm_a.tokens)), 1) if arm_a.tokens else 0.0
            byte_savings_pct = round(100.0 * (1.0 - (arm_b.utf8_bytes / arm_a.utf8_bytes)), 1) if arm_a.utf8_bytes else 0.0

            tasks_out.append(
                {
                    "id": rec["id"],
                    "repo": rec["repo"],
                    "category": rec["category"],
                    "description": rec["description"],
                    "arm_a": {
                        "tokens": arm_a.tokens,
                        "bytes": arm_a.utf8_bytes,
                        "words": arm_a.words,
                        "tool_calls": arm_a.tool_calls,
                        "latency_ms": arm_a.latency_ms,
                        "coverage_pct": arm_a.coverage_pct,
                        "coverage_misses": arm_a.coverage_misses,
                    },
                    "arm_b": {
                        "tokens": arm_b.tokens,
                        "bytes": arm_b.utf8_bytes,
                        "words": arm_b.words,
                        "tool_calls": arm_b.tool_calls,
                        "latency_ms": arm_b.latency_ms,
                        "coverage_pct": arm_b.coverage_pct,
                        "coverage_misses": arm_b.coverage_misses,
                    },
                    "b_vs_a_token_savings_pct": tok_savings_pct,
                    "b_vs_a_byte_savings_pct": byte_savings_pct,
                    "arm_b_stateful": sf_res.__dict__,
                }
            )

        # Aggregates
        a_toks = [x["arm_a"]["tokens"] for x in tasks_out]
        b_toks = [x["arm_b"]["tokens"] for x in tasks_out]
        a_bytes = [x["arm_a"]["bytes"] for x in tasks_out]
        b_bytes = [x["arm_b"]["bytes"] for x in tasks_out]
        a_calls = [x["arm_a"]["tool_calls"] for x in tasks_out]
        b_calls = [x["arm_b"]["tool_calls"] for x in tasks_out]
        a_ms = [x["arm_a"]["latency_ms"] for x in tasks_out]
        b_ms = [x["arm_b"]["latency_ms"] for x in tasks_out]
        a_cov = [x["arm_a"]["coverage_pct"] for x in tasks_out]
        b_cov = [x["arm_b"]["coverage_pct"] for x in tasks_out]
        t2_s_bytes = [x["arm_b_stateful"]["turn2_stateless_bytes"] for x in tasks_out]
        t2_d_bytes = [x["arm_b_stateful"]["turn2_delta_bytes"] for x in tasks_out]
        t2_s_toks = [x["arm_b_stateful"]["turn2_stateless_tokens"] for x in tasks_out]
        t2_d_toks = [x["arm_b_stateful"]["turn2_delta_tokens"] for x in tasks_out]
        t2_same_sav = [x["arm_b_stateful"]["turn2_same_savings_bytes_pct"] for x in tasks_out]

        summary = {
            "tokenizer": tokenizer_name,
            "index_build_ms": idx_times,
            "tasks_count": len(tasks_out),
            "totals": {
                "arm_a_tokens": sum(a_toks),
                "arm_b_tokens": sum(b_toks),
                "arm_b_vs_a_token_savings_pct": round(100.0 * (1.0 - sum(b_toks) / sum(a_toks)), 1),
                "arm_a_bytes": sum(a_bytes),
                "arm_b_bytes": sum(b_bytes),
                "arm_b_vs_a_byte_savings_pct": round(100.0 * (1.0 - sum(b_bytes) / sum(a_bytes)), 1),
                "arm_a_calls": sum(a_calls),
                "arm_b_calls": sum(b_calls),
                "arm_a_ms": round(sum(a_ms), 2),
                "arm_b_ms": round(sum(b_ms), 2),
                "stateful_t2_stateless_bytes": sum(t2_s_bytes),
                "stateful_t2_delta_bytes": sum(t2_d_bytes),
                "stateful_t2_delta_savings_bytes_pct": round(100.0 * (1.0 - sum(t2_d_bytes) / sum(t2_s_bytes)), 1),
                "stateful_t2_stateless_tokens": sum(t2_s_toks),
                "stateful_t2_delta_tokens": sum(t2_d_toks),
                "stateful_t2_delta_savings_tokens_pct": round(100.0 * (1.0 - sum(t2_d_toks) / sum(t2_s_toks)), 1),
            },
            "medians": {
                "arm_a_tokens": statistics.median(a_toks),
                "arm_b_tokens": statistics.median(b_toks),
                "arm_a_bytes": statistics.median(a_bytes),
                "arm_b_bytes": statistics.median(b_bytes),
                "arm_a_calls": statistics.median(a_calls),
                "arm_b_calls": statistics.median(b_calls),
                "arm_a_ms": round(statistics.median(a_ms), 2),
                "arm_b_ms": round(statistics.median(b_ms), 2),
                "arm_a_coverage_pct": round(statistics.median(a_cov), 1),
                "arm_b_coverage_pct": round(statistics.median(b_cov), 1),
                "stateful_t2_delta_savings_bytes_pct": round(
                    statistics.median([x["arm_b_stateful"]["turn2_savings_bytes_pct"] for x in tasks_out]), 1
                ),
                "stateful_t2_same_savings_bytes_pct": round(statistics.median(t2_same_sav), 1),
            },
            "coverage_gate_pass": all(b >= a for a, b in zip(a_cov, b_cov)),
            "mean_coverage": {
                "arm_a_pct": round(statistics.mean(a_cov), 1),
                "arm_b_pct": round(statistics.mean(b_cov), 1),
            },
        }

        # Render Markdown report
        md: list[str] = [
            "# T08 — G7 Agent Task Economy Benchmark Report",
            "",
            f"- **Date:** 2026-12-26",
            f"- **Tokenizer:** `{tokenizer_name}`",
            f"- **Temp Index Build (ms):** `{json.dumps(idx_times)}`",
            f"- **Coverage Gate (Arm B >= Arm A on all 9 tasks):** `{'PASS' if summary['coverage_gate_pass'] else 'FAIL'}`",
            "",
            "## 1. Aggregate Economy (9 Frozen Golden Tasks)",
            "",
            "| Metric | Arm A (`rg` + slice) | Arm B (`zincos` CLI) | Δ (B vs A) |",
            "|---|---:|---:|---:|",
            f"| Total Tokens | {summary['totals']['arm_a_tokens']} | {summary['totals']['arm_b_tokens']} | **{summary['totals']['arm_b_vs_a_token_savings_pct']:+.1f}% saved** |",
            f"| Median Tokens | {summary['medians']['arm_a_tokens']:.0f} | {summary['medians']['arm_b_tokens']:.0f} | — |",
            f"| Total Bytes (UTF-8) | {summary['totals']['arm_a_bytes']} | {summary['totals']['arm_b_bytes']} | **{summary['totals']['arm_b_vs_a_byte_savings_pct']:+.1f}% saved** |",
            f"| Total Tool Calls | {summary['totals']['arm_a_calls']} | {summary['totals']['arm_b_calls']} | {summary['totals']['arm_b_calls'] - summary['totals']['arm_a_calls']:+d} |",
            f"| Total Wall-Clock (ms) | {summary['totals']['arm_a_ms']:.1f} | {summary['totals']['arm_b_ms']:.1f} | {summary['totals']['arm_b_ms'] - summary['totals']['arm_a_ms']:+.1f} ms |",
            f"| Mean Evidence Coverage | {summary['mean_coverage']['arm_a_pct']:.1f}% | {summary['mean_coverage']['arm_b_pct']:.1f}% | {summary['mean_coverage']['arm_b_pct'] - summary['mean_coverage']['arm_a_pct']:+.1f} pp |",
            "",
            "### Arm B-Stateful (`zincos mcp` + `zincos_session` + `DeltaEnvelope`)",
            "",
            f"- **Follow-up Turn 2 (related query):** {summary['totals']['stateful_t2_delta_bytes']} B delta vs {summary['totals']['stateful_t2_stateless_bytes']} B stateless (**{summary['totals']['stateful_t2_delta_savings_bytes_pct']:+.1f}% wire-byte saved**, **{summary['totals']['stateful_t2_delta_savings_tokens_pct']:+.1f}% tokens saved**; median **{summary['medians']['stateful_t2_delta_savings_bytes_pct']:+.1f}%**).",
            f"- **Exact Re-query Turn 2 (`ack_seq` dedup):** median **{summary['medians']['stateful_t2_same_savings_bytes_pct']:+.1f}% wire-byte saved**.",
            "",
            "## 2. Per-Task Results (Arm A vs Arm B)",
            "",
            "| Task | Category | A tok | B tok | Tok Saved | A calls | B calls | A ms | B ms | A cov | B cov |",
            "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
        ]
        for x in tasks_out:
            a, b = x["arm_a"], x["arm_b"]
            md.append(
                f"| {x['id']} | {x['category']} | {a['tokens']} | {b['tokens']} | {x['b_vs_a_token_savings_pct']:+.1f}% "
                f"| {a['tool_calls']} | {b['tool_calls']} | {a['latency_ms']:.1f} | {b['latency_ms']:.1f} "
                f"| {a['coverage_pct']:.0f}% | {b['coverage_pct']:.0f}% |"
            )

        md.extend(
            [
                "",
                "## 3. Per-Task Results (Arm B-Stateful Turn 2 Delta)",
                "",
                "| Task | Mode | T1 (B) | T2 Stateless (B) | T2 Delta (B) | Follow-up Saved (B) | Follow-up Saved (tok) | Same-Query Saved (B) | T1+T2 ms |",
                "|---|---|---:|---:|---:|---:|---:|---:|---:|",
            ]
        )
        for x in tasks_out:
            s = x["arm_b_stateful"]
            md.append(
                f"| {x['id']} | `{s['turn2_delta_mode']}` | {s['turn1_bytes']} | {s['turn2_stateless_bytes']} "
                f"| {s['turn2_delta_bytes']} | {s['turn2_savings_bytes_pct']:+.1f}% | {s['turn2_savings_tokens_pct']:+.1f}% "
                f"| {s['turn2_same_savings_bytes_pct']:+.1f}% | {s['total_ms']:.1f} |"
            )

        md.extend(
            [
                "",
                "## 4. Machine-Readable JSON",
                "",
                "```json",
                json.dumps({"summary": summary, "tasks": tasks_out}, indent=2),
                "```",
                "",
            ]
        )

        REPORT_PATH.parent.mkdir(parents=True, exist_ok=True)
        REPORT_PATH.write_text("\n".join(md), encoding="utf-8")

        # Concise stdout summary
        print(f"TOKENIZER={tokenizer_name}")
        print(
            f"TOTAL_TOKENS: A={summary['totals']['arm_a_tokens']} B={summary['totals']['arm_b_tokens']} "
            f"SAVED={summary['totals']['arm_b_vs_a_token_savings_pct']:+.1f}%"
        )
        print(
            f"TOTAL_CALLS: A={summary['totals']['arm_a_calls']} B={summary['totals']['arm_b_calls']}"
        )
        print(
            f"STATEFUL_T2_DELTA_BYTES: {summary['totals']['stateful_t2_delta_bytes']}/"
            f"{summary['totals']['stateful_t2_stateless_bytes']} "
            f"SAVED={summary['totals']['stateful_t2_delta_savings_bytes_pct']:+.1f}% "
            f"(same-query median {summary['medians']['stateful_t2_same_savings_bytes_pct']:+.1f}%)"
        )
        print(
            f"COVERAGE_GATE={'PASS' if summary['coverage_gate_pass'] else 'FAIL'} "
            f"(mean A={summary['mean_coverage']['arm_a_pct']}% B={summary['mean_coverage']['arm_b_pct']}%)"
        )
        print(f"REPORT={REPORT_PATH}")
        return 0
    finally:
        cleanup_tmp()


if __name__ == "__main__":
    raise SystemExit(main())
