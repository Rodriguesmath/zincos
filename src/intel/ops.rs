use crate::dsl::split_ident_tokens;
use crate::graph::{from_b36, to_b36, Graph, Kind, Op};
use crate::scan::{detect_lang_pub, extract_def_pub};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::Path;

/// `zincos sim <symbol_or_term> [-i idx] [-n limit]` — RepoFuse analogy finder.
pub fn cmd_sim(query: &str, idx_path: &Path, limit: usize) -> Result<String, String> {
    let g = Graph::load(idx_path).map_err(|e| crate::tools::index_load_error(idx_path, &e))?;
    let q_toks: HashSet<String> = split_ident_tokens(query)
        .into_iter()
        .filter(|t| t.len() >= 2)
        .collect();
    if q_toks.is_empty() {
        return Ok("0sim\n".to_string());
    }
    let anchor_kind = g
        .nodes
        .iter()
        .find(|n| n.name.eq_ignore_ascii_case(query))
        .map(|n| n.kind);

    let mut scored: Vec<(u32, f32)> = Vec::new();
    for node in &g.nodes {
        if g.is_noise_node(node.id) || node.name.eq_ignore_ascii_case(query) {
            continue;
        }
        let n_toks: HashSet<String> = split_ident_tokens(&node.name)
            .into_iter()
            .filter(|t| t.len() >= 2)
            .collect();
        if n_toks.is_empty() {
            continue;
        }
        let inter = q_toks.intersection(&n_toks).count() as f32;
        if inter == 0.0 {
            continue;
        }
        let union = q_toks.union(&n_toks).count() as f32;
        let mut score = inter / union;
        if anchor_kind == Some(node.kind) {
            score += 0.2;
        }
        scored.push((node.id, score));
    }
    if scored.is_empty() {
        return Ok("0sim\n".to_string());
    }
    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(g.degree(b.0).cmp(&g.degree(a.0)))
    });
    scored.truncate(limit.clamp(1, 20));
    let mut out = String::new();
    for (id, sc) in scored {
        let n = &g.nodes[id as usize];
        out.push_str(&format!(
            "{}:{}:{}@{}#{} ({:.2})\n",
            to_b36(id),
            n.kind.as_char(),
            n.name,
            n.path,
            n.line,
            sc
        ));
    }
    Ok(out)
}

pub(super) fn read_input_opt(path: Option<&str>) -> Result<String, String> {
    if let Some(p) = path {
        return fs::read_to_string(p).map_err(|e| format!("read:{e}"));
    }
    let mut buf = String::new();
    io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| format!("stdin:{e}"))?;
    Ok(buf)
}

pub(super) fn extract_trace_frames(text: &str) -> Vec<(String, u32)> {
    let mut frames = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        // Python: File "path/to/file.py", line 42
        if let Some(rest) = t.strip_prefix("File \"") {
            if let Some((fp, after)) = rest.split_once("\", line ") {
                let num_s: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
                if let Ok(ln) = num_s.parse::<u32>() {
                    frames.push((fp.replace('\\', "/"), ln));
                    continue;
                }
            }
        }
        // Generic JS/TS/Rust/Go: path/file.ext:42(:col)
        for token in
            t.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | '\'' | '"'))
        {
            if let Some((fp, rest)) = token.split_once(':') {
                if fp.contains('.') && (fp.contains('/') || fp.contains('\\')) {
                    let num_s: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
                    if let Ok(ln) = num_s.parse::<u32>() {
                        if ln > 0 {
                            frames.push((fp.replace('\\', "/"), ln));
                        }
                    }
                }
            }
        }
    }
    frames
}

/// `zincos trace [file] [-i idx]` — AutoCodeRover/DARS stacktrace-to-graph mapping.
/// The symbol a line is *inside*, not merely the last declaration above it.
///
/// A frame at `src/grep/mod.rs:412` was reported as `C:WorkState@391` -- a struct declared
/// inside the function that the frame is actually in -- because the nearest preceding
/// declaration was taken as the answer. The span decides: the nearest preceding symbol
/// whose body still contains the line.
fn frame_symbol_desc(g: &Graph, repo_root: &Path, path: &str, ln: u32) -> Option<String> {
    let mut syms: Vec<&crate::graph::Node> = g
        .nodes
        .iter()
        .filter(|n| n.path == path && n.kind != Kind::File && n.line <= ln)
        .collect();
    if syms.is_empty() {
        return None;
    }
    syms.sort_by_key(|n| std::cmp::Reverse(n.line));
    let abs = repo_root.join(path);
    let raw = fs::read_to_string(&abs).ok();
    let lines: Vec<&str> = raw
        .as_deref()
        .map(|r| r.lines().collect())
        .unwrap_or_default();
    let lang = crate::scan::detect_lang_pub(&abs);
    for node in syms.iter().take(8) {
        let contains = if lines.is_empty() {
            node.line == ln
        } else {
            let span = crate::tools::compute_symbol_span(&lines, lang, node.line as usize);
            span.declaration_end as u32 >= ln && node.line <= ln
        };
        if contains {
            return Some(format!(
                "{}:{}@{}",
                node.kind.as_char(),
                node.name,
                node.line
            ));
        }
    }
    // The frame is not inside any indexed definition, so the nearest one above is a landmark
    // and not an answer: `f:add@1` for a line ten lines below `add` reads as "this frame is in
    // add", which is the one thing the index knows to be false (Rust test functions are
    // skipped on purpose, so a failing `tests::adds` has no symbol of its own here).
    syms.first()
        .map(|s| format!("~{}:{}@{}", s.kind.as_char(), s.name, s.line))
}

pub fn cmd_trace(input_path: Option<&str>, idx_path: &Path) -> Result<String, String> {
    let raw = read_input_opt(input_path)?;
    let g = Graph::load(idx_path).map_err(|e| crate::tools::index_load_error(idx_path, &e))?;
    let frames = extract_trace_frames(&raw);
    if frames.is_empty() {
        return Ok("0frame\n".to_string());
    }
    let mut seen = HashSet::new();
    let mut out = String::new();
    let mut marked = false;
    for (fp, ln) in frames {
        // Match by exact or suffix path against graph file nodes
        let matched_file = g.nodes.iter().find(|n| {
            n.kind == Kind::File && (fp == n.path || fp.ends_with(&format!("/{}", n.path)))
        });
        let Some(fnode) = matched_file else { continue };
        let key = (fnode.id, ln);
        if !seen.insert(key) {
            continue;
        }
        let repo_root = crate::security::infer_repo_root_or_cwd(idx_path);
        let sym_desc = frame_symbol_desc(&g, &repo_root, &fnode.path, ln)
            .unwrap_or_else(|| "file".to_string());
        marked |= sym_desc.starts_with('~');
        let mut callers = Vec::new();
        for &(op, src) in g.in_adj[fnode.id as usize].iter().take(4) {
            if matches!(op, Op::Import | Op::Call) {
                callers.push(to_b36(src).to_string());
            }
        }
        if callers.is_empty() {
            out.push_str(&format!("{}#{} -> {sym_desc}\n", fnode.path, ln));
        } else {
            out.push_str(&format!(
                "{}#{} -> {sym_desc} <{}\n",
                fnode.path,
                ln,
                callers.join(",")
            ));
        }
        if seen.len() >= 15 {
            break;
        }
    }
    if out.is_empty() {
        return Ok("0match\n".to_string());
    }
    if marked {
        out.push_str(LANDMARK_LEGEND);
    }
    Ok(out)
}

/// A `~` in a trace line is a landmark, not an answer, and the reader has to know which.
const LANDMARK_LEGEND: &str = "-- `~` marks a landmark: the line is outside that definition, the name is the nearest above.\n";

pub(super) fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.next() == Some('[') {
                for ch in chars.by_ref() {
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

pub(super) fn is_ext_frame(line: &str) -> bool {
    line.contains("node_modules/")
        || line.contains("site-packages/")
        || line.contains("dist-packages/")
        || line.contains("<frozen ")
        || line.contains("/usr/lib")
        || line.contains(".cargo/registry/")
        || line.contains("/rustc/")
        || line.contains("/go/pkg/mod/")
        || line.contains("/go/src/")
}

/// `zincos log [file] [-n max_lines]` — SWE-Pruner Pro log/stacktrace compressor.
pub fn cmd_log(input_path: Option<&str>, max_lines: usize) -> Result<String, String> {
    let raw = read_input_opt(input_path)?;
    let mut out = String::new();
    let mut prev: Option<String> = None;
    let mut rep = 0usize;
    let mut ext_skipped = 0usize;
    let mut emitted = 0usize;

    for raw_line in raw.lines() {
        let clean = strip_ansi(raw_line);
        let t = clean.trim_end();
        if t.trim().is_empty() {
            continue;
        }
        if is_build_progress(t) {
            continue;
        }
        if is_ext_frame(t) {
            ext_skipped += 1;
            continue;
        }
        if ext_skipped > 0 {
            if rep > 0 {
                out.push_str(&format!("  [x{}]\n", rep + 1));
                rep = 0;
                prev = None;
            }
            if emitted < max_lines {
                out.push_str(&format!("...[+{ext_skipped} ext]\n"));
                emitted += 1;
            }
            ext_skipped = 0;
        }
        if prev.as_deref() == Some(t) {
            rep += 1;
            continue;
        }
        if rep > 0 {
            out.push_str(&format!("  [x{}]\n", rep + 1));
            rep = 0;
        }
        if emitted >= max_lines {
            out.push_str("...\n");
            break;
        }
        prev = Some(t.to_string());
        let snip: String = t.chars().take(160).collect();
        out.push_str(&snip);
        out.push('\n');
        emitted += 1;
    }
    if ext_skipped > 0 && emitted < max_lines {
        out.push_str(&format!("...[+{ext_skipped} ext]\n"));
    }
    if rep > 0 {
        out.push_str(&format!("  [x{}]\n", rep + 1));
    }
    crate::tools::log_gain("log", raw.len(), out.len());
    Ok(out)
}

/// Helper used by tools::cmd_map for density ranking (LongCodeZip value/cost).
///
/// Returns `(value, defs, names)`: the value of every definition weighted by [`sym_tier`], how
/// many definitions the file has, and the few names worth printing for it.
pub fn file_value_density(path: &Path) -> (usize, usize, Vec<String>) {
    let Ok(content) = fs::read_to_string(path) else {
        return (0, 1, Vec::new());
    };
    let bytes = content.len().max(1);
    let Some(lang) = detect_lang_pub(path) else {
        return (0, bytes, Vec::new());
    };
    let mut scored: Vec<(u32, String)> = Vec::new();
    let mut score = 0usize;
    for line in content.lines() {
        let Some((_k, name, mut is_exp)) = extract_def_pub(line, lang) else {
            continue;
        };
        // Python has no `pub`; its convention is the leading underscore.
        if lang == crate::scan::Lang::Py {
            is_exp = !name.starts_with('_');
        }
        let tier = sym_tier(line, &name, is_exp);
        score += tier as usize;
        scored.push((tier, name));
    }
    // A map row is a table of contents, not a dump. The names that survive are the ones
    // that carry information about the file: `is_noise_path` says where you are, `fmt`
    // says nothing because every type has one.
    let mut order: Vec<usize> = (0..scored.len()).collect();
    order.sort_by(|&a, &b| scored[b].0.cmp(&scored[a].0).then(a.cmp(&b)));
    let defs = scored.len();
    let syms = order
        .into_iter()
        .take(MAX_MAP_SYMS)
        .map(|i| std::mem::take(&mut scored[i].1))
        .collect();
    let _ = bytes;
    (score, defs, syms)
}

const MAX_MAP_SYMS: usize = 6;

/// How much a single definition line says about the file that holds it.
///
/// Three cheap signals, no stoplist: an exported item beats a private one; a name made of
/// several words beats a one-word name (`code_token_density` vs `fmt`); and a line indented
/// under an `impl` is a member of something already named above it, so it is narrower than a
/// module-level item.
fn sym_tier(line: &str, name: &str, is_exp: bool) -> u32 {
    let words = name.split('_').filter(|w| !w.is_empty()).count().max(1);
    let mut tier: u32 = if is_exp { 3 } else { 1 };
    if line.starts_with([' ', '\t']) {
        tier = tier.saturating_sub(2).max(1);
    }
    tier + (words.min(3) as u32 - 1) * 2
}

/// `zincos anchor <file:line|file:sym>` — minimal unique contiguous block for 1st-try edits.
/// `anchor <sym>`: a bare symbol is what a caller has after `brief`, so resolve it through
/// the index the way `x` does instead of answering with a usage line for a form it can
/// already understand.
pub fn cmd_anchor_resolved(spec: &str, idx_path: &Path) -> Result<String, String> {
    if !spec.is_empty() && !spec.contains(['/', ':', '.', '\\']) {
        if let Some((path, name)) = resolve_bare_symbol(spec, idx_path)? {
            return cmd_anchor(&format!("{path}:{name}"));
        }
    }
    if !spec.is_empty() && !spec.contains(['/', ':', '.', '\\']) {
        // A bare name is a symbol: the usage line for a form this function already
        // understands tells the caller nothing. Name the actual obstacle.
        return Err(if idx_path.is_file() {
            format!("{spec}: nothing with that name in the index (pass the path, or spell it <file>:<sym>)")
        } else {
            format!(
                "{spec}: no index to resolve a bare symbol against (run `zincos b .`, pass `-i <idx>`, or spell it <file>:<sym>)"
            )
        });
    }
    cmd_anchor(spec)
}

fn resolve_bare_symbol(name: &str, idx_path: &Path) -> Result<Option<(String, String)>, String> {
    let Ok(g) = Graph::load(idx_path) else {
        // No index is not an error here: the spec may still be a path that needs no index.
        return Ok(None);
    };
    if let Some(id) = from_b36(name) {
        if let Some(n) = g.nodes.get(id as usize) {
            if n.kind != Kind::File {
                return Ok(Some((n.path.clone(), n.name.clone())));
            }
        }
    }
    let hits: Vec<&crate::graph::Node> = g
        .nodes
        .iter()
        .filter(|n| n.kind != Kind::File && n.name == name)
        .collect();
    match hits.len() {
        0 => Ok(None),
        1 => Ok(Some((hits[0].path.clone(), hits[0].name.clone()))),
        // `path:name` is no help when the definitions share a file (`from_u8` appears
        // five times in one file); a line always names one.
        n => Err(format!(
            "{name} is defined {n} times; name one by line: {}",
            hits.iter()
                .take(6)
                .map(|h| format!("{}:{}", h.path, h.line))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

pub fn cmd_anchor(spec: &str) -> Result<String, String> {
    let parsed = crate::tools::parse_target_spec(spec, None)
        .map_err(|_| "usage: zincos anchor <file:line|file:sym|sym>".to_string())?;
    let p = Path::new(&parsed.path);
    if !p.is_file() {
        return Err(format!("not found: {}", parsed.path));
    }
    let raw = fs::read_to_string(p).map_err(|e| format!("read:{e}"))?;
    let lines: Vec<&str> = raw.lines().collect();
    if lines.is_empty() {
        return Err("empty file".to_string());
    }
    let target_line = match parsed.selector {
        crate::tools::TargetSelector::Line(ln) => ln,
        crate::tools::TargetSelector::LineRange(a, _) => a,
        crate::tools::TargetSelector::Symbol {
            qualified_symbol,
            kind,
            occurrence,
            line_hint,
        } => {
            crate::tools::resolve_file_symbol(
                p,
                &raw,
                &qualified_symbol,
                kind,
                occurrence,
                line_hint,
            )?
            .line
        }
    };
    if target_line == 0 || target_line > lines.len() {
        // The same rule `x` follows: a range error names the length, so the caller can
        // retry against a fact instead of a guess.
        return Err(format!(
            "line {target_line} out of range (file has {} lines)",
            lines.len()
        ));
    }
    let center = target_line - 1;
    let mut s = center;
    let mut e = center;
    for radius in 0..=6usize {
        s = center.saturating_sub(radius);
        e = (center + radius).min(lines.len() - 1);
        let cand = lines[s..=e].join("\n");
        let occ = raw.matches(&cand).count();
        if occ == 1 {
            return Ok(format!(
                "{}#{}-{} [unique: this text occurs once in the file, use it verbatim as the anchor]\n{}\n",
                crate::tools::display_path(p),
                s + 1,
                e + 1,
                cand
            ));
        }
    }
    let cand = lines[s..=e].join("\n");
    Ok(format!(
        "{}#{}-{} [ambiguous: this text occurs more than once even at 7 lines; widen the range]\n{}\n",
        crate::tools::display_path(p),
        s + 1,
        e + 1,
        cand
    ))
}

/// `zincos mem [add <err> <fix> | clear | <query>]` — opt-in Reflexion episodic memory (.zincos/mem.tsv).
pub fn cmd_mem(args: &[String], mem_path: &Path) -> Result<String, String> {
    if args.is_empty() || (args[0] != "add" && args[0] != "clear") {
        let Ok(raw) = fs::read_to_string(mem_path) else {
            return Ok("mem:empty\n".to_string());
        };
        // `mem q "<term>"` is the documented recall form, and `q` was read as the needle:
        // the search looked for the letter `q` in every line, so recall answered `0hit`
        // for a store that held the answer. The term is what follows the verb, and every
        // word of it has to appear -- a single literal substring asked the caller to guess
        // the exact spacing of a line they wrote in another session.
        let needle: Option<String> = match args.first().map(String::as_str) {
            Some("q") | Some("query") => args.get(1).map(|s| s.to_lowercase()),
            Some(t) => Some(t.to_lowercase()),
            None => None,
        };
        let words: Vec<&str> = needle.as_deref().unwrap_or("").split_whitespace().collect();
        let mut out = String::new();
        for line in raw.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let lower = line.to_lowercase();
            if !words.iter().all(|w| lower.contains(w)) {
                continue;
            }
            out.push_str(line);
            out.push('\n');
        }
        return Ok(if out.is_empty() {
            "mem:0hit\n".to_string()
        } else {
            out
        });
    }
    if args[0] == "clear" {
        let _ = fs::remove_file(mem_path);
        return Ok("mem:cleared\n".to_string());
    }
    // add <err> <fix>
    if args.len() < 3 {
        return Err("usage: zincos mem add \"<err>\" \"<fix>\"".to_string());
    }
    if let Some(parent) = mem_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let err_s = args[1].replace(['\t', '\n'], " ");
    let fix_s = args[2].replace(['\t', '\n'], " ");
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(mem_path)
        .map_err(|e| format!("mem:{e}"))?;
    use std::io::Write;
    writeln!(f, "{err_s}\t->\t{fix_s}").map_err(|e| format!("mem:{e}"))?;
    Ok("mem:ok\n".to_string())
}

/// `zincos check [-i idx] -- <cmd...>` — RefineCoder closed-loop verify (OK=2 tok, FAIL=log+trace).
pub fn cmd_check(idx_path: &Path, cmd_argv: &[String]) -> Result<(bool, String), String> {
    if cmd_argv.is_empty() {
        return Err("usage: zincos check [-i idx] -- <cmd...>".to_string());
    }
    let output = std::process::Command::new(&cmd_argv[0])
        .args(&cmd_argv[1..])
        .output()
        .map_err(|e| format!("exec:{e}"))?;
    if output.status.success() {
        return Ok((true, "OK\n".to_string()));
    }
    let mut combined = String::from_utf8_lossy(&output.stdout).to_string();
    let err_s = String::from_utf8_lossy(&output.stderr);
    if !err_s.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&err_s);
    }
    let code = output.status.code().unwrap_or(-1);
    let mut out = format!("FAIL rc={code}\n");
    out.push_str(&compact_log_str(&combined, 40));
    if idx_path.is_file() {
        if let Ok(tr) = trace_str(&combined, idx_path) {
            if tr != "0frame\n" && tr != "0match\n" {
                out.push_str("TRACE:\n");
                out.push_str(&tr);
            }
        }
    }
    Ok((false, out))
}

/// A failing output the caller already has: no command is run on their behalf, which is
/// why this is the shape the MCP server exposes instead of `check`. It answers what
/// `check` answers after running the command -- the compact log, then the graph's reading
/// of the frames.
pub fn cmd_diagnose(raw: &str, idx_path: &Path, max_lines: usize) -> String {
    let mut out = compact_log_str(raw, max_lines);
    if idx_path.is_file() {
        if let Ok(tr) = trace_str(raw, idx_path) {
            if tr != "0frame\n" && tr != "0match\n" {
                out.push_str("TRACE:\n");
                out.push_str(&tr);
            }
        }
    }
    out
}

/// Toolchain progress that says nothing about why a run failed.
///
/// `Compiling`, `Finished` and `Running unittests` open every cargo run, pass or fail, so in a
/// failure report they are the lines a caller scrolls past. The advisory `RUST_BACKTRACE=1` note
/// only appears when backtraces are off, which is the default for every run that prints it.
fn is_build_progress(t: &str) -> bool {
    let t = t.trim_start();
    t.starts_with("Compiling ")
        || t.starts_with("Finished ")
        || t.starts_with("Running unittests")
        || t.starts_with("Running Doc-tests")
        || t.starts_with("Blocking waiting")
        || t.starts_with("note: run with `RUST_BACKTRACE=1`")
}

pub(super) fn compact_log_str(raw: &str, max_lines: usize) -> String {
    let mut out = String::new();
    let mut prev: Option<String> = None;
    let mut rep = 0usize;
    let mut ext_skipped = 0usize;
    let mut emitted = 0usize;
    for raw_line in raw.lines() {
        let clean = strip_ansi(raw_line);
        let t = clean.trim_end();
        if t.trim().is_empty() {
            continue;
        }
        if is_build_progress(t) {
            continue;
        }
        if is_ext_frame(t) {
            ext_skipped += 1;
            continue;
        }
        if ext_skipped > 0 {
            if rep > 0 {
                out.push_str(&format!("  [x{}]\n", rep + 1));
                rep = 0;
                prev = None;
            }
            if emitted < max_lines {
                out.push_str(&format!("...[+{ext_skipped} ext]\n"));
                emitted += 1;
            }
            ext_skipped = 0;
        }
        if prev.as_deref() == Some(t) {
            rep += 1;
            continue;
        }
        if rep > 0 {
            out.push_str(&format!("  [x{}]\n", rep + 1));
            rep = 0;
        }
        if emitted >= max_lines {
            out.push_str("...\n");
            break;
        }
        prev = Some(t.to_string());
        let snip: String = t.chars().take(160).collect();
        out.push_str(&snip);
        out.push('\n');
        emitted += 1;
    }
    if rep > 0 {
        out.push_str(&format!("  [x{}]\n", rep + 1));
    }
    if ext_skipped > 0 && emitted < max_lines {
        out.push_str(&format!("...[+{ext_skipped} ext]\n"));
    }
    out
}

pub fn trace_str(raw: &str, idx_path: &Path) -> Result<String, String> {
    let g = Graph::load(idx_path).map_err(|e| crate::tools::index_load_error(idx_path, &e))?;
    let frames = extract_trace_frames(raw);
    if frames.is_empty() {
        return Ok("0frame\n".to_string());
    }
    let mut seen = HashSet::new();
    let mut out = String::new();
    let mut marked = false;
    for (fp, ln) in frames {
        let matched_file = g.nodes.iter().find(|n| {
            n.kind == Kind::File && (fp == n.path || fp.ends_with(&format!("/{}", n.path)))
        });
        let Some(fnode) = matched_file else { continue };
        if !seen.insert((fnode.id, ln)) {
            continue;
        }
        let repo_root = crate::security::infer_repo_root_or_cwd(idx_path);
        let sym_desc = frame_symbol_desc(&g, &repo_root, &fnode.path, ln)
            .unwrap_or_else(|| "file".to_string());
        marked |= sym_desc.starts_with('~');
        let mut callers = Vec::new();
        for &(op, src) in g.in_adj[fnode.id as usize].iter().take(4) {
            if matches!(op, Op::Import | Op::Call) {
                callers.push(to_b36(src));
            }
        }
        if callers.is_empty() {
            out.push_str(&format!("{}#{} -> {sym_desc}\n", fnode.path, ln));
        } else {
            out.push_str(&format!(
                "{}#{} -> {sym_desc} <{}\n",
                fnode.path,
                ln,
                callers.join(",")
            ));
        }
        if seen.len() >= 10 {
            break;
        }
    }
    if out.is_empty() {
        return Ok("0match\n".to_string());
    }
    if marked {
        out.push_str(LANDMARK_LEGEND);
    }
    Ok(out)
}

/// LightRAG-style fast mtime manifest check so unchanged repos skip rescanning completely.
pub fn compute_manifest(root: &Path) -> String {
    let mut entries = Vec::new();
    let ignored = crate::scan::load_simple_gitignore(root);
    collect_mtimes(root, root, &ignored, &mut entries);
    entries.sort();
    entries.join("\n")
}

pub(super) fn collect_mtimes(root: &Path, dir: &Path, ignored: &[String], out: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let rel = p
            .strip_prefix(root)
            .unwrap_or(&p)
            .to_string_lossy()
            .replace('\\', "/");
        if crate::scan::is_gitignored(ignored, name, &rel) {
            continue;
        }
        if p.is_dir() {
            if crate::scan::is_skipped_dir(name)
                || name.starts_with('.')
                || crate::scan::is_venv_dir(&p)
            {
                continue;
            }
            collect_mtimes(root, &p, ignored, out);
        } else if detect_lang_pub(&p).is_some() {
            if let Ok(meta) = fs::metadata(&p) {
                let mt = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                out.push(format!("{rel}\t{mt}\t{}", meta.len()));
            }
        }
    }
}
