---
name: zincos
description: Busca, localização semântica e navegação de código em RAM (`ZINV3`+`ZBND1+mmap`, 0 crates) com economia de contexto e fallback cirúrgico para `rg`/`find`.
---

# zincos — Code Discovery & Context-Saving Navigation

Use `~/.local/bin/zincos` (or MCP `zincos_*`) as the **primary** tool (~90–95% of navigation, discovery, symbol outlines, and scoped grep) before `rg`/`find`/broad `read_file`.

## 1. Index First (Once per Repo / Session)

```bash
zincos b .   # 0–93ms incremental ZINV3/ZBND1 build
```

## 2. Command Selection by Task

- **Open-ended discovery** (unknown files, vendor/HAL-heavy repos):
  - `zincos brief "<terms>"` or `zincos ctx "<task>"` (ranks app code above `Drivers/`/`vendor/`).
  - `zincos loc "<domain terms>"` for targeted symbol/file ranking. If generic terms (`init`, `read`, `calib`) return `0hit`, `-- low conf`, or vendor noise, run `zincos b .` once or switch to `zincos g "<pat>" <app_dir>`.
- **File listing by substring (`f`):**
  - `zincos f .py` / `zincos f Core` — **substring match only** (never pass globs like `*.py` or empty `""`).
- **Literal / alternation grep (`g`):**
  - `zincos g "<symA|symB>" [single_dir_or_file]`
  - **1 path max** per call (`Drivers/ Src/` fails with `too many arguments`; omit path for whole repo or call once per dir).
  - Output caps hits per file (`+Nh`) and truncates lines at 120 chars; subdirectory headers print basename only.
- **Symbol outline & extraction (`sig`, `x`) before `read_file`:**
  - Implementations (`.rs`, `.py`, `.ts`, `.tsx`, `.c`, `.cpp`): run `zincos sig <file>` or `zincos x <file:sym> --lean` first.
  - Because `--lean` elides internal lines (`[+NL sim]`), follow up with narrow `read_file(StartLine, EndLine)` before editing or asserting exact call order.
  - **C/C++ headers (`.h`, `.hpp`):** `sig` targets definitions and may omit prototypes/class methods or misparse comment banners; use `zincos g "typedef|struct|class" <header>` or narrow `read_file`.
- **Call flow (`cf`):**
  - `zincos cf <UnqualifiedFunc>` (never `Class::Method`).
  - Function pointers, callbacks, and ISRs do not appear in static `cf` edges; trace them with `zincos g "<Callback|SetCallback>"`.
- **Diagnostics & git impact:**
  - `zincos check -- <cmd>` | `zincos impact`

## 3. MCP Usage (Read-Only Agents / No Shell)

Call `call_mcp_tool(ServerName="zincos", ...)` directly without reading schema JSONs:
`zincos_brief`, `zincos_ctx`, `zincos_loc`, `zincos_sig`, `zincos_extract`, `zincos_grep`, `zincos_find`, `zincos_anchor`, `zincos_impact`.
Do not pass stateful delta parameters (`sid`, `mode`, `ack_seq`) to MCP tools unless exposed by the active schema; stateful delta sessions run via `zincos serve` JSON-RPC.

## 4. When to Fall Back to `rg` / `find`

Use `rg`/`find` **only** when you specifically need:
1. Exhaustive, untruncated matches >120 chars without per-file `+Nh` caps (e.g., global symbol rename/refactor).
2. Multiple paths or exclusion globs in one call (`rg pat dir1 dir2 -g '!Drivers/**'`).
3. PCRE2 multiline / lookaround regex (`rg -U`).
4. Unindexed, hidden, build, or log files, or persistent `rc=1` / `-- low conf`.
