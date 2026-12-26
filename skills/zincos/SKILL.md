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
- **File listing by substring (`f`):**
  - `zincos f [--json] [--hidden] [-a|--all] [--glob pat] ["<patA|patB>"] [dir ...]` — **substring match** (use `--glob "*.py"` for glob filtering; `<pat>` may be omitted when `--glob` is provided).
  - Always emits **repo-relative paths** even when filtering subdirectories (`zincos f .h Core` → `Core/Inc/bmp280.h`).
  - Allowlists CI/editor config (`.github`, `.gitlab`, `.circleci`, `.vscode`, `.devcontainer`, `.gitlab-ci.yml`, `.env.example`) by default; `--hidden` adds other non-ignored hidden paths while always excluding `.git` and secrets (`.env`, `*.key`, `*.pem`).
- **Literal / regex grep (`g`):**
  - `zincos g [-l|-c|-w|-s|-a|-E|--no-trunc|--code|--hidden|--json] [-C n] [--glob pat] "<pat>" [dir_or_file ...]`
  - Emits repo-relative paths (`--json` separates `path`, `line`, `column` in `"matches"`). `-l` and `-c` are mutually exclusive.
  - Supports multiple paths (deduplicated, root-contained), repeatable `--glob` (`!pat` to exclude), context (`-C 1..5`), `--no-trunc`, `-a` (uncapped hits), and opt-in bounded Thompson-NFA regex (`-E`, supporting `(...)`/`(?:...)` grouping up to depth 8, `{m}`/`{m,}`/`{m,n}` quantifiers, and `\b`/`\B` word boundaries, immune to ReDoS).
- **Symbol outline & extraction (`sig`, `x`, `anchor`) before `read_file`:**
  - Implementations & headers (`.rs`, `.py`, `.ts`, `.tsx`, `.c`, `.h`, `.cpp`, `.hpp`): run `zincos sig <file>` or `zincos x <file:sym> --lean` first (`--lean` preserves symbols `<25L` verbatim; C `typedef struct` extracts full `typedef ... ;`, prototypes stop at `;`, Python multiline `def`/decorators extract full declaration + body; >120L marked `[truncated]`).
  - Qualified symbols supported: `file.rs:Type::method`, `file.py:Class.method`. Ambiguous homonyms fail explicitly with deterministic candidates — disambiguate via `[kind:]sym[@line][#occ]` or `:line`. For literal `:` in paths, escape `\:` or pass `--file <path> --sym <sel>`.
- **Call flow (`cf`) & temporal profile:**
  - `zincos cf <Func|Type::method>` | `zincos temporal <path>`
  - Dynamic dispatch, function pointers, callbacks, and ISRs may not appear in static `cf` edges; trace them with `zincos g "<Callback|SetCallback>"`.
- **Diagnostics & git impact:**
  - `zincos check -- <cmd>` | `zincos impact`

## 3. MCP Usage (Read-Only Agents / No Shell)

Call `call_mcp_tool(ServerName="zincos", ...)` directly without reading schema JSONs:
`zincos_brief`, `zincos_ctx`, `zincos_loc`, `zincos_sig`, `zincos_extract`, `zincos_anchor`, `zincos_grep`, `zincos_find`, `zincos_impact`, `zincos_memory`, `zincos_counterfactual`, `zincos_temporal`, `zincos_session`.
- **Unified `repo` resolution (`explicit repo > session > error`):** `repo` and `sid` are supported and validated across all 13 tools (including `zincos_session` and `zincos_memory`). Always pass `repo` in multi-repo workspaces.
- `zincos_grep` supports `files_only`, `count` (mutually exclusive), `hidden`, `regex` (`(...)`/`(?:...)`, `{m,n}`, `\b`/`\B`), `paths`, `glob`/`globs`, `context`, `whole_word`, `case_sensitive`, `no_trunc`, `all`, `rank`, `per_file`.
- `zincos_find` supports `repo`, `path`/`paths`, `hidden`, `glob`, `all`, `sid`.
- Stateful delta parameters (`sid`, `mode`, `ack_seq`, `envelope`, `scope`) are exposed in the active MCP schema for `brief`/`loc`/`ctx`/`extract`.

## 4. When to Fall Back to `rg` / `find`

Use `rg`/`find` **only** when you specifically need:
1. PCRE2-only features: multiline regex (`rg -U`), lookaround (`(?=...)`/`(?<=...)`), or backreferences (`\1`).
2. Gitignored, binary, log, or secret files excluded by `.gitignore`/secret protection, or persistent `rc=1` / `-- low conf`.
