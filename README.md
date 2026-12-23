# Zincos

Ultra-lightweight Rust codebase graph indexer and AI-compact toolkit for cutting LLM tokens — zero external dependencies, single stripped binary (~860 KB).

## Build & Install

```bash
cargo test
cargo build --release
install -m 755 target/release/zincos ~/.local/bin/zincos
```

## Commands

```bash
zincos b [dir] [-o idx]                                # build graph (.git/zincos/idx default, incremental + idx.hist)
zincos ctx "<task>" | --from-stdin [-i idx] [-b tok]   # U-shape pack + DEPS + WHY + TGT + AGG
zincos loc "<goal>" [-i idx] [-n limit] [--coarse] [--conf] [--cascade K2] [--casc-thresh f] [--seen file]  # file->ranked sym->line + co-change + low-conf
zincos sim <sym|term> [-i idx] [-n limit]              # RepoFuse analogy finder
zincos q "<dsl>" [-i idx]                              # graph DSL (p0=, @=, incident, a~b~c)
zincos m <file|dir> [limit] [-b tokens]                # skeleton / knapsack repo map
zincos sig <file...> [-b tokens] [--compact]          # full signatures/types (Rust impl::, Go/TS folding), no bodies
# Optional Stage-2 reranker pipe (keeps Rust core zero-dep):
# zincos loc "<goal>" -n 30 --json | python3 scripts/rerank_pipe.py [--cmd "..."] [--top 10]
zincos anchor <file:line|file:sym>                     # minimal unique edit_file anchor
zincos x <spec> [--lean] [--slice v] [--hint g] [--deps] [--seen]
zincos trace [file] [-i idx] | log [file] [-n lines]   # stacktrace->graph / log prune
zincos check [-i idx] -- <cmd...>                      # OK (2 tok) or compact log+trace
zincos mem [add "<err>" "<fix>" | clear | <q>]         # episodic error->fix memory
zincos f <pat> [dir]                                   # find files by path (a|b, exit 0/1/2)
zincos g [-l|-c|-w] [--code] [-C n] [--glob p] <pat> [dir|file]  # compact literal search (a|b, exit 0/1/2)
zincos d [args] | impact [--topo]                      # diff / change-impact+UNTESTED+RUN
zincos serve [-i idx] [--stdio | --sock p] [--idle-sec N]  # RAM-resident ZBND1+mmap JSONL server (auto-reload mtime)
zincos s [-i idx] | gain                               # stats / measured token savings (grouped baselines)
```

## DSL Operators

`?bm25[:n]` search (camelCase/snake_case) · `*query[:n]` PPR subgraph (elbow) · `^n` k-core · `!id` neighbors · `>id[:d]` outgoing BFS · `<id[:d]` incoming BFS · `a~b[~c]` shortest path / Steiner bridge · `#n` denoised PageRank hubs · `@K[:n]` filter kind

**Kinds:** `F` file · `C` class/struct · `f` fn · `t` type/enum · `m` md · `v` val  
**Edges:** `>` call · `i` import · `e` extend · `d` define · `x` export

## License

MIT
