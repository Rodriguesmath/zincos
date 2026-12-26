use crate::tools;
use std::fs;
use std::path::Path;
use std::time::Instant;

pub(crate) fn cmd_init(target: &str, print_only: bool) -> Result<String, String> {
    let file = match target {
        "claude" => "CLAUDE.md",
        "gemini" => "GEMINI.md",
        _ => return Err("usage: zincos init claude|gemini [--print]".to_string()),
    };
    const SNIPPET: &str = "\n<!-- zincos -->\n\
## Code Navigation (Zincos)\n\
Prefer `zincos` to cut token usage:\n\
- `zincos b .` builds the index under `.git/zincos/idx` (incremental + co-change history).\n\
- `zincos brief \"<goal>\" -b 1500` one-shot briefing (loc + lean slice + sig) to cut turns.\n\
- `zincos loc \"<goal>\" [-i idx] [-n 5]` localizes files and ranked symbols.\n\
- **Skip `zincos loc`/`brief` if the prompt/traceback already gives an exact `file:line`** — jump straight to that slice to avoid extra turns.\n\
- For giant files (>1,000 lines), use `zincos sig --compact <file>` or `zincos x <file:sym> --lean` before paging (supports `Type::method`, `Class.method`, `[kind:]sym[@line][#occ]`, and `--file <p> --sym <s>`).\n\
- `zincos sig <file>` shows signatures without bodies (Rust `impl`, C/C++ `.h`/`.hpp` typedefs & prototypes).\n\
- `zincos f [--hidden] [-a|--all] [--glob pat] <pat> [dir ...]` finds repo-relative file paths; `zincos g [-l|-c|-w|-s|-a|-E|--no-trunc|--code|--hidden] [-C n] [--glob p] <pat> [dir ...]` searches literals or bounded regex (`(...)`/`(?:...)`/`{m,n}`/`\\b`).\n\
- If `loc` prints `-- low conf`, fall back to `zincos g`.\n\
<!-- /zincos -->\n";
    if print_only {
        return Ok(SNIPPET.trim_start().to_string());
    }
    let path = Path::new(file);
    let existing = fs::read_to_string(path).unwrap_or_default();
    if existing.contains("<!-- zincos -->") {
        return Ok(format!("{file}: already initialized\n"));
    }
    let updated = format!("{existing}{SNIPPET}");
    fs::write(path, updated).map_err(|e| format!("write {file}: {e}"))?;
    Ok(format!("{file}: updated\n"))
}

/// Minimal JSON string extractor for `zincos eval` JSONL lines (`{"q":"...","gold":["..."]}`).
pub(crate) fn extract_json_str(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = line.find(&needle)?;
    let rest = line[pos + needle.len()..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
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
    let Some(pos) = line.find(&needle) else { return Vec::new() };
    let Some(rest) = line[pos + needle.len()..].trim_start().strip_prefix(':').map(str::trim_start) else { return Vec::new() };
    let Some(inner) = rest.strip_prefix('[').and_then(|s| s.split(']').next()) else { return Vec::new() };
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
    let raw = fs::read_to_string(cases_path).map_err(|e| format!("read {}: {e}", cases_path.display()))?;
    let opts = tools::LocOpts::default();
    let (mut n, mut a1, mut a5, mut a10) = (0usize, 0usize, 0usize, 0usize);
    let (mut mrr, mut tot_ms) = (0.0f64, 0.0f64);
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let Some(q) = extract_json_str(t, "q") else { continue };
        let gold = extract_json_arr(t, "gold");
        if gold.is_empty() {
            continue;
        }
        let t0 = Instant::now();
        let out = tools::cmd_loc(&q, idx_path, 10, true, &opts)?;
        tot_ms += t0.elapsed().as_secs_f64() * 1000.0;
        let preds: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty() && *l != "0hit").collect();
        n += 1;
        if let Some(pos) = preds.iter().position(|p| gold.iter().any(|g| g == p)) {
            let rank = pos + 1;
            if rank <= 1 { a1 += 1; }
            if rank <= 5 { a5 += 1; }
            if rank <= 10 { a10 += 1; }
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
         zincos cf <target> [-d depth] [-i idx]                 counterfactual blast radius + blind spots\n\
         zincos temporal <path> [-n limit] [-i idx]             co-change + hist tokens + recent commits\n\
         zincos init claude|gemini [--print]                    agent instruction snippet\n\
         zincos serve [-i idx] --stdio|--sock p|--batch f       RAM-resident JSONL server\n\
         zincos mcp [-i idx]                                    MCP JSON-RPC 2.0 server (stdio)\n\
         zincos eval <cases.jsonl> [-i idx]                     local localization benchmark\n\
         zincos s [-i idx] [--json] | gain                      stats / token savings"
    );
}

