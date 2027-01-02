# SemVer for zincos

The project follows [Semantic Versioning](https://semver.org/). Deciding what counts as breaking is
harder here than in a library with a type signature to point at: this tool's output is read by LLM
agents and scripts, which match on exact tokens. This file is the rule.

The short version: **answer text is API.** Anything an agent parses, copies, or branches on is a
contract, even when it is one line of plain text.

## Breaking changes

A change is breaking — MAJOR — when an existing caller, unmodified, gets a different answer, no
answer, or a different meaning from the same input.

### Index format

- The on-disk formats and their magic prefixes: `Z2C\0` (the index, `.git/zincos/idx`), `ZINV3\0`
  (`.inv` inverted index), `NINV1\0` (`.ninv`), `ZBND1` (the `.bnd` bundle), `ZSEM1\0` (`.sem`
  semantic sidecar, with its own `schema_version`).
- Breaking: an index written by 1.7.x is silently misread by a later build; a reader stops accepting
  an older format without a detectable stale-schema warning and a rebuild path; a field is repurposed
  inside a version that keeps its old marker byte; the bundle layout changes without the magic
  changing.
- Not breaking: a new format that is detected by a new magic or a new version field, with an old index
  rejected through the existing `W:stale ... schema (run zincos b to rebuild)` warning and an
  automatic rebuild.

### MCP tool names and input schemas

- The 18 published tool names (`zincos_map`, `zincos_brief`, `zincos_loc`, `zincos_ctx`,
  `zincos_sig`, `zincos_extract`, `zincos_anchor`, `zincos_impact`, `zincos_grep`, `zincos_find`,
  `zincos_memory`, `zincos_counterfactual`, `zincos_temporal`, `zincos_relations`, `zincos_explain`,
  `zincos_sem_impact`, `zincos_session`, `zincos_diagnose`).
- Breaking: renaming or removing a tool; removing or renaming a property; changing a property's type;
  adding a property to `required`; changing a default; narrowing or reordering an `enum`; changing the
  meaning of a property while keeping its name (`repo` precedence is `explicit repo > session >
  error`, and that order is contract).
- Not breaking: adding a new tool; adding an optional property with a documented default; adding an
  optional enum member at the end; improving a tool description.

### CLI command names and flags

- Breaking: renaming or removing a command (`b`, `ctx`, `sim`, `brief`, `loc`, `q`, `m`, `sig`,
  `anchor`, `x`, `trace`, `log`, `check`, `mem`, `f`, `g`, `d`, `impact`, `relations`, `explain`,
  `sem-impact`, `cf`, `temporal`, `init`, `serve`, `mcp`, `eval`, `s`, `gain`); renaming or removing a
  flag or its short form; changing a flag's meaning, default, or accepted values; reordering
  positional arguments; making an optional flag required; changing exit-code semantics (`0` success,
  `1` failure, `2` usage); turning a documented refusal into a hard error, or the reverse.
- Not breaking: adding a command; adding an optional flag; accepting an alias while the old spelling
  keeps working.

### Answer line formats

These are parsed by agents, so they are contract:

- The sentinel answers, matched as a whole line: `0hit`, `0path`, `0chg`, `0frame`, `0 term match`.
- The low-confidence marker line beginning `-- low conf`, and the calibrated probability printed as
  `p=<number>` beside it and as `"p"` in JSON (`null`, not omitted, when there is no margin).
- The `loc` answer shape `<path> -> f:<name>@<line>, C:<Name>@<line>, ...` — an agent copies the
  `file:sym` spelling out of it into the next `zincos_extract` call, so a change to that spelling is
  breaking.
- The `sig` line `L<start>-<end>:<kind>: <declaration>` and the `x` header
  `<path>#<start>-<end> (<sym>)`; the `<path> <n>L [sig]` file header.
- JSON field names on `loc --json` and the daemons: `results`, `scores`, `p`, `low_conf`, `hint`,
  `ok`, `err`.
- Breaking: removing, re-spelling, or reordering these tokens; changing a sentinel's spelling (an
  agent that matches `0hit` will not notice `no-hit`); moving a field from the first line to a later
  one; changing a separator.
- Not breaking: appending a further diagnostic line that keeps the existing prefix (`-- `); adding a
  new JSON field; changing the text inside a `<declaration>` slot; changing ranking order, scores, or
  byte counts.

### Envelope schema

- The session delta envelope carries `protocol_version`, `generation`, `sequence`, `mode`,
  `full_reason`, `scope`, `added`, `updated`, `removed`, `unchanged_count`, `requires_resync`, with
  items `{id, path, symbol, revision, payload}`.
- Breaking: renaming or removing any of those keys; changing `sequence` continuity semantics; changing
  what `mode: delta` versus `mode: full` permits; changing the meaning of `requires_resync` or
  `full_reason`; changing an item `id`'s shape without accepting the old one.
- Not breaking: adding a new key; adding a new `full_reason` value at the end; a new
  `protocol_version` that the server negotiates while still answering older callers.

## Not breaking

These change every release and are explicitly outside the contract: ranking order and scores; recall,
latency, token, and byte-count numbers; which file ranks first; the wording of hints and diagnostics
after the `-- ` prefix; the contents of `bench_out/*.jsonl`; the exact text of a sliced body; the
number of bytes an answer occupies.

## Version policy in practice

- **MAJOR** — a change from the lists above. The CHANGELOG entry names the old and new spelling and
  the migration line a caller must apply.
- **MINOR** — a new command, tool, flag, field, or format version that old callers can ignore.
- **PATCH** — fixes that leave every contract above byte-identical.

When a change could be read either way, it is breaking: the cost of a caller silently misparsing an
answer is higher than the cost of a version bump. State the classification in the pull request
(`.github/PULL_REQUEST_TEMPLATE.md` has the checkbox) and in the CHANGELOG bullet.
