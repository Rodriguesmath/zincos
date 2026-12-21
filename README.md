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
zincos b [dir] [-o idx]                                # build graph (incremental mtime, Z2 lossless)
zincos ctx "<task>" | --from-stdin [-i idx] [-b tok]   # U-shape pack + DEPS + WHY + TGT + AGG
zincos loc "<goal>" [-i idx] [-n limit] [--coarse] [--conf] [--cascade K2]  # file->sym->line localization + adaptive cascade
zincos sim <sym|term> [-i idx] [-n limit]              # RepoFuse analogy finder
zincos q "<dsl>" [-i idx]                              # graph DSL (p0=, @=, incident, a~b~c)
zincos m <file|dir> [limit] [-b tokens]                # skeleton / knapsack repo map
zincos sig <file>                                      # full signatures/types, no bodies
zincos anchor <file:line|file:sym>                     # minimal unique edit_file anchor
zincos x <spec> [--lean] [--slice v] [--hint g] [--deps] [--seen]
zincos trace [file] [-i idx] | log [file] [-n lines]   # stacktrace->graph / log prune
zincos check [-i idx] -- <cmd...>                      # OK (2 tok) or compact log+trace
zincos mem [add "<err>" "<fix>" | clear | <q>]         # episodic error->fix memory
zincos g <pat> [dir|file] | d [args] | impact [--topo]      # grep / diff / change-impact+UNTESTED+RUN
zincos s [-i idx] | gain                               # stats / measured token savings
```

## DSL Operators

`?bm25[:n]` search (camelCase/snake_case) · `*query[:n]` PPR subgraph (elbow) · `^n` k-core · `!id` neighbors · `>id[:d]` outgoing BFS · `<id[:d]` incoming BFS · `a~b[~c]` shortest path / Steiner bridge · `#n` denoised PageRank hubs · `@K[:n]` filter kind

**Kinds:** `F` file · `C` class/struct · `f` fn · `t` type/enum · `m` md · `v` val  
**Edges:** `>` call · `i` import · `e` extend · `d` define · `x` export

## License

MIT
