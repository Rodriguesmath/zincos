use crate::graph::{from_b36, Graph};
use crate::scan::{detect_lang_pub, extract_def_pub, is_skipped_dir, Lang};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::Command;

const MAX_GREP_FILES: usize = 3000;
const MAX_GREP_HITS_PER_FILE: usize = 6;
const MAX_GREP_TOTAL_FILES: usize = 25;
const MAX_DIFF_LINES: usize = 160;
const MAX_EXTRACT_LINES: usize = 120;

fn gain_path() -> Option<std::path::PathBuf> {
    if env::var_os("ZINCOS_NO_GAIN").is_some() {
        return None;
    }
    let home = env::var_os("HOME")?;
    Some(Path::new(&home).join(".zincos").join("gain.tsv"))
}

pub fn log_gain(op: &str, raw_bytes: usize, out_bytes: usize) {
    if raw_bytes <= out_bytes || out_bytes == 0 {
        return;
    }
    let Some(path) = gain_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{op}\t{raw_bytes}\t{out_bytes}");
    }
}

pub fn show_gain() -> String {
    let Some(path) = gain_path() else {
        return "gain:disabled\n".to_string();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return "gain:empty\n".to_string();
    };
    let mut tot_raw = 0u64;
    let mut tot_out = 0u64;
    let mut ops: std::collections::BTreeMap<String, (u64, u64, u64)> = Default::default();
    for line in raw.lines() {
        let mut parts = line.split('\t');
        let (Some(op), Some(r), Some(o)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if let (Ok(rb), Ok(ob)) = (r.parse::<u64>(), o.parse::<u64>()) {
            tot_raw += rb;
            tot_out += ob;
            let e = ops.entry(op.to_string()).or_insert((0, 0, 0));
            e.0 += 1;
            e.1 += rb;
            e.2 += ob;
        }
    }
    if tot_raw == 0 {
        return "gain:empty\n".to_string();
    }
    let pct = 100.0 * (tot_raw as f64 - tot_out as f64) / tot_raw as f64;
    let mut out = format!(
        "TOT raw={}B out={}B saved={:.1}% (~{} tok)\n",
        tot_raw,
        tot_out,
        pct,
        (tot_raw.saturating_sub(tot_out)) / 4
    );
    for (op, (n, r, o)) in ops {
        let p = 100.0 * (r as f64 - o as f64) / r as f64;
        out.push_str(&format!("{op} n={n} {r}->{o}B -{p:.1}%\n"));
    }
    out
}

/// `zincos m <file|dir> [limit] [-b tokens]` — instant symbol skeleton / budget-capped repo map.
pub fn cmd_map(target: &Path, limit: usize, budget_tokens: Option<usize>) -> Result<String, String> {
    let budget_bytes = budget_tokens.map(|t| t * 4);
    if target.is_file() {
        let raw = fs::read_to_string(target).map_err(|e| format!("read:{e}"))?;
        let Some(lang) = detect_lang_pub(target) else {
            let lines = raw.lines().count();
            return Ok(format!("{} {}L (no-lang)\n", target.display(), lines));
        };
        let mut out = format!("{} {}L\n", target.display(), raw.lines().count());
        let mut count = 0;
        for (idx, line) in raw.lines().enumerate() {
            if let Some((kind, name, is_exp)) = extract_def_pub(line, lang) {
                let mark = if is_exp { "*" } else { "" };
                let row = format!("L{}:{}:{mark}{name}\n", idx + 1, kind.as_char());
                if let Some(bb) = budget_bytes {
                    if out.len() + row.len() > bb {
                        out.push_str("...\n");
                        break;
                    }
                }
                out.push_str(&row);
                count += 1;
                if count >= limit {
                    out.push_str("...\n");
                    break;
                }
            }
        }
        log_gain("m", raw.len(), out.len());
        return Ok(out);
    }

    if target.is_dir() {
        let mut out = String::new();
        let mut files = Vec::new();
        collect_code_files(target, target, &mut files, MAX_GREP_FILES);
        let mut raw_bytes = 0usize;
        let mut shown = 0usize;
        for (rel, full) in &files {
            if shown >= limit {
                out.push_str(&format!("+{}\n", files.len() - shown));
                break;
            }
            let Ok(content) = fs::read_to_string(full) else { continue };
            raw_bytes += content.len();
            let Some(lang) = detect_lang_pub(full) else { continue };
            let mut syms = Vec::new();
            for line in content.lines() {
                if let Some((_k, name, is_exp)) = extract_def_pub(line, lang) {
                    if is_exp || syms.len() < 4 {
                        syms.push(name);
                    }
                    if syms.len() >= 6 {
                        break;
                    }
                }
            }
            let row = if syms.is_empty() {
                format!("{rel}\n")
            } else {
                format!("{rel}: {}\n", syms.join(","))
            };
            if let Some(bb) = budget_bytes {
                if out.len() + row.len() > bb {
                    out.push_str(&format!("+{}\n", files.len() - shown));
                    break;
                }
            }
            out.push_str(&row);
            shown += 1;
        }
        log_gain("m", raw_bytes, out.len());
        return Ok(out);
    }

    Err(format!("not found: {}", target.display()))
}

fn is_low_entropy_comment(trimmed: &str, lang: Option<Lang>) -> bool {
    if trimmed.is_empty() {
        return true;
    }
    let keep_tag = trimmed.contains("TODO")
        || trimmed.contains("FIXME")
        || trimmed.contains("NOTE")
        || trimmed.contains("SAFETY")
        || trimmed.contains("type: ignore")
        || trimmed.contains("noqa")
        || trimmed.contains("eslint-disable");
    if keep_tag {
        return false;
    }
    match lang {
        Some(Lang::Py) => trimmed.starts_with('#') && !trimmed.starts_with("#!"),
        Some(Lang::Md) => false,
        _ => trimmed.starts_with("//"),
    }
}

fn lean_line(line: &str) -> String {
    let spaces = line.bytes().take_while(|&b| b == b' ').count();
    let trimmed = &line[spaces..];
    // Compress 4-space indent -> 2-space indent (preserves nesting semantics at half the tokens)
    let new_spaces = if spaces >= 4 { spaces / 2 } else { spaces };
    let mut s = String::with_capacity(new_spaces + trimmed.len());
    for _ in 0..new_spaces {
        s.push(' ');
    }
    s.push_str(trimmed.trim_end());
    s
}

/// `zincos x <id|file:a-b|file:sym> [--lean] [--slice <var>]` — surgical slice / dependency slice extraction.
pub fn cmd_extract(spec: &str, idx_path: &Path, lean: bool, slice_var: Option<&str>) -> Result<String, String> {
    // 1. Node ID lookup in index (if spec looks like bare base36 id and index exists)
    if !spec.contains('/') && !spec.contains('.') && !spec.contains(':') {
        if let (Some(id), Ok(g)) = (from_b36(spec), Graph::load(idx_path)) {
            if (id as usize) < g.nodes.len() {
                let n = &g.nodes[id as usize];
                let p = Path::new(&n.path);
                if p.is_file() {
                    return extract_from_line(p, n.line as usize, &n.name, lean, slice_var);
                }
            }
        }
    }

    // 2. file:start-end or file:symbol
    let (file_s, sel) = spec
        .rsplit_once(':')
        .ok_or("usage: zincos x <id|file:a-b|file:sym> [--lean] [--slice <var>]")?;
    let p = Path::new(file_s);
    if !p.is_file() {
        return Err(format!("not found: {file_s}"));
    }

    if let Some((a_s, b_s)) = sel.split_once('-') {
        let a = a_s.parse::<usize>().map_err(|_| "bad start line")?;
        let b = b_s.parse::<usize>().map_err(|_| "bad end line")?;
        return extract_range(p, a, b, lean, slice_var);
    }
    if let Ok(line_no) = sel.parse::<usize>() {
        return extract_from_line(p, line_no, sel, lean, slice_var);
    }

    // Symbol name lookup inside file
    let raw = fs::read_to_string(p).map_err(|e| format!("read:{e}"))?;
    let lang = detect_lang_pub(p);
    for (idx, line) in raw.lines().enumerate() {
        if let Some(l) = lang {
            if let Some((_k, name, _e)) = extract_def_pub(line, l) {
                if name == sel {
                    return extract_from_line(p, idx + 1, sel, lean, slice_var);
                }
            }
        } else if line.contains(sel) {
            return extract_from_line(p, idx + 1, sel, lean, slice_var);
        }
    }
    Err(format!("symbol not found: {sel}"))
}

fn contains_ident(line: &str, ident: &str) -> bool {
    let mut start = 0usize;
    while let Some(pos) = line[start..].find(ident) {
        let abs = start + pos;
        let end = abs + ident.len();
        let before_ok = abs == 0
            || !line[..abs]
                .chars()
                .next_back()
                .map_or(false, |c| c.is_alphanumeric() || c == '_');
        let after_ok = end >= line.len()
            || !line[end..]
                .chars()
                .next()
                .map_or(false, |c| c.is_alphanumeric() || c == '_');
        if before_ok && after_ok {
            return true;
        }
        start = abs + ident.len().max(1);
    }
    false
}

/// Lightweight 1-hop taint/dependency slice inside an extracted block.
fn slice_lines(block: &[(usize, &str)], var: &str) -> Vec<(usize, String)> {
    use std::collections::HashSet;
    let mut tracked: HashSet<String> = HashSet::new();
    tracked.insert(var.to_string());
    let mut keep = Vec::new();
    for (pos, &(ln, text)) in block.iter().enumerate() {
        let t = text.trim();
        let hit = pos == 0 || t.starts_with("return ") || tracked.iter().any(|v| contains_ident(text, v));
        if hit {
            // Propagate simple LHS assignment `lhs = ... <tracked> ...`
            if let Some((lhs, rhs)) = t.split_once('=') {
                if !rhs.starts_with('=') && tracked.iter().any(|v| contains_ident(rhs, v)) {
                    let clean = lhs
                        .trim_start_matches("const ")
                        .trim_start_matches("let ")
                        .trim_start_matches("var ")
                        .trim_start_matches("mut ")
                        .split(':')
                        .next()
                        .unwrap_or("")
                        .trim();
                    if !clean.is_empty()
                        && clean.len() <= 32
                        && clean.chars().all(|c| c.is_alphanumeric() || c == '_')
                    {
                        tracked.insert(clean.to_string());
                    }
                }
            }
            keep.push((ln, text.to_string()));
        }
    }
    keep
}

fn extract_range(p: &Path, start: usize, end: usize, lean: bool, slice_var: Option<&str>) -> Result<String, String> {
    let raw = fs::read_to_string(p).map_err(|e| format!("read:{e}"))?;
    let lang = detect_lang_pub(p);
    let s = start.max(1);
    let e = end.max(s).min(s + MAX_EXTRACT_LINES - 1);
    let block: Vec<(usize, &str)> = raw
        .lines()
        .enumerate()
        .filter_map(|(i, l)| {
            let ln = i + 1;
            if ln >= s && ln <= e { Some((ln, l)) } else { None }
        })
        .collect();
    let tag = match (lean, slice_var) {
        (true, Some(v)) => format!(" [lean,slice:{v}]"),
        (false, Some(v)) => format!(" [slice:{v}]"),
        (true, None) => " [lean]".to_string(),
        (false, None) => String::new(),
    };
    let mut out = format!("{}#{s}-{e}{tag}\n", p.display());
    if let Some(v) = slice_var {
        for (ln, text) in slice_lines(&block, v) {
            if lean && is_low_entropy_comment(text.trim(), lang) {
                continue;
            }
            let rendered = if lean { lean_line(&text) } else { text };
            out.push_str(&format!("{ln}|{rendered}\n"));
        }
    } else {
        for (ln, text) in block {
            if lean && is_low_entropy_comment(text.trim(), lang) {
                continue;
            }
            let rendered = if lean { lean_line(text) } else { text.to_string() };
            out.push_str(&format!("{ln}|{rendered}\n"));
        }
    }
    log_gain("x", raw.len(), out.len());
    Ok(out)
}

fn extract_from_line(p: &Path, start_line: usize, label: &str, lean: bool, slice_var: Option<&str>) -> Result<String, String> {
    let raw = fs::read_to_string(p).map_err(|e| format!("read:{e}"))?;
    let lines: Vec<&str> = raw.lines().collect();
    if start_line == 0 || start_line > lines.len() {
        return Err("line out of range".to_string());
    }
    let idx0 = start_line - 1;
    let first = lines[idx0];
    let lang = detect_lang_pub(p);
    let mut end_idx = (idx0 + 1).min(lines.len());

    if matches!(lang, Some(Lang::Py)) {
        let base_indent = first.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        for (i, ln) in lines.iter().enumerate().skip(idx0 + 1) {
            if i - idx0 >= MAX_EXTRACT_LINES {
                break;
            }
            let t = ln.trim();
            if t.is_empty() {
                end_idx = i + 1;
                continue;
            }
            let indent = ln.chars().take_while(|c| *c == ' ' || *c == '\t').count();
            if indent <= base_indent {
                break;
            }
            end_idx = i + 1;
        }
    } else {
        // Brace-balanced block extraction (fallback: 30 lines)
        let mut depth: i32 = 0;
        let mut saw_brace = false;
        for (i, ln) in lines.iter().enumerate().skip(idx0) {
            if i - idx0 >= MAX_EXTRACT_LINES {
                end_idx = i;
                break;
            }
            for ch in ln.chars() {
                if ch == '{' {
                    depth += 1;
                    saw_brace = true;
                } else if ch == '}' {
                    depth -= 1;
                }
            }
            end_idx = i + 1;
            if saw_brace && depth <= 0 {
                break;
            }
            if !saw_brace && i - idx0 >= 25 {
                break;
            }
        }
    }

    let block: Vec<(usize, &str)> = lines
        .iter()
        .enumerate()
        .take(end_idx)
        .skip(idx0)
        .map(|(i, l)| (i + 1, *l))
        .collect();
    let tag = match (lean, slice_var) {
        (true, Some(v)) => format!(" [lean,slice:{v}]"),
        (false, Some(v)) => format!(" [slice:{v}]"),
        (true, None) => " [lean]".to_string(),
        (false, None) => String::new(),
    };
    let mut out = format!("{}#{start_line}-{} ({label}){tag}\n", p.display(), end_idx);
    if let Some(v) = slice_var {
        for (ln, text) in slice_lines(&block, v) {
            if lean && is_low_entropy_comment(text.trim(), lang) {
                continue;
            }
            let rendered = if lean { lean_line(&text) } else { text };
            out.push_str(&format!("{ln}|{rendered}\n"));
        }
    } else {
        for (ln, text) in block {
            if lean && is_low_entropy_comment(text.trim(), lang) {
                continue;
            }
            let rendered = if lean { lean_line(text) } else { text.to_string() };
            out.push_str(&format!("{ln}|{rendered}\n"));
        }
    }
    log_gain("x", raw.len(), out.len());
    Ok(out)
}

/// `zincos impact [-i idx] [git-diff-args...]` — change-impact analysis over git diff (CodePlan-style).
pub fn cmd_impact(idx_path: &Path, git_args: &[String]) -> Result<String, String> {
    let g = Graph::load(idx_path).map_err(|e| format!("load:{e}"))?;
    let mut cmd = Command::new("git");
    cmd.arg("diff").arg("--name-only").args(git_args);
    let output = cmd.output().map_err(|e| format!("git:{e}"))?;
    let raw = String::from_utf8_lossy(&output.stdout);
    let changed: Vec<String> = raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('\\', "/"))
        .collect();
    if changed.is_empty() {
        return Ok("0chg\n".to_string());
    }

    use std::collections::BTreeSet;
    let changed_set: BTreeSet<&str> = changed.iter().map(String::as_str).collect();
    let mut callers: BTreeSet<String> = BTreeSet::new();
    let mut tests: BTreeSet<String> = BTreeSet::new();
    let mut matched = 0usize;

    for node in &g.nodes {
        if node.kind == crate::graph::Kind::File && changed_set.contains(node.path.as_str()) {
            matched += 1;
            let (ids, _) = g.bfs(node.id, 2, false, 40);
            for cid in ids {
                let cn = &g.nodes[cid as usize];
                if changed_set.contains(cn.path.as_str()) {
                    continue;
                }
                let low = cn.path.to_lowercase();
                if low.contains(".test.") || low.contains(".spec.") || low.contains("test_") {
                    tests.insert(cn.path.clone());
                } else if !g.is_noise_node(cid) {
                    callers.insert(cn.path.clone());
                }
            }
        }
    }

    let mut out = format!("CHG:{} MATCH:{matched}\n", changed.len());
    if !callers.is_empty() {
        let list: Vec<&str> = callers.iter().take(20).map(String::as_str).collect();
        out.push_str(&format!("IMP:{}\n", list.join(" ")));
    }
    if !tests.is_empty() {
        let list: Vec<&str> = tests.iter().take(15).map(String::as_str).collect();
        out.push_str(&format!("TST:{}\n", list.join(" ")));
    }
    if callers.is_empty() && tests.is_empty() {
        out.push_str("IMP:0\n");
    }
    Ok(out)
}

/// `zincos g <pat> [dir]` — compact grouped search (replaces noisy grep -rn).
pub fn cmd_grep(pattern: &str, root: &Path) -> Result<String, String> {
    let needle = pattern.to_lowercase();
    let mut files = Vec::new();
    collect_code_files(root, root, &mut files, MAX_GREP_FILES);
    let mut out = String::new();
    let mut raw_est = 0usize;
    let mut matched_files = 0usize;
    let mut more_files = 0usize;

    for (rel, full) in files {
        let Ok(content) = fs::read_to_string(&full) else { continue };
        let mut hits = Vec::new();
        for (idx, line) in content.lines().enumerate() {
            if line.to_lowercase().contains(&needle) {
                raw_est += rel.len() + line.len() + 6;
                if hits.len() < MAX_GREP_HITS_PER_FILE {
                    let snip = line.trim().chars().take(72).collect::<String>();
                    hits.push(format!("  {}:{}", idx + 1, snip));
                }
            }
        }
        if !hits.is_empty() {
            if matched_files < MAX_GREP_TOTAL_FILES {
                out.push_str(&format!("{rel}\n"));
                for h in hits {
                    out.push_str(&h);
                    out.push('\n');
                }
            } else {
                more_files += 1;
            }
            matched_files += 1;
        }
    }
    if more_files > 0 {
        out.push_str(&format!("+{more_files}f\n"));
    }
    log_gain("g", raw_est, out.len());
    Ok(out)
}

/// `zincos d [git-diff-args...]` — ultra-compact git diff (-U1, stripped boilerplate headers).
pub fn cmd_diff(extra_args: &[String]) -> Result<String, String> {
    let mut raw_cmd = Command::new("git");
    raw_cmd.arg("diff").arg("--no-color").args(extra_args);
    let raw_out = raw_cmd.output().map_err(|e| format!("git:{e}"))?;
    let raw_str = String::from_utf8_lossy(&raw_out.stdout);

    let mut cmp_cmd = Command::new("git");
    cmp_cmd.arg("diff").arg("-U1").arg("--no-color").args(extra_args);
    let cmp_out = cmp_cmd.output().map_err(|e| format!("git:{e}"))?;
    let cmp_str = String::from_utf8_lossy(&cmp_out.stdout);

    let mut out = String::new();
    let mut lines_emitted = 0usize;
    let mut skipped = 0usize;
    for line in cmp_str.lines() {
        if line.starts_with("index ")
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("old mode")
            || line.starts_with("new mode")
        {
            continue;
        }
        let cleaned = if let Some(rest) = line.strip_prefix("diff --git ") {
            // Keep only destination path (b/...)
            match rest.rsplit_once(" b/") {
                Some((_, b)) => format!("@ {b}"),
                None => format!("@ {rest}"),
            }
        } else if line.starts_with("@@ ") {
            // Keep only new-file hunk line
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 {
                format!("@@ {}", parts[2])
            } else {
                line.to_string()
            }
        } else {
            line.to_string()
        };
        if lines_emitted < MAX_DIFF_LINES {
            out.push_str(&cleaned);
            out.push('\n');
            lines_emitted += 1;
        } else {
            skipped += 1;
        }
    }
    if skipped > 0 {
        out.push_str(&format!("+{skipped}L\n"));
    }
    log_gain("d", raw_str.len(), out.len());
    Ok(out)
}

fn collect_code_files(root: &Path, dir: &Path, out: &mut Vec<(String, std::path::PathBuf)>, max: usize) {
    if out.len() >= max {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut paths = Vec::new();
    for e in entries.flatten() {
        paths.push(e.path());
    }
    paths.sort();
    for p in paths {
        if out.len() >= max {
            return;
        }
        if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            if p.is_dir() {
                if is_skipped_dir(name) || name.starts_with('.') {
                    continue;
                }
                collect_code_files(root, &p, out, max);
            } else if detect_lang_pub(&p).is_some() {
                let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
                out.push((rel, p));
            }
        }
    }
}
