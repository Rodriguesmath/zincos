---
name: zincos
description: Busca, localização semântica e navegação de código em RAM (`ZINV3`+`ZBND1+mmap`, 0 crates) com economia de contexto e fallback cirúrgico para `rg`/`find`.
---

# zincos — Code Discovery & Context-Saving Navigation

Use `~/.local/bin/zincos` (or MCP `zincos_*`) as the **primary** tool (~90–95% of navigation, discovery, symbol outlines, and scoped grep) before `rg`/`find`/broad `read_file`.

## 1. Index First (Once per Repo / Session)

```bash
zincos b .          # incremental ZINV3/ZBND1 build (auto-invalidates on schema/version change)
zincos b . --force  # force full rebuild
```

## 2. Command Selection by Task

- **Open-ended discovery** (unknown files, vendor/HAL-heavy repos):
  - `zincos brief "<terms>"` or `zincos ctx "<task>"` (ranks app code above `Drivers/`/`vendor/`).
  - `zincos loc "<domain terms>"` for targeted symbol/file ranking. If generic terms (`init`, `read`, `calib`) return `0hit`, `-- low conf`, or vendor noise, run `zincos b .` once or switch to `zincos g "<pat>" <app_dir>`.
- **File listing by substring or glob (`f`):**
  - `zincos f [--json] [--hidden] [-a|--all] [--glob pat] ["<patA|patB>"] [dir ...]` — matches substrings (`.py`) or positional globs containing `*`/`?` (`"*.py"`, `"src/*.rs|*.toml"`), plus repeatable `--glob` (`!pat` to exclude; `<pat>` may be omitted when `--glob` is provided).
  - Always emits **repo-relative paths** even when filtering subdirectories (`zincos f .h Core` → `Core/Inc/bmp280.h`).
  - Allowlists CI/editor config (`.github`, `.gitlab`, `.circleci`, `.vscode`, `.devcontainer`, `.gitlab-ci.yml`, `.env.example`) by default; `--hidden` adds other non-ignored hidden paths while always excluding `.git` and secrets (`.env`, `*.key`, `*.pem`).
- **Literal / regex grep (`g`):**
  - `zincos g [-l|-c|-w|-s|-a|-E|--no-trunc|--code|--hidden|--json] [-C n] [--glob pat] "<pat>" [dir_or_file ...]`
  - Emits repo-relative paths (`--json` separates `path`, `line`, `column` in `"matches"`). `-l` and `-c` are mutually exclusive.
  - Supports multiple paths (deduplicated, root-contained), repeatable `--glob` (`!pat` to exclude), context (`-C 1..5`), `--no-trunc`, `-a` (uncapped hits), and opt-in bounded Thompson-NFA regex (`-E`, supporting `(...)`/`(?:...)` grouping up to depth 8, `{m}`/`{m,}`/`{m,n}` quantifiers, and `\b`/`\B` word boundaries, immune to ReDoS).
- **Symbol outline & extraction (`sig`, `x`, `anchor`) before `read_file`:**
  - **Decision rule (saves tokens):**
    1. **Known symbol (`fn`/`struct`/`Type::method`)** → call `zincos x <file:sym> --lean` for reading (or `zincos x <file:sym>` without `--lean` for 100% verbatim lines ready for `edit_file`; `zincos_extract{specs:[...]}` in MCP). Reserve `read_file(StartLine, EndLine)` for `[truncated]` (>120L) or broad multi-symbol edits.
    2. **Unknown file layout** → run `zincos sig <file>` first, then extract targeted symbols with `zincos x <file:sym> --lean` (or targeted `read_file` ranges).
  - Implementations & headers (`.rs`, `.py`, `.ts`, `.tsx`, `.c`, `.h`, `.cpp`, `.hpp`): `--lean` preserves symbols `<25L` verbatim; C `typedef struct` extracts full `typedef ... ;`, prototypes stop at `;`, Python multiline `def`/decorators extract full declaration + body; >120L marked `[truncated]`.
  - Qualified symbols supported: `file.rs:Type::method`, `file.py:Class.method`. Ambiguous homonyms fail explicitly with deterministic candidates — disambiguate via `[kind:]sym[@line][#occ]` or `:line`. For literal `:` in paths, escape `\:` or pass `--file <path> --sym <sel>`.
- **Frozen-index / benchmark guardrail:** `zincos brief` triggers in-place auto-rebuild (`rebuild_idx_if_git`) on `-- low conf` inside git repos; always run regression/benchmarks against a scratch copy of frozen `-i <idx>` files and from the target corpus `cwd`.
- **Call flow (`cf`) & temporal profile:**
  - `zincos cf <Func|Type::method>` | `zincos temporal <path>`
  - For `dyn Trait` dispatch, interface/class inheritance, typed method calls, and C function pointers/callbacks across Rust, C/C++, Python, TS/JS, Go, Java, C#, Kotlin, PHP, Ruby, and Swift, use the semantic graph (`zincos relations <sym>` / `zincos sem-impact <sym>`); fall back to `zincos g` only for dynamic strings/ISRs outside the semantic graph.
- **Diagnostics, git impact & semantic graph (`<idx>.sem`, `ZSEM`, `SEM_SCHEMA_VER = 2`):**
  - `zincos check -- <cmd>` | `zincos impact` (git-diff impact)
  - `zincos relations <sym> [--incoming] [--format json]` (semantic graph edges)
  - `zincos explain <sym> [--target s] [--format json]` (edge provenance & rules)
  - `zincos sem-impact <sym> [--depth d] [--format json]` (semantic graph blast radius; distinct from git-diff `impact`)

## 3. MCP Usage (Read-Only Agents / No Shell)

Call `call_mcp_tool(ServerName="zincos", ...)` directly without reading schema JSONs:
`zincos_brief`, `zincos_ctx`, `zincos_loc`, `zincos_sig`, `zincos_extract`, `zincos_anchor`, `zincos_grep`, `zincos_find`, `zincos_impact`, `zincos_memory`, `zincos_counterfactual`, `zincos_temporal`, `zincos_relations`, `zincos_explain`, `zincos_sem_impact`, `zincos_session`.
- **Unified `repo` resolution (`explicit repo > session > error`):** `repo` and `sid` are supported and validated across all 16 tools (including `zincos_session`, `zincos_memory`, and the 3 semantic graph tools). Always pass `repo` in multi-repo workspaces.
- **Semantic graph vs git-diff impact:** `zincos_sem_impact` traverses `<idx>.sem` (`ZSEM`, `SEM_SCHEMA_VER = 2`) incoming edges; `zincos_impact` remains git-diff change impact.
- `zincos_grep` supports `files_only`, `count` (mutually exclusive), `hidden`, `regex` (`(...)`/`(?:...)`, `{m,n}`, `\b`/`\B`), `paths`, `glob`/`globs`, `context`, `whole_word`, `case_sensitive`, `no_trunc`, `all`, `rank`, `per_file`.
- `zincos_find` supports `repo`, `path`/`paths`, `hidden`, `glob`, `all`, `sid`.
- **Stateful MCP workflow (≥3 MCP calls in the same repo):** open once with `zincos_session{action:"open", repo:"<abs_path>"}`, then pass `sid` (with `mode:"delta"`, `ack_seq` on follow-ups) to `zincos_brief`/`loc`/`ctx`/`extract` so already-seen snippets aren't re-sent (`DeltaEnvelope`). Skip session overhead for 1–2 shot lookups.
- **Batch extraction in MCP:** pass `specs:["a.rs:Foo::bar","b.rs:baz"]` + `lean:true` to `zincos_extract` instead of multiple `read_file` calls.
- **`zincos_memory`:** use for cross-session repo notes (`add`/`query`) when persisting architectural/debug findings; skip on empty/one-off tasks.

## 4. When to Fall Back to `rg` / `find`

Use `rg`/`find` **only** when you specifically need:
1. PCRE2-only features: multiline regex (`rg -U`), lookaround (`(?=...)`/`(?<=...)`), or backreferences (`\1`).
2. Gitignored, binary, log, or secret files excluded by `.gitignore`/secret protection, or persistent `rc=1` / `-- low conf`.

## 5. Known Limits (By Design)

- **Regex engine (`g -E`):** bounded Thompson-NFA (ReDoS-safe, `0` crates); no multiline `-U`, lookaround, or backreferences. Literal `0 hits` with regex markers prints `; pattern looks like regex; try -E`.
- **Semantic graph (`<idx>.sem`, `ZSEM` v2):** Rust and C use Tier-1 specialist extractors; the other 10 languages (Python, TS/JS, Go, Java, C#, Kotlin, PHP, Ruby, Swift, C++) use shared brace/indent extractors whose `scoped` edges are not a replacement for the language's compiler/type-checker (`cargo check`, `basedpyright`, `tsc`, etc.).
- **Dynamic runtime wiring:** string-based dispatch, reflection, eval, dependency-injection containers, and hardware ISRs outside static/typed references still require `zincos g` or runtime inspection.
- **Sidecar size on large monorepos:** `.git/zincos/idx.sem` stores full provenance/canonical keys (~`2.5 MB` on a 1,707-file Python+TS monorepo); `text` output compacts keys (`[xN]` dedup) while `--format json` and `explain` keep full FQNs.
- **Security & signal exclusions:** `.git`, secrets (`.env`, `*.key`, `*.pem`), gitignored/build dirs, and files >`1 MB` (in `g`) are excluded by default.
