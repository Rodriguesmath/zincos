#!/usr/bin/env python3
"""Optional Stage-2 reranker pipe for Zincos (keeps Rust core 100% zero-dep).

Usage:
  zincos loc "<issue>" -n 30 --json | python3 scripts/rerank_pipe.py [--cmd "llm-cli ..."] [--top 10]

When --cmd is omitted, emits a pass-through JSON object ready for any external
reranker (e.g. SweRankLLM, cross-encoder, or OpenAI-compatible endpoint).
"""
import argparse, json, subprocess, sys


def build_prompt(query, candidates):
    lines = [
        "Rank the repository files most likely needing edits for this task.",
        "Return ONLY a JSON array of file paths from the candidate list, best first.",
        "",
        f"Task: {query[:1500]}",
        "",
        "Candidates:",
    ]
    for i, c in enumerate(candidates, 1):
        lines.append(f"{i}. {c}")
    return "\n".join(lines)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cmd", help="Shell command reading prompt on stdin and returning JSON array of paths")
    ap.add_argument("--top", type=int, default=10)
    args = ap.parse_args()

    payload = json.load(sys.stdin)
    query = payload.get("query", "")
    candidates = [r.split(":")[0].strip() for r in payload.get("results", [])]
    if not candidates:
        print(json.dumps({"query": query, "results": [], "stage2": "empty"}))
        return

    if not args.cmd:
        print(json.dumps({"query": query, "results": candidates[: args.top], "stage2": "passthrough"}))
        return

    prompt = build_prompt(query, candidates)
    proc = subprocess.run(args.cmd, shell=True, input=prompt, text=True, capture_output=True)
    if proc.returncode != 0:
        sys.stderr.write(f"rerank stderr: {proc.stderr[:400]}\n")
        print(json.dumps({"query": query, "results": candidates[: args.top], "stage2": "fallback"}))
        return

    out = proc.stdout.strip()
    try:
        ranked = json.loads(out)
        valid = [p for p in ranked if p in candidates]
        for p in candidates:
            if p not in valid:
                valid.append(p)
        print(json.dumps({"query": query, "results": valid[: args.top], "stage2": "reranked"}))
    except Exception:
        print(json.dumps({"query": query, "results": candidates[: args.top], "stage2": "parse_fallback"}))


if __name__ == "__main__":
    main()
