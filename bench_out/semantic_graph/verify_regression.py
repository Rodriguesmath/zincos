#!/usr/bin/env python3
"""Reusable hygiene-safe retrieval regression verifier against baseline_v16.
Copies baseline_v16/idx/ to a scratch directory and runs queries with exact
list args from each corpus's cwd (never mutating baseline_v16).
"""
import hashlib
import json
import shutil
import subprocess
import sys
import time
from pathlib import Path

BASE = Path("/home/rodrigues/Zincos/bench_out/semantic_graph/raw/baseline_v16")
BIN = "/home/rodrigues/Zincos/target/release/zincos"


def main() -> int:
    scratch_idx = Path(sys.argv[1]) if len(sys.argv) > 1 else Path("/tmp/zincos_reg_idx_copy")
    if scratch_idx.exists():
        shutil.rmtree(scratch_idx)
    shutil.copytree(BASE / "idx", scratch_idx)

    queries = json.loads((BASE / "queries.json").read_text())
    shas = {
        name.removesuffix(".out"): h
        for line in (BASE / "sha256sums.txt").read_text().splitlines()
        if line.strip()
        for h, name in [line.split(None, 1)]
    }
    metrics = json.loads((BASE / "metrics.json").read_text())
    qmeta = {q["id"]: q for q in metrics["queries"]}
    cpaths = (
        {c["name"]: c["path"] for c in metrics["corpora"]}
        if isinstance(metrics["corpora"], list)
        else {k: v["path"] for k, v in metrics["corpora"].items()}
    )

    ferrum_fresh = scratch_idx / "ferrum_fresh.zincos"
    t0 = time.perf_counter()
    r_b = subprocess.run(
        [BIN, "b", cpaths["ferrum_media_center"], "-f", "-o", str(ferrum_fresh)],
        capture_output=True,
    )
    fresh_ms = round((time.perf_counter() - t0) * 1000, 2)

    ext_ids = [
        "ferrum_brief", "ferrum_loc", "ferrum_g",
        "stm32f411_brief", "stm32f411_g",
        "nucleo_brief", "nucleo_g",
        "mth_brief", "mth_loc",
    ]
    zincos_idx_ids = ["zincos_s", "zincos_s_json", "zincos_cf", "zincos_mem_q"]
    old_prefix = str(BASE / "idx")
    new_prefix = str(scratch_idx)

    out_rows = []
    ext_ok = 0
    for q in queries:
        qid = q["id"]
        if qid not in ext_ids + zincos_idx_ids:
            continue
        args = [a.replace(old_prefix, new_prefix) for a in q["args"]]
        t0 = time.perf_counter()
        res = subprocess.run(args, cwd=cpaths[q["corpus"]], capture_output=True)
        dt = round((time.perf_counter() - t0) * 1000, 2)
        h = hashlib.sha256(res.stdout).hexdigest()
        exp_h = shas[qid]
        exp_rc = qmeta[qid].get("rc", qmeta[qid].get("returncode", 1 if qid == "ferrum_g" else 0))
        ok = h == exp_h and res.returncode == exp_rc
        if qid in ext_ids and ok:
            ext_ok += 1
        out_rows.append({
            "id": qid, "rc": res.returncode, "exp_rc": exp_rc,
            "bytes": len(res.stdout), "ms": dt,
            "sha": h[:12], "exp_sha": exp_h[:12], "match": ok,
        })

    fresh_rows = []
    fresh_ok = 0
    for q in queries:
        if q["id"] in ("ferrum_brief", "ferrum_loc", "ferrum_g"):
            args = [
                a.replace(old_prefix + "/ferrum_media_center.zincos", str(ferrum_fresh))
                for a in q["args"]
            ]
            res = subprocess.run(args, cwd=cpaths[q["corpus"]], capture_output=True)
            h = hashlib.sha256(res.stdout).hexdigest()
            exp_h = shas[q["id"]]
            exp_rc = qmeta[q["id"]].get("rc", qmeta[q["id"]].get("returncode", 1 if q["id"] == "ferrum_g" else 0))
            ok = h == exp_h and res.returncode == exp_rc
            if ok:
                fresh_ok += 1
            fresh_rows.append({
                "id": f"FRESH_{q['id']}", "rc": res.returncode, "exp_rc": exp_rc,
                "sha": h[:12], "exp_sha": exp_h[:12], "match": ok,
            })

    summary = {
        "fresh_ferrum_build_rc": r_b.returncode,
        "fresh_ferrum_build_ms": fresh_ms,
        "ext_exact": f"{ext_ok}/{len(ext_ids)}",
        "fresh_exact": f"{fresh_ok}/3",
        "queries": out_rows,
        "fresh_queries": fresh_rows,
    }
    print(json.dumps(summary, indent=2))
    return 0 if (ext_ok == len(ext_ids) and fresh_ok == 3) else 1


if __name__ == "__main__":
    raise SystemExit(main())
