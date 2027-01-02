#!/usr/bin/env python3
"""Reproducible SemanticBench harness for Zincos v1.7.0 (Phase 8 / F8-T3).

Stdlib-only. Uses target/release/zincos CLI & MCP stdio.
NEVER writes .sem or .zincos files inside external corpora; all scratch indexes
live under bench_out/semantic_graph/raw/f8/idx/.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

ROOT = Path("/home/rodrigues/Zincos")
BIN = ROOT / "target/release/zincos"
BENCH_DIR = ROOT / "bench_out/semantic_graph"
MANIFEST = BENCH_DIR / "manifests/corpora_env.json"
RAW_DIR = BENCH_DIR / "raw/f8"
IDX_DIR = RAW_DIR / "idx"
REPORT_PATH = BENCH_DIR / "reports/semanticbench_raw.md"
RESULTS_PATH = RAW_DIR / "semanticbench_results.json"
FIXTURE_DIR = BENCH_DIR / "fixtures/synthetic_bench"
VERIFY_REG = BENCH_DIR / "verify_regression.py"


def percentile(vals: list[float], p: float) -> float:
    if not vals:
        return 0.0
    s = sorted(vals)
    idx = (len(s) - 1) * (p / 100.0)
    lo = int(math.floor(idx))
    hi = int(math.ceil(idx))
    if lo == hi:
        return round(s[lo], 3)
    return round(s[lo] + (s[hi] - s[lo]) * (idx - lo), 3)


def summarize_ms(vals: list[float]) -> dict[str, Any]:
    if not vals:
        return {"n": 0, "min": 0.0, "p50": 0.0, "p95": 0.0, "max": 0.0, "samples": []}
    return {
        "n": len(vals),
        "min": round(min(vals), 3),
        "p50": percentile(vals, 50),
        "p95": percentile(vals, 95),
        "max": round(max(vals), 3),
        "samples": [round(v, 3) for v in vals],
    }


def prf1(tp: int, fp: int, fn: int) -> dict[str, float]:
    prec = tp / (tp + fp) if (tp + fp) > 0 else 1.0
    rec = tp / (tp + fn) if (tp + fn) > 0 else 0.0
    f1 = (2 * prec * rec / (prec + rec)) if (prec + rec) > 0 else 0.0
    return {"precision": round(prec, 4), "recall": round(rec, 4), "f1": round(f1, 4)}


def sem_path_for(idx_path: Path) -> Path:
    return Path(f"{idx_path}.sem")


def run_cmd_with_rss(args: list[str], cwd: Path | None = None) -> tuple[subprocess.CompletedProcess[bytes], float, int | None]:
    use_time = Path("/usr/bin/time").exists()
    cmd = ["/usr/bin/time", "-v", *args] if use_time else args
    t0 = time.perf_counter()
    proc = subprocess.run(cmd, cwd=cwd, capture_output=True)
    dt_ms = (time.perf_counter() - t0) * 1000.0
    rss_kb = None
    if use_time:
        m = re.search(rb"Maximum resident set size \(kbytes\):\s*(\d+)", proc.stderr)
        if m:
            rss_kb = int(m.group(1))
    return proc, dt_ms, rss_kb


def run_relations(sym: str, repo: Path, idx: Path, rebuild: bool = False) -> dict[str, Any]:
    args = [str(BIN), "relations", sym, "--repo", str(repo), "-i", str(idx), "--format", "json"]
    if rebuild:
        args.append("--rebuild")
    proc = subprocess.run(args, capture_output=True)
    txt = proc.stdout.decode("utf-8", errors="replace").strip()
    try:
        data = json.loads(txt)
    except json.JSONDecodeError:
        return {"_rc": proc.returncode, "error": "invalid_json", "raw": txt[:500], "stderr": proc.stderr.decode("utf-8", errors="replace")[:300]}
    data["_rc"] = proc.returncode
    data["_raw_sha256"] = hashlib.sha256(proc.stdout).hexdigest()
    return data


def resolve_symbol_relations(sym: str, repo: Path, idx: Path, prefer_path_substr: str | None = None) -> dict[str, Any]:
    res = run_relations(sym, repo, idx)
    if res.get("error") == "ambiguous" and res.get("candidates"):
        cands: list[str] = res["candidates"]
        chosen = None
        if prefer_path_substr:
            for c in cands:
                if prefer_path_substr in c:
                    chosen = c
                    break
        if chosen is None:
            for c in cands:
                if ".c::" in c or ".rs::" in c:
                    chosen = c
                    break
        if chosen is None:
            chosen = cands[0]
        res = run_relations(chosen, repo, idx)
        res["_resolved_from"] = sym
        res["_chosen_candidate"] = chosen
    return res


def edge_matches_target(edge: dict[str, Any], target_name: str) -> bool:
    t = edge.get("target", "")
    if t == target_name:
        return True
    if "::" in target_name:
        # e.g. H264::decode or Decoder::decode
        left, right = target_name.split("::", 1)
        return (left in t) and t.endswith(f"::{right}" if "@" not in t else f"::{right}@" + t.split("@", 1)[1])
    # Match trailing ::name@line#occ or ::name
    return bool(re.search(rf"::{re.escape(target_name)}(?:@\d+#\d+)?$", t))


def edge_matches_rule(edge: dict[str, Any], prefix: str) -> bool:
    return edge.get("extraction_rule", "").startswith(prefix) or edge.get("resolution_rule", "").startswith(prefix)


def build_index(name: str, repo: Path) -> tuple[Path, float, int]:
    IDX_DIR.mkdir(parents=True, exist_ok=True)
    idx_path = IDX_DIR / f"{name}.zincos"
    sem_path = sem_path_for(idx_path)
    if sem_path.exists():
        sem_path.unlink()
    proc, dt_ms, _ = run_cmd_with_rss([str(BIN), "b", str(repo), "-f", "-o", str(idx_path)])
    if proc.returncode != 0:
        raise RuntimeError(f"zincos b failed for {name}: {proc.stderr.decode('utf-8', 'replace')}")
    return idx_path, round(dt_ms, 3), idx_path.stat().st_size


def bench_cold_warm(name: str, repo: Path, idx_path: Path, probe_sym: str, reps: int) -> dict[str, Any]:
    sem_path = sem_path_for(idx_path)
    cold_ms: list[float] = []
    cold_rss: list[int] = []
    for _ in range(reps):
        if sem_path.exists():
            sem_path.unlink()
        proc, dt_ms, rss = run_cmd_with_rss([
            str(BIN), "relations", probe_sym, "--repo", str(repo), "-i", str(idx_path),
            "--format", "json", "--rebuild",
        ])
        if proc.returncode != 0:
            raise RuntimeError(f"cold rebuild failed for {name}/{probe_sym}: rc={proc.returncode} {proc.stderr.decode('utf-8','replace')[:200]}")
        cold_ms.append(dt_ms)
        if rss is not None:
            cold_rss.append(rss)

    sem_bytes = sem_path.stat().st_size if sem_path.exists() else 0

    warm_ms: list[float] = []
    warm_rss: list[int] = []
    warm_shas: list[str] = []
    for _ in range(reps):
        proc, dt_ms, rss = run_cmd_with_rss([
            str(BIN), "relations", probe_sym, "--repo", str(repo), "-i", str(idx_path),
            "--format", "json",
        ])
        if proc.returncode != 0:
            raise RuntimeError(f"warm query failed for {name}/{probe_sym}: rc={proc.returncode}")
        warm_ms.append(dt_ms)
        warm_shas.append(hashlib.sha256(proc.stdout).hexdigest())
        if rss is not None:
            warm_rss.append(rss)

    return {
        "probe_sym": probe_sym,
        "sem_bytes": sem_bytes,
        "cold_latency_ms": summarize_ms(cold_ms),
        "warm_latency_ms": summarize_ms(warm_ms),
        "cold_peak_rss_kb": max(cold_rss) if cold_rss else None,
        "warm_peak_rss_kb": max(warm_rss) if warm_rss else None,
        "determinism_sha256_match": len(set(warm_shas)) == 1 and len(warm_shas) == reps,
        "warm_sha256": warm_shas[0] if warm_shas else None,
    }


def eval_synthetic(reps: int) -> dict[str, Any]:
    ann = json.loads((FIXTURE_DIR / "annotations.json").read_text())
    idx_path, build_ms, idx_bytes = build_index("synthetic_bench", FIXTURE_DIR)
    perf = bench_cold_warm("synthetic_bench", FIXTURE_DIR, idx_path, "H264", reps)

    cache: dict[str, dict[str, Any]] = {}

    def get_rel(sym: str) -> dict[str, Any]:
        if sym not in cache:
            prefer = "src/ops.c" if sym == "invoke_ops" else None
            cache[sym] = resolve_symbol_relations(sym, FIXTURE_DIR, idx_path, prefer)
        return cache[sym]

    tp = fp = fn = false_exact = unresolved_count = ambiguous_count = 0
    details: list[dict[str, Any]] = []

    for bucket, is_pos in [
        ("rust_positive", True), ("rust_negative", False),
        ("c_positive", True), ("c_negative", False),
    ]:
        for item in ann[bucket]:
            if "forbidden_symbol" in item:
                sym = item["forbidden_symbol"]
                r = run_relations(sym, FIXTURE_DIR, idx_path)
                found = r.get("_rc", 1) == 0 and "symbol" in r
                if found:
                    fp += 1
                details.append({"bucket": bucket, "check": item, "status": "FP" if found else "TN"})
                continue

            src = item["from"]
            kind = item["kind"]
            to = item["to"]
            rel = get_rel(src)
            edges = rel.get("edges", [])
            hits = [
                e for e in edges
                if e.get("relation") == kind and edge_matches_target(e, to)
            ]
            if "rule_prefix" in item:
                hits = [e for e in hits if edge_matches_rule(e, item["rule_prefix"])]

            if is_pos:
                matched = len(hits) > 0
                if matched:
                    tp += 1
                    exp_conf = item.get("confidence", "").lower()
                    if exp_conf and all(e.get("evidence") != exp_conf for e in hits):
                        false_exact += sum(1 for e in hits if e.get("evidence") == "exact")
                else:
                    fn += 1
                details.append({
                    "bucket": bucket, "check": item,
                    "status": "TP" if matched else "FN",
                    "observed_evidence": [e.get("evidence") for e in hits],
                })
            else:
                if hits:
                    fp += 1
                    if any(e.get("evidence") == "exact" for e in hits):
                        false_exact += 1
                details.append({
                    "bucket": bucket, "check": item,
                    "status": "FP" if hits else "TN",
                    "observed_evidence": [e.get("evidence") for e in hits],
                })

    for rel in cache.values():
        unresolved_count += len(rel.get("unresolved", []))
        ambiguous_count += sum(1 for e in rel.get("edges", []) if e.get("evidence") == "ambiguous")

    return {
        "split": "synthetic",
        "corpus": "synthetic_bench",
        "index_build_ms": build_ms,
        "index_bytes": idx_bytes,
        "perf": perf,
        "tp": tp, "fp": fp, "fn": fn,
        **prf1(tp, fp, fn),
        "false_exact": false_exact,
        "unresolved_count": unresolved_count,
        "ambiguous_count": ambiguous_count,
        "checks": details,
    }


def eval_real_corpus(
    split: str,
    name: str,
    repo: Path,
    probe_sym: str,
    pos_checks: list[dict[str, Any]],
    neg_checks: list[dict[str, Any]],
    reps: int,
) -> dict[str, Any]:
    idx_path, build_ms, idx_bytes = build_index(name, repo)
    perf = bench_cold_warm(name, repo, idx_path, probe_sym, reps)

    cache: dict[str, dict[str, Any]] = {}

    def get_rel(sym: str, prefer: str | None = None) -> dict[str, Any]:
        key = f"{sym}|{prefer or ''}"
        if key not in cache:
            cache[key] = resolve_symbol_relations(sym, repo, idx_path, prefer)
        return cache[key]

    tp = fp = fn = false_exact = unresolved_count = ambiguous_count = 0
    details: list[dict[str, Any]] = []

    for item in pos_checks:
        rel = get_rel(item["from"], item.get("prefer"))
        hits = [
            e for e in rel.get("edges", [])
            if e.get("relation") == item["kind"] and edge_matches_target(e, item["to"])
        ]
        if hits:
            tp += 1
        else:
            fn += 1
        details.append({
            "type": "positive", "check": item,
            "status": "TP" if hits else "FN",
            "observed_evidence": [e.get("evidence") for e in hits],
        })

    for item in neg_checks:
        rel = get_rel(item["from"], item.get("prefer"))
        edges = rel.get("edges", [])
        if "forbidden_targets" in item:
            bad = [
                e for e in edges
                if e.get("relation") == item["kind"]
                and (not item.get("only_exact") or e.get("evidence") == "exact")
                and any(edge_matches_target(e, t) for t in item["forbidden_targets"])
            ]
        elif "forbidden_resolution" in item:
            bad = [
                e for e in edges
                if e.get("relation") in item["kinds"]
                and e.get("resolution") == item["forbidden_resolution"]
                and (not item.get("only_exact") or e.get("evidence") == "exact")
            ]
        else:
            bad = [
                e for e in edges
                if e.get("relation") == item["kind"]
                and (not item.get("only_exact") or e.get("evidence") == "exact")
            ]
        if bad:
            fp += len(bad)
            false_exact += sum(1 for e in bad if e.get("evidence") == "exact")
        details.append({
            "type": "negative", "check": item,
            "status": "FP" if bad else "TN",
            "bad_edges": len(bad),
        })

    for rel in cache.values():
        unresolved_count += len(rel.get("unresolved", []))
        ambiguous_count += sum(1 for e in rel.get("edges", []) if e.get("evidence") == "ambiguous")

    return {
        "split": split,
        "corpus": name,
        "repo": str(repo),
        "index_build_ms": build_ms,
        "index_bytes": idx_bytes,
        "perf": perf,
        "tp": tp, "fp": fp, "fn": fn,
        **prf1(tp, fp, fn),
        "false_exact": false_exact,
        "unresolved_count": unresolved_count,
        "ambiguous_count": ambiguous_count,
        "checks": details,
    }


def run_regression() -> dict[str, Any]:
    reg_copy = IDX_DIR / "reg_baseline_copy"
    proc = subprocess.run([sys.executable, str(VERIFY_REG), str(reg_copy)], capture_output=True, text=True)
    try:
        parsed = json.loads(proc.stdout)
    except json.JSONDecodeError:
        parsed = {"raw_stdout": proc.stdout[:500], "raw_stderr": proc.stderr[:500]}
    return {"rc": proc.returncode, "result": parsed}


def mcp_call(proc: subprocess.Popen[str], req_id: int, method: str, params: dict[str, Any]) -> dict[str, Any]:
    msg = {"jsonrpc": "2.0", "id": req_id, "method": method, "params": params}
    assert proc.stdin is not None and proc.stdout is not None
    proc.stdin.write(json.dumps(msg) + "\n")
    proc.stdin.flush()
    line = proc.stdout.readline()
    if not line:
        raise RuntimeError(f"MCP EOF on {method}")
    return json.loads(line)


def test_mcp_delta_for_repo(name: str, repo: Path, query: str) -> dict[str, Any]:
    idx_path = IDX_DIR / f"{name}.zincos"
    if not idx_path.exists():
        idx_path, _, _ = build_index(name, repo)

    proc = subprocess.Popen(
        [str(BIN), "mcp", "-i", str(idx_path)],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
        text=True,
    )
    try:
        _init = mcp_call(proc, 1, "initialize", {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "semantic_bench", "version": "1.0"},
        })
        assert proc.stdin is not None
        proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}) + "\n")
        proc.stdin.flush()

        sess_resp = mcp_call(proc, 2, "tools/call", {
            "name": "zincos_session",
            "arguments": {"action": "open", "repo": str(repo)},
        })
        sess_txt = sess_resp.get("result", {}).get("content", [{}])[0].get("text", "")
        m_sid = re.search(r"sid=(\d+)", sess_txt)
        sid = int(m_sid.group(1)) if m_sid else json.loads(sess_txt).get("sid")

        full_resp = mcp_call(proc, 3, "tools/call", {
            "name": "zincos_brief",
            "arguments": {
                "query": query, "repo": str(repo), "sid": sid,
                "mode": "full", "envelope": True, "budget": 600, "n": 2,
            },
        })
        full_txt = full_resp.get("result", {}).get("content", [{}])[0].get("text", "{}")
        full_data = json.loads(full_txt)
        ack_seq = full_data.get("sequence") or full_data.get("seq") or full_data.get("ledger_seq") or 0

        delta_resp = mcp_call(proc, 4, "tools/call", {
            "name": "zincos_brief",
            "arguments": {
                "query": query, "repo": str(repo), "sid": sid,
                "mode": "delta", "ack_seq": ack_seq, "envelope": True, "budget": 600, "n": 2,
            },
        })
        delta_txt = delta_resp.get("result", {}).get("content", [{}])[0].get("text", "{}")
        delta_data = json.loads(delta_txt)

        # Close session cleanly (ignore text response)
        try:
            mcp_call(proc, 5, "tools/call", {
                "name": "zincos_session",
                "arguments": {"action": "close", "sid": sid},
            })
        except Exception:
            pass

        mode_ok = delta_data.get("mode") == "delta"
        added_empty = delta_data.get("added") == []
        no_resync = delta_data.get("requires_resync") is False

        return {
            "corpus": name,
            "query": query,
            "sid": sid,
            "full_mode": full_data.get("mode"),
            "full_seq": ack_seq,
            "delta_mode": delta_data.get("mode"),
            "delta_added_len": len(delta_data.get("added", [])) if isinstance(delta_data.get("added"), list) else None,
            "delta_requires_resync": delta_data.get("requires_resync"),
            "pass": bool(mode_ok and added_empty and no_resync),
        }
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()


def write_markdown(results: dict[str, Any]) -> None:
    lines: list[str] = []
    lines.append("# SemanticBench Raw Report (Phase 8)")
    lines.append("")
    lines.append(f"- Binary: `{results['binary']['path']}` ({results['binary']['bytes']} bytes, sha256 `{results['binary']['sha256'][:16]}...`)")
    lines.append(f"- Reps: `{results['reps']}`")
    lines.append(f"- Timestamp UTC: `{results['utc_timestamp']}`")
    lines.append("")

    for split_label in ("synthetic", "real_dev", "real_holdout"):
        rows = [r for r in results.get("corpora", []) if r["split"] == split_label]
        if not rows:
            continue
        lines.append(f"## Split: `{split_label}`")
        lines.append("")
        lines.append("| Corpus | TP | FP | FN | Precision | Recall | F1 | false_exact | unresolved | ambiguous | .sem B | Cold p50/p95 ms | Warm p50/p95 ms | Cold RSS KB | SHA-256 det |")
        lines.append("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|")
        for r in rows:
            p = r["perf"]
            c = p["cold_latency_ms"]
            w = p["warm_latency_ms"]
            lines.append(
                f"| `{r['corpus']}` | {r['tp']} | {r['fp']} | {r['fn']} | {r['precision']:.4f} | {r['recall']:.4f} | {r['f1']:.4f} | "
                f"{r['false_exact']} | {r['unresolved_count']} | {r['ambiguous_count']} | {p['sem_bytes']} | "
                f"{c['p50']:.2f}/{c['p95']:.2f} | {w['p50']:.2f}/{w['p95']:.2f} | {p['cold_peak_rss_kb']} | {p['determinism_sha256_match']} |"
            )
        lines.append("")
        # Negative results / FNs / FPs explicitly listed
        issues = []
        for r in rows:
            for ch in r.get("checks", []):
                if ch.get("status") in ("FN", "FP"):
                    issues.append(f"- `{r['corpus']}` **{ch['status']}**: `{json.dumps(ch['check'])}`")
        if issues:
            lines.append(f"### Failures / FNs / FPs (`{split_label}`)")
            lines.extend(issues)
            lines.append("")

    if "regression" in results:
        reg = results["regression"]
        res = reg.get("result", {})
        lines.append("## §18 Retrieval Regression Control")
        lines.append("")
        lines.append(f"- Exit code: `{reg['rc']}`")
        lines.append(f"- `ext_exact`: `{res.get('ext_exact')}`")
        lines.append(f"- `fresh_exact`: `{res.get('fresh_exact')}`")
        lines.append("")

    if "mcp_delta" in results:
        lines.append("## MCP Stateful `DeltaEnvelope` Check")
        lines.append("")
        lines.append("| Corpus | Query | full_mode | full_seq | delta_mode | added_len | requires_resync | Pass |")
        lines.append("|---|---|---|---|---|---:|---|---|")
        for m in results["mcp_delta"]:
            lines.append(
                f"| `{m['corpus']}` | `{m['query']}` | `{m['full_mode']}` | `{m['full_seq']}` | "
                f"`{m['delta_mode']}` | {m['delta_added_len']} | `{m['delta_requires_resync']}` | `{m['pass']}` |"
            )
        lines.append("")

    REPORT_PATH.parent.mkdir(parents=True, exist_ok=True)
    REPORT_PATH.write_text("\n".join(lines) + "\n")


def main() -> int:
    ap = argparse.ArgumentParser(description="Zincos SemanticBench harness")
    ap.add_argument("--reps", type=int, default=5)
    ap.add_argument("--splits", default="synthetic,real_dev,real_holdout,regression,mcp")
    args = ap.parse_args()

    wanted = {s.strip() for s in args.splits.split(",") if s.strip()}
    RAW_DIR.mkdir(parents=True, exist_ok=True)
    IDX_DIR.mkdir(parents=True, exist_ok=True)

    manifest = json.loads(MANIFEST.read_text())
    repos = {k: Path(v["path"]) for k, v in manifest["repos"].items()}
    bin_sha = hashlib.sha256(BIN.read_bytes()).hexdigest()

    results: dict[str, Any] = {
        "utc_timestamp": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "reps": args.reps,
        "binary": {"path": str(BIN), "bytes": BIN.stat().st_size, "sha256": bin_sha},
        "corpora": [],
    }

    if "synthetic" in wanted:
        results["corpora"].append(eval_synthetic(args.reps))

    if "real_dev" in wanted:
        results["corpora"].append(eval_real_corpus(
            "real_dev", "zincos", repos["zincos"], "RamStore",
            pos_checks=[{"from": "RamPool", "kind": "implements", "to": "RamStore", "prefer": "struct"}],
            neg_checks=[{
                "from": "RamPool", "kind": "implements", "prefer": "struct",
                "forbidden_targets": ["Display", "Debug", "Clone", "Default", "Drop", "From", "Into", "Send", "Sync"],
            }],
            reps=args.reps,
        ))
        results["corpora"].append(eval_real_corpus(
            "real_dev", "stm32f411_bmp280", repos["stm32f411_bmp280"], "bmp280_t.read",
            pos_checks=[
                {"from": "bmp280_t.read", "kind": "callback", "to": "stm32_spi_read"},
                {"from": "bmp280_t.read", "kind": "callback", "to": "stm32_i2c_read"},
                {"from": "bmp280_t.write", "kind": "callback", "to": "stm32_spi_write"},
                {"from": "bmp280_t.write", "kind": "callback", "to": "stm32_i2c_write"},
                {"from": "bmp280_t.delay_ms", "kind": "callback", "to": "stm32_delay_ms"},
            ],
            neg_checks=[
                {"from": "bmp280_t.dev_addr", "kind": "callback"},
                {"from": "bmp280_t.t_fine", "kind": "callback"},
            ],
            reps=args.reps,
        ))

    if "real_holdout" in wanted:
        results["corpora"].append(eval_real_corpus(
            "real_holdout", "ferrum_media_center", repos["ferrum_media_center"], "PlayerEngine",
            pos_checks=[
                {"from": "MpvPlayer", "kind": "implements", "to": "PlayerEngine", "prefer": "struct"},
                {"from": "KodiBridge", "kind": "implements", "to": "AddonProvider", "prefer": "struct"},
                {"from": "GilrsDevice", "kind": "implements", "to": "InputDevice", "prefer": "struct"},
                {"from": "SyntheticDevice", "kind": "implements", "to": "InputDevice", "prefer": "struct"},
            ],
            neg_checks=[
                {
                    "from": "MpvPlayer", "kind": "implements", "only_exact": True, "prefer": "struct",
                    "forbidden_targets": ["Platform", "EventLoopProxy"],
                },
            ],
            reps=args.reps,
        ))
        results["corpora"].append(eval_real_corpus(
            "real_holdout", "nucleo_f767zi_bmp280_mpu6050", repos["nucleo_f767zi_bmp280_mpu6050"], "bmp280_t.read",
            pos_checks=[
                {"from": "bmp280_t.read", "kind": "callback", "to": "stm32_i2c_read"},
                {"from": "bmp280_t.write", "kind": "callback", "to": "stm32_i2c_write"},
                {"from": "bmp280_t.delay_ms", "kind": "callback", "to": "stm32_delay_ms"},
                {"from": "Mpu6050_InitWithBus", "kind": "callback", "to": "Mpu6050_HalRead"},
                {"from": "Mpu6050_InitWithBus", "kind": "callback", "to": "Mpu6050_HalWrite"},
            ],
            neg_checks=[
                {"from": "bmp280_t.dev_addr", "kind": "callback"},
            ],
            reps=args.reps,
        ))

    if "regression" in wanted:
        results["regression"] = run_regression()

    if "mcp" in wanted:
        results["mcp_delta"] = [
            test_mcp_delta_for_repo("zincos", repos["zincos"], "semantic graph"),
            test_mcp_delta_for_repo("mytrustyhealth", repos["mytrustyhealth"], "auth login"),
        ]

    RESULTS_PATH.write_text(json.dumps(results, indent=2) + "\n")
    write_markdown(results)
    print(f"Wrote {RESULTS_PATH} and {REPORT_PATH}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
