use crate::tools;
use std::fs;
use std::path::Path;
use std::time::Instant;

/// Which file an agent actually reads. The snippet is the same for all of them: the
/// instruction only has to reach the model, and the tool surface behind it does not
/// change with the client. `AGENTS.md` is the shared one (vibe, codex, cursor agents).
pub(crate) fn init_file_for(target: &str) -> Result<&'static str, String> {
    Ok(match target {
        "claude" => "CLAUDE.md",
        "gemini" => "GEMINI.md",
        "vibe" | "codex" | "cursor" | "agents" | "generic" => "AGENTS.md",
        "copilot" => ".github/copilot-instructions.md",
        _ => return Err(
            "usage: zincos init <claude|gemini|vibe|codex|cursor|agents|generic|copilot> [--print]"
                .to_string(),
        ),
    })
}

/// Replace the `<!-- zincos ... -->` block in place, keeping everything around it.
///
/// The block is a prompt, and a prompt that cannot be updated goes stale in place: `init` used
/// to answer `already initialized` for any file holding the old marker, so an improved snippet
/// never reached a project that already had one.
pub(crate) fn merge_snippet(existing: &str, body: &str) -> Option<String> {
    let start_marker = "<!-- zincos";
    let end_marker = "<!-- /zincos -->";
    let (a, b) = (existing.find(start_marker)?, existing.find(end_marker)?);
    if b <= a {
        return None;
    }
    let end = b + end_marker.len();
    let mut next = String::with_capacity(existing.len() + body.len());
    next.push_str(existing[..a].trim_end());
    if !next.is_empty() {
        next.push('\n');
        next.push('\n');
    }
    next.push_str(body);
    let tail = existing[end..].trim_start_matches('\n');
    if !tail.is_empty() {
        // The block is a section of a document, so what follows keeps its own paragraph.
        next.push('\n');
        next.push('\n');
        next.push_str(tail);
    }
    Some(next)
}

pub(crate) fn cmd_init(target: &str, print_only: bool) -> Result<String, String> {
    let file = init_file_for(target)?;
    const SNIPPET: &str = "\n<!-- zincos -->\n\
## Code Navigation (Zincos)\n\
Prefer `zincos` over reading whole files:\n\
- `zincos b .` builds the index under `.git/zincos/idx` (incremental + co-change history); `zincos doctor` says whether the install can answer at all (schema, age, git, MCP) and ends on the fix.\n\
- `zincos m [dir]` is the first call in a repository you have not seen: entry points first (`[entry]`), then files by how much their definitions say, `(+N)` for names not printed, and a closing line naming the directories the cut-off left out.\n\
- `zincos brief \"<goal>\" -b 1500` one-shot briefing (loc + lean slice + sig). `zincos loc \"<goal>\" [-n 5]` is the list alone (`path -> f:sym@line, ...`).\n\
- `zincos x <file:sym>` reads one symbol and `zincos sig <file>` lists signatures with their span (`L246-253`) and doc sentence; both are cheaper than the file. `--compact` drops the prose.\n\
- `zincos x <file:LINE>` on a line you already know answers `# inside f:<name> L<a-b>` -- use `:a` to read the whole body.\n\
- **Skip `loc`/`brief` if the prompt or traceback already gives an exact `file:line`** -- jump straight to that slice.\n\
- Before editing, `zincos anchor <file:sym>` returns the smallest block that appears once in the file, so the patch applies on the first try.\n\
- After editing, `zincos impact` names the symbols the diff touched and the call sites a rename orphaned; `zincos d` is the compact diff.\n\
- A failing test or compiler log goes to `zincos diagnose` (ANSI stripped, duplicate frames collapsed, `TRACE:` names file and symbol); `zincos log <file>` prunes a long log.\n\
- After a batch of edits, `zincos watch --once` refreshes the index so the next answer does not pay the scan; `watch` in the background keeps it current.\n\
- If `loc` prints `-- low conf` or `0hit`, fall back to `zincos g` (literal) or `zincos g --code` (bounded regex); the low-conf line already prints the `g` command to run.\n\
- `zincos f [--hidden] [-a|--all] [--glob pat] <pat> [dir ...]` finds repo-relative file paths.\n\
- With the MCP server (`zincos mcp`) every surface above is a tool: `zincos_map`, `zincos_brief`, `zincos_loc`, `zincos_extract`, `zincos_sig`, `zincos_anchor`, `zincos_impact`, `zincos_grep`, `zincos_find`, `zincos_diagnose`, `zincos_ctx`, and the semantic graph tools.\n\
<!-- /zincos -->\n";
    if print_only {
        return Ok(SNIPPET.trim_start().to_string());
    }
    let path = Path::new(file);
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    }
    let existing = fs::read_to_string(path).unwrap_or_default();
    // The block is a prompt, and a prompt that cannot be updated is a prompt that goes stale
    // in place: `init` used to answer `already initialized` for any file holding the old
    // marker, so an improved snippet never reached a project that already had one.
    let replaced = merge_snippet(&existing, SNIPPET.trim_start());
    if let Some(next) = replaced {
        if next == existing {
            return Ok(format!("{file}: already up to date\n"));
        }
        fs::write(path, next).map_err(|e| format!("write {file}: {e}"))?;
        return Ok(format!("{file}: updated\n"));
    }
    let updated = format!("{}{SNIPPET}", existing);
    fs::write(path, updated).map_err(|e| format!("write {file}: {e}"))?;
    Ok(format!("{file}: updated\n"))
}

/// Minimal JSON string extractor for `zincos eval` JSONL lines (`{"q":"...","gold":["..."]}`).
pub(crate) fn extract_json_str(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = line.find(&needle)?;
    let rest = line[pos + needle.len()..]
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                out.push(match n {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    other => other,
                });
            }
        } else if c == '"' {
            return Some(out);
        } else {
            out.push(c);
        }
    }
    None
}

pub(crate) fn extract_json_arr(line: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let Some(pos) = line.find(&needle) else {
        return Vec::new();
    };
    let Some(rest) = line[pos + needle.len()..]
        .trim_start()
        .strip_prefix(':')
        .map(str::trim_start)
    else {
        return Vec::new();
    };
    let Some(inner) = rest.strip_prefix('[').and_then(|s| s.split(']').next()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut cur = inner;
    while let Some(s) = cur.find('"') {
        let after = &cur[s + 1..];
        let Some(e) = after.find('"') else { break };
        out.push(after[..e].to_string());
        cur = &after[e + 1..];
    }
    out
}

pub(crate) fn cmd_eval(cases_path: &Path, idx_path: &Path) -> Result<String, String> {
    let raw = fs::read_to_string(cases_path)
        .map_err(|e| format!("read {}: {e}", cases_path.display()))?;
    let opts = tools::LocOpts::default();
    let (mut n, mut a1, mut a5, mut a10) = (0usize, 0usize, 0usize, 0usize);
    let (mut mrr, mut tot_ms) = (0.0f64, 0.0f64);
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let Some(q) = extract_json_str(t, "q") else {
            continue;
        };
        let gold = extract_json_arr(t, "gold");
        if gold.is_empty() {
            continue;
        }
        let t0 = Instant::now();
        let out = tools::cmd_loc(&q, idx_path, 10, true, &opts)?;
        tot_ms += t0.elapsed().as_secs_f64() * 1000.0;
        let preds: Vec<&str> = out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && *l != "0hit")
            .collect();
        n += 1;
        if let Some(pos) = preds.iter().position(|p| gold.iter().any(|g| g == p)) {
            let rank = pos + 1;
            if rank <= 1 {
                a1 += 1;
            }
            if rank <= 5 {
                a5 += 1;
            }
            if rank <= 10 {
                a10 += 1;
            }
            mrr += 1.0 / rank as f64;
        }
    }
    if n == 0 {
        return Err("no valid cases found".to_string());
    }
    let nf = n as f64;
    Ok(format!(
        "EVAL n={n} Any@1={:.1}% Any@5={:.1}% Any@10={:.1}% MRR={:.4} avg_q={:.2}ms\n",
        100.0 * a1 as f64 / nf,
        100.0 * a5 as f64 / nf,
        100.0 * a10 as f64 / nf,
        mrr / nf,
        tot_ms / nf
    ))
}

pub(crate) fn subcommand_help(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "b" | "build" => {
            "usage: zincos b [dir] [-o idx] [-f|--force]\n\
             \n\
             Build or incrementally update the Z2C/ZINV3/ZBND1 index.\n\
             Flags:\n\
               -o <idx>    explicit output index path\n\
               -f, --force force full rebuild even if mtimes match"
        }
        "q" | "query" => {
            "usage: zincos q \"<dsl>\" [-i idx]\n\
             \n\
             Query the code graph DSL (e.g. a~b~c, *symbol, @file)."
        }
        "m" | "map" => {
            "usage: zincos m [file|dir] [limit] [-b tokens]\n\
             \n\
             Skeleton / knapsack repository map."
        }
        "x" | "extract" => {
            "usage: zincos x <file:sym|file:a-b|id> [--file p --sym s] [--lean] [--slice var] [--hint goal] [--deps] [-i idx]\n\
             \n\
             Extract exact symbol definitions, line ranges, or base36 IDs."
        }
        "ctx" => {
            "usage: zincos ctx \"<task>\" | --from-stdin [-i idx] [-b tokens] [--depth 1|2|3] [--seen file]\n\
             \n\
             Build U-shape token-budgeted context pack with dependencies and signatures."
        }
        "sim" => {
            "usage: zincos sim <symbol_or_term> [-i idx] [-n limit]\n\
             \n\
             RepoFuse analogy finder for similar symbols or modules."
        }
        "trace" => {
            "usage: zincos trace [file] [-i idx]\n\
             \n\
             Map a stacktrace (from file or stdin) onto indexed graph symbols."
        }
        "log" => {
            "usage: zincos log [file] [-n lines]\n\
             \n\
             Prune repetitive build/test logs (from file or stdin)."
        }
        "sig" => {
            "usage: zincos sig <file...> [-b tokens] [--compact]\n\
             \n\
             Extract file signatures and types without function bodies."
        }
        "loc" => {
            "usage: zincos loc \"<goal>\" [-i idx] [-n limit] [--coarse] [--json] [--exact] [--conf] [--seen file]\n\
             \n\
             Localize relevant files, ranked symbols, and line numbers."
        }
        "impact" => {
            "usage: zincos impact [-i idx] [--topo] [git-diff-args...]\n\
             \n\
             Show change impact, callers, co-changed peers, and untested files for git diff."
        }
        "relations" => {
            "usage: zincos relations <symbol> [--incoming] [--kind <k>] [--limit <n>] [--format text|json] [--rebuild] [--repo <dir>] [-i <idx>]\n\
             \n\
             List outgoing or incoming semantic graph edges for a symbol (canonical order)."
        }
        "explain" => {
            "usage: zincos explain <symbol> [--target <sym>] [--kind <k>] [--limit <n>] [--format text|json] [--rebuild] [--repo <dir>] [-i <idx>]\n\
             \n\
             Explain provenance, resolution rule, evidence, and alternatives for semantic edges."
        }
        "sem-impact" => {
            "usage: zincos sem-impact <symbol> [--depth <d>] [--limit <n>] [--format text|json] [--rebuild] [--repo <dir>] [-i <idx>]\n\
             \n\
             Traverse incoming semantic graph edges up to depth 1..6 to find impacted symbols."
        }
        "f" | "find" => {
            "usage: zincos f [--json] [--hidden] [-a|--all] [--glob pat] [<pat>] [dir ...]\n\
             \n\
             Fast repo-relative file path search (case-insensitive substring, supports a|b and --glob without <pat>)."
        }
        "g" | "grep" => {
            "usage: zincos g [-l|-c|-w|-s|-a|-E|--no-trunc] [--code] [--hidden] [--json] [-C n] [--glob pat] <pat> [dir|file ...]\n\
             \n\
             Compact literal search (case-insensitive substring by default; supports a|b alternation).\n\
             Flags:\n\
               -l          file paths only\n\
               -c          hit counts per file\n\
               -w          whole-word match ([A-Za-z0-9_] boundaries)\n\
               -s          case-sensitive match (case-insensitive is default)\n\
               -a, --all   disable per-file 6-hit cap (auto-on for single file)\n\
               --code      exclude docs, *.md, tests, benchmarks, fixtures\n\
               --hidden    include hidden files/dirs (still excludes .git, .gitignore, and secrets)\n\
               --json      emit JSON object {hits, matches, output}\n\
               -C <n>      show n lines of context around each hit (max 5)\n\
               --glob <p>  include glob (or !<p> to exclude), repeatable\n\
               -E, --regex opt-in safe regex (., [], *, +, ?, {m,n}, ^, $, \\b/\\B, |, (...), (?:...), \\d/\\w/\\s)\n\
               --no-trunc  do not truncate matching lines at 120 chars\n\
               --          end flags\n\
             Exit codes: 0 = hits, 1 = 0 hits, 2 = error."
        }
        "d" | "diff" => {
            "usage: zincos d [git-diff-args...]\n\
             \n\
             Compact token-budgeted git diff."
        }
        "anchor" => {
            "usage: zincos anchor <file:line|file:sym>\n\
             \n\
             Return minimal unique edit anchor for file:line or file:symbol."
        }
        "mem" => {
            "usage: zincos mem [add <err> <fix> | clear | <query>] [-f file]\n\
             \n\
             Episodic error->fix memory store."
        }
        "check" => {
            "usage: zincos check [-i idx] -- <cmd...>\n\
             \n\
             Run a verification command and emit OK or compact log + stacktrace map."
        }
        "watch" => {
            "usage: zincos watch [dir] [-o idx] [--interval ms] [--once]\n\
             \n\
             Rebuild the index on a loop so the first question after an edit does not pay for\n\
             the scan. It is the same incremental scan `zincos b` runs over the `.inv`\n\
             sidecar, so a tick with no change costs a directory walk and writes nothing; a\n\
             line prints on the first rebuild and whenever the counts move. `--once` runs a\n\
             single rebuild and exits, which is what a CI step wants."
        }
        "doctor" => {
            "usage: zincos doctor [-i idx] [--json]\n\
             \n\
             One call that answers whether this installation can answer: binary and index\n\
             schema, index size and age, whether the index directory is writable, whether the\n\
             tree is a git repository, whether an agent instruction file carries the zincos\n\
             block, and how many MCP tools the server advertises.\n\
             \n\
             Exit 0 when nothing failed, 1 when a check did -- so a CI step, or an agent that\n\
             got a plausible but wrong answer, can branch on it without parsing the text."
        }
        "s" | "stats" => {
            "usage: zincos s [-i idx] [--json]\n\
             \n\
             Print node/edge/file/size statistics for the index."
        }
        "init" => {
            "usage: zincos init <claude|gemini|vibe|codex|cursor|agents|generic|copilot> [--print]\n\
             \n\
             Append (or print) Zincos agent instructions for the file that agent reads\n\
             (CLAUDE.md, GEMINI.md, AGENTS.md, .github/copilot-instructions.md)."
        }
        "serve" => {
            "usage: zincos serve [-i idx] [--stdio | --sock <path> [--idle-sec n] | --batch <file> [--threads n]]\n\
             \n\
             Run RAM-resident JSONL query daemon."
        }
        "brief" => {
            "usage: zincos brief \"<goal>\" [-i idx] [-n limit] [-b tokens]\n\
             \n\
             One-shot briefing combining loc + lean slice + compact signatures within budget."
        }
        "mcp" => {
            "usage: zincos mcp [-i idx]\n\
             \n\
             Run RAM-resident MCP JSON-RPC 2.0 server over stdio."
        }
        "eval" => {
            "usage: zincos eval <cases.jsonl> [-i idx]\n\
             \n\
             Evaluate local localization recall (Any@1/5/10, MRR) on JSONL cases."
        }
        "cf" => {
            "usage: zincos cf <target> [-d depth] [-i idx]\n\
             \n\
             Simulate reverse-dependency blast radius, tests, co-change peers, and blind spots.\n\
             For Rust dyn Trait and C fn-ptr/callback edges, use `zincos sem-impact <sym>`."
        }
        "temporal" => {
            "usage: zincos temporal <path> [-n limit] [-i idx]\n\
             \n\
             Show co-change peers, commit message tokens, and recent git commits for a file."
        }
        "gain" => {
            "usage: zincos gain\n\
             \n\
             Display cumulative token/byte savings logged by Zincos commands."
        }
        _ => return None,
    })
}

pub(crate) fn print_help() {
    println!(
        "zincos b [dir] [-o idx] [-f|--force]                   build (incremental mtime)\n\
         zincos ctx \"<task>\" [-i idx] [-b tokens]               U-shape context + DEPS pack\n\
         zincos sim <sym|term> [-i idx] [-n limit]              RepoFuse analogy finder\n\
         zincos brief \"<goal>\" [-i idx] [-n k] [-b tokens]        one-shot loc+slice+sig briefing\n\
         zincos loc \"<goal>\" [-i idx] [-n limit] [--json]       file->ranked sym->line localization\n\
         zincos q \"<dsl>\" [-i idx]                              graph DSL (a~b~c, *elbow)\n\
         zincos m <file|dir> [limit] [-b tokens]                skeleton / knapsack repo map\n\
         zincos sig <file> | anchor <file:line|sym>             signatures / unique edit anchor\n\
         zincos x <spec> [--file p --sym s] [--lean] [--slice v] [--hint g] [--deps]\n\
         zincos trace [file] [-i idx] | log [file] [-n lines]   stacktrace->graph / log prune\n\
         zincos check [-i idx] -- <cmd...>                      OK or compact log+trace\n\
         zincos mem [add e f | clear | q] [-f file]             episodic error->fix memory\n\
         zincos f [--json] [--hidden] [-a|--all] [--glob pat] <pat> [dir ...]  find repo-relative files\n\
         zincos g [-l|-c|-w|-s|-a|-E|--no-trunc|--code|--hidden] [-C n] [--glob p] <pat> [dir|file ...]\n\
         zincos d [args] | impact [--topo]                      compact diff / change-impact\n\
         zincos relations <sym> [--incoming] [--format json]    semantic graph edges\n\
         zincos explain <sym> [--target s] [--format json]      edge provenance & rules\n\
         zincos sem-impact <sym> [--depth d] [--format json]    semantic graph blast radius\n\
         zincos cf <target> [-d depth] [-i idx]                 counterfactual blast radius + blind spots\n\
         zincos temporal <path> [-n limit] [-i idx]             co-change + hist tokens + recent commits\n\
         zincos init <claude|gemini|vibe|codex|agents|...> [--print]  agent instruction snippet\n\
         zincos serve [-i idx] --stdio|--sock p|--batch f       RAM-resident JSONL server\n\
         zincos mcp [-i idx]                                    MCP JSON-RPC 2.0 server (stdio)\n\
         zincos eval <cases.jsonl> [-i idx]                     local localization benchmark\n\
         zincos s [-i idx] [--json] | gain                      stats / token savings\n\
         zincos doctor [-i idx] [--json]                       is this install able to answer?\n\
         zincos watch [dir] [-o idx] [--interval ms] [--once]  keep the index current while editing\n\
         \n\
         First turn in an unfamiliar repository: `zincos doctor`, then `zincos m`, then\n\
         `zincos loc \"<task>\"` or `zincos brief \"<task>\"`.\n\
         `zincos help <cmd>` and `zincos <cmd> --help` print the flags of one command.\n\
         Exit codes: 0 answered, 1 nothing matched, 2 usage error."
    );
}
