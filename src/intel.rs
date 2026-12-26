use crate::dsl::{bm25_scores, split_ident_tokens};
use crate::graph::{to_b36, Graph, Kind, Op};
use crate::scan::{detect_lang_pub, extract_def_pub, Lang};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::Path;

/// Extract 1-line signature at (file, 1-based line) without body.
pub fn one_line_sig(path: &Path, line_no: usize) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let lang = detect_lang_pub(path)?;
    let lines: Vec<&str> = raw.lines().collect();
    if line_no == 0 || line_no > lines.len() {
        return None;
    }
    let i = line_no - 1;
    let mut sig = lines[i].trim().to_string();
    let needs_close = match lang {
        Lang::Py => !sig.ends_with(':'),
        Lang::Md => false,
        _ => !sig.contains('{') && !sig.ends_with(';'),
    };
    if needs_close {
        let mut j = i;
        while j + 1 < lines.len() && j - i < 5 {
            j += 1;
            let next = lines[j].trim();
            if next.is_empty() {
                break;
            }
            sig.push(' ');
            sig.push_str(next);
            if (matches!(lang, Lang::Py) && next.ends_with(':'))
                || (!matches!(lang, Lang::Py) && (next.contains('{') || next.ends_with(';')))
            {
                break;
            }
        }
    }
    if !matches!(lang, Lang::Py | Lang::Md) {
        if let Some(b) = sig.find('{') {
            sig.truncate(b);
            sig = sig.trim_end().to_string();
        }
    }
    if sig.len() > 110 {
        sig.truncate(107);
        sig.push_str("...");
    }
    Some(sig)
}

/// Extract up to 2 invariant/decision comments (TODO/FIXME/SAFETY/NOTE) from a file.
fn decision_notes(path: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let t = line.trim();
        if t.contains("TODO") || t.contains("FIXME") || t.contains("SAFETY") || t.contains("NOTE:") {
            let snip: String = t.chars().take(90).collect();
            notes.push(format!("L{}:{snip}", idx + 1));
            if notes.len() >= 2 {
                break;
            }
        }
    }
    notes
}

fn load_seen(path: &Path) -> HashSet<String> {
    fs::read_to_string(path)
        .map(|s| s.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

fn save_seen(path: &Path, seen: &HashSet<String>) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut lines: Vec<&str> = seen.iter().map(String::as_str).collect();
    lines.sort();
    let _ = fs::write(path, lines.join("\n"));
}

fn snippet_calls_ident(snippet: &str, ident: &str) -> bool {
    if ident.is_empty() {
        return false;
    }
    let bytes = snippet.as_bytes();
    let pat = ident.as_bytes();
    let mut start = 0usize;
    while let Some(pos) = snippet[start..].find(ident) {
        let abs = start + pos;
        let prev_ok = abs == 0
            || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let end = abs + pat.len();
        if prev_ok {
            let mut j = end;
            while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'(' {
                return true;
            }
        }
        start = abs + pat.len();
    }
    false
}

/// CoCoMIC-style cross-file callee signatures scoped to calls present in `snippet` (or whole file if None).
pub fn deps_for_snippet(
    file_path: &Path,
    snippet: Option<&str>,
    idx_path: &Path,
    limit: usize,
    use_seen: bool,
) -> Option<String> {
    let g = Graph::load(idx_path).ok()?;
    let norm = file_path.to_string_lossy().replace('\\', "/");
    let fnode = g
        .nodes
        .iter()
        .find(|n| n.kind == Kind::File && (norm == n.path || norm.ends_with(&format!("/{}", n.path))))?;
    let seen_path = idx_path.parent().unwrap_or(Path::new(".zincos")).join("seen.txt");
    let mut session_seen = if use_seen { load_seen(&seen_path) } else { HashSet::new() };
    let mut lines = Vec::new();
    let mut seen = HashSet::new();
    for &(op, dst) in &g.out_adj[fnode.id as usize] {
        if op != Op::Call {
            continue;
        }
        let dn = &g.nodes[dst as usize];
        if dn.path == fnode.path || !seen.insert(dst) {
            continue;
        }
        if let Some(snip) = snippet {
            if !snippet_calls_ident(snip, &dn.name) {
                continue;
            }
        }
        let skey = format!("{}:{}", dn.path, dn.name);
        if use_seen && !session_seen.insert(skey) {
            continue;
        }
        let p = Path::new(&dn.path);
        let sig = if p.is_file() {
            one_line_sig(p, dn.line as usize).unwrap_or_else(|| dn.name.clone())
        } else {
            dn.name.clone()
        };
        lines.push(format!("  {}@{}#{} | {sig}", dn.name, dn.path, dn.line));
        if lines.len() >= limit {
            break;
        }
    }
    if use_seen {
        save_seen(&seen_path, &session_seen);
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!("DEPS:\n{}\n", lines.join("\n")))
}

/// CoCoMIC-style cross-file callee signatures for an extracted file.
#[allow(dead_code)]
pub fn deps_for_file(file_path: &Path, idx_path: &Path, limit: usize, use_seen: bool) -> Option<String> {
    deps_for_snippet(file_path, None, idx_path, limit, use_seen)
}

/// Lost-in-the-Middle U-shape ordering: best item at top, #2 at bottom, rest in middle.
fn u_shape_order<T>(items: Vec<T>) -> Vec<T> {
    if items.len() <= 2 {
        return items;
    }
    let mut iter = items.into_iter();
    let first = iter.next().unwrap();
    let second = iter.next().unwrap();
    let mut out = vec![first];
    out.extend(iter);
    out.push(second);
    out
}

/// RIG/SPADE: extract key build/test commands from Makefile, package.json, Cargo.toml, pyproject.toml.
pub fn project_targets(root: &Path) -> Vec<String> {
    let mut tgts = Vec::new();
    if let Ok(mk) = fs::read_to_string(root.join("Makefile")) {
        for line in mk.lines() {
            if let Some((name, _)) = line.split_once(':') {
                let t = name.trim();
                if matches!(t, "test" | "check" | "lint" | "build" | "format" | "frontend-test" | "backend-test") {
                    tgts.push(format!("make {t}"));
                }
            }
        }
    }
    for pkg in ["package.json", "frontend/package.json"] {
        if let Ok(raw) = fs::read_to_string(root.join(pkg)) {
            let mut in_scripts = false;
            for line in raw.lines() {
                let t = line.trim();
                if t.starts_with("\"scripts\"") {
                    in_scripts = true;
                    continue;
                }
                if in_scripts && t.starts_with('}') {
                    break;
                }
                if in_scripts {
                    if let Some((k, _)) = t.split_once(':') {
                        let key = k.trim().trim_matches('"');
                        if matches!(key, "test" | "lint" | "build" | "typecheck") {
                            let label = if pkg.starts_with("frontend/") {
                                format!("pnpm --dir frontend {key}")
                            } else {
                                format!("pnpm {key}")
                            };
                            if !tgts.contains(&label) {
                                tgts.push(label);
                            }
                        }
                    }
                }
            }
        }
    }
    if root.join("Cargo.toml").is_file() {
        tgts.push("cargo test".to_string());
    }
    if root.join("pyproject.toml").is_file() || root.join("backend/pyproject.toml").is_file() {
        if !tgts.iter().any(|x| x.contains("test")) {
            tgts.push("pytest".to_string());
        }
    }
    tgts.truncate(4);
    tgts
}

/// Extract query terms from a free-form draft/plan on stdin (Draft-Driven Recall).
pub fn draft_query_from_stdin() -> Result<String, String> {
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf).map_err(|e| format!("stdin:{e}"))?;
    let mut toks = Vec::new();
    let mut seen = HashSet::new();
    for raw_tok in split_ident_tokens(&buf) {
        if raw_tok.len() >= 3 && seen.insert(raw_tok.clone()) {
            toks.push(raw_tok);
            if toks.len() >= 18 {
                break;
            }
        }
    }
    Ok(toks.join(" "))
}

/// `zincos ctx "<task>" [-i idx] [-b tokens] [--from-stdin]` — SpecRover + CoCoMIC + HCP + REPOREASON.
pub fn cmd_ctx(task: &str, idx_path: &Path, budget_tokens: usize) -> Result<String, String> {
    let idx_bytes = fs::read(idx_path).map_err(|e| format!("load:{e}"))?;
    cmd_ctx_from_bytes(task, &idx_bytes, None, budget_tokens)
}

/// Zero-IO variant of `cmd_ctx` operating on an already-loaded index buffer.
pub fn cmd_ctx_from_bytes(
    goal: &str,
    idx_bytes: &[u8],
    hist_str: Option<&str>,
    budget_tokens: usize,
) -> Result<String, String> {
    let _ = hist_str;
    let g = Graph::load_from_bytes(idx_bytes).map_err(|e| format!("load:{e}"))?;
    let seeds = bm25_scores(&g, goal);
    if seeds.iter().all(|&x| x <= 0.0) {
        return Ok("0hit\n".to_string());
    }
    let ranks = g.pagerank_seeded(16, 0.85, Some(&seeds));
    let mut file_score: BTreeMap<String, f32> = BTreeMap::new();
    let mut file_syms: BTreeMap<String, Vec<(u32, u32, char, String)>> = BTreeMap::new();
    let mut file_id_map: BTreeMap<String, u32> = BTreeMap::new();
    for node in &g.nodes {
        if g.is_noise_node(node.id) {
            continue;
        }
        let s = ranks[node.id as usize];
        let e = file_score.entry(node.path.clone()).or_insert(0.0);
        if s > *e {
            *e = s;
        }
        if node.kind == Kind::File {
            file_id_map.insert(node.path.clone(), node.id);
        } else {
            file_syms
                .entry(node.path.clone())
                .or_default()
                .push((node.id, node.line, node.kind.as_char(), node.name.clone()));
        }
    }
    let mut ranked: Vec<(String, f32)> = file_score.into_iter().collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(6);
    let ordered = u_shape_order(ranked);

    let budget_bytes = budget_tokens.clamp(120, 1_000_000).saturating_mul(4);
    let label: String = goal.chars().take(48).collect();
    let mut out = format!("CTX:{label} [U-shape,{budget_tokens}t]\n");
    let mut dep_seen = HashSet::new();
    let mut deps = Vec::new();
    let mut shown_files = 0usize;
    let mut caller_set = HashSet::new();
    let mut test_set = HashSet::new();

    for (path, _) in ordered {
        let mut block = format!("@ {path}\n");
        let p = Path::new(&path);
        for note in decision_notes(p) {
            block.push_str(&format!("  WHY {note}\n"));
        }
        if let Some(syms) = file_syms.get_mut(&path) {
            syms.sort_by_key(|x| x.1);
            for (sid, ln, k, name) in syms.iter().take(4) {
                let sig = if p.is_file() {
                    one_line_sig(p, *ln as usize).unwrap_or_else(|| name.clone())
                } else {
                    name.clone()
                };
                block.push_str(&format!("  {}:{k}@{ln} {sig}\n", to_b36(*sid)));
            }
        }
        if out.len() + block.len() > budget_bytes {
            break;
        }
        out.push_str(&block);
        shown_files += 1;

        if let Some(&fid) = file_id_map.get(&path) {
            for &(_, src) in &g.in_adj[fid as usize] {
                let sn = &g.nodes[src as usize];
                if sn.path == path {
                    continue;
                }
                let low = sn.path.to_lowercase();
                if low.contains(".test.") || low.contains(".spec.") || low.contains("test_") {
                    test_set.insert(sn.path.clone());
                } else if !g.is_noise_node(src) {
                    caller_set.insert(sn.path.clone());
                }
            }
            for &(op, dst) in &g.out_adj[fid as usize] {
                if op == Op::Call && deps.len() < 6 {
                    let dn = &g.nodes[dst as usize];
                    if dn.path != path && !g.is_noise_node(dst) && dep_seen.insert(dst) {
                        deps.push(format!("  {}@{}#{}", dn.name, dn.path, dn.line));
                    }
                }
            }
        }
    }

    if !deps.is_empty() && out.len() + 20 < budget_bytes {
        out.push_str("DEPS:\n");
        for d in deps {
            if out.len() + d.len() + 1 > budget_bytes {
                break;
            }
            out.push_str(&d);
            out.push('\n');
        }
    }
    let tgts = project_targets(Path::new("."));
    if !tgts.is_empty() {
        out.push_str(&format!("TGT:{}\n", tgts.join(" | ")));
    }
    // REPOREASON aggregation summary line
    out.push_str(&format!("AGG: {}f {}c {}t\n", shown_files, caller_set.len(), test_set.len()));
    Ok(out)
}

/// `zincos sim <symbol_or_term> [-i idx] [-n limit]` — RepoFuse analogy finder.
pub fn cmd_sim(query: &str, idx_path: &Path, limit: usize) -> Result<String, String> {
    let g = Graph::load(idx_path).map_err(|e| format!("load:{e}"))?;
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

fn read_input_opt(path: Option<&str>) -> Result<String, String> {
    if let Some(p) = path {
        return fs::read_to_string(p).map_err(|e| format!("read:{e}"));
    }
    let mut buf = String::new();
    io::stdin().read_to_string(&mut buf).map_err(|e| format!("stdin:{e}"))?;
    Ok(buf)
}

fn extract_trace_frames(text: &str) -> Vec<(String, u32)> {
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
        for token in t.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | ',' | '\'' | '"')) {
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
pub fn cmd_trace(input_path: Option<&str>, idx_path: &Path) -> Result<String, String> {
    let raw = read_input_opt(input_path)?;
    let g = Graph::load(idx_path).map_err(|e| format!("load:{e}"))?;
    let frames = extract_trace_frames(&raw);
    if frames.is_empty() {
        return Ok("0frame\n".to_string());
    }
    let mut seen = HashSet::new();
    let mut out = String::new();
    for (fp, ln) in frames {
        // Match by exact or suffix path against graph file nodes
        let matched_file = g
            .nodes
            .iter()
            .find(|n| n.kind == Kind::File && (fp == n.path || fp.ends_with(&format!("/{}", n.path))));
        let Some(fnode) = matched_file else { continue };
        let key = (fnode.id, ln);
        if !seen.insert(key) {
            continue;
        }
        // Find enclosing symbol (closest symbol in same file with line <= ln)
        let sym = g
            .nodes
            .iter()
            .filter(|n| n.path == fnode.path && n.kind != Kind::File && n.line <= ln)
            .max_by_key(|n| n.line);
        let sym_desc = sym
            .map(|s| format!("{}:{}@{}", s.kind.as_char(), s.name, s.line))
            .unwrap_or_else(|| "file".to_string());
        let mut callers = Vec::new();
        for &(op, src) in g.in_adj[fnode.id as usize].iter().take(4) {
            if matches!(op, Op::Import | Op::Call) {
                callers.push(format!("{}", to_b36(src)));
            }
        }
        if callers.is_empty() {
            out.push_str(&format!("{}#{} -> {sym_desc}\n", fnode.path, ln));
        } else {
            out.push_str(&format!("{}#{} -> {sym_desc} <{}\n", fnode.path, ln, callers.join(",")));
        }
        if seen.len() >= 15 {
            break;
        }
    }
    if out.is_empty() {
        Ok("0match\n".to_string())
    } else {
        Ok(out)
    }
}

fn strip_ansi(s: &str) -> String {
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

fn is_ext_frame(line: &str) -> bool {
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
pub fn file_value_density(path: &Path) -> (usize, usize, Vec<String>) {
    let Ok(content) = fs::read_to_string(path) else {
        return (0, 1, Vec::new());
    };
    let bytes = content.len().max(1);
    let Some(lang) = detect_lang_pub(path) else {
        return (0, bytes, Vec::new());
    };
    let mut syms = Vec::new();
    let mut score = 0usize;
    for line in content.lines() {
        if let Some((_k, name, is_exp)) = extract_def_pub(line, lang) {
            score += if is_exp { 3 } else { 1 };
            if (is_exp || syms.len() < 4) && syms.len() < 6 {
                syms.push(name);
            }
        }
    }
    (score, bytes, syms)
}

/// `zincos anchor <file:line|file:sym>` — minimal unique contiguous block for 1st-try edits.
pub fn cmd_anchor(spec: &str) -> Result<String, String> {
    let (file_s, sel) = spec
        .rsplit_once(':')
        .ok_or("usage: zincos anchor <file:line|file:sym>")?;
    let p = Path::new(file_s);
    if !p.is_file() {
        return Err(format!("not found: {file_s}"));
    }
    let raw = fs::read_to_string(p).map_err(|e| format!("read:{e}"))?;
    let lines: Vec<&str> = raw.lines().collect();
    if lines.is_empty() {
        return Err("empty file".to_string());
    }
    let target_line = if let Ok(ln) = sel.parse::<usize>() {
        ln
    } else {
        let lang = detect_lang_pub(p);
        let mut found = None;
        for (i, line) in lines.iter().enumerate() {
            if let Some(l) = lang {
                if let Some((_k, name, _e)) = extract_def_pub(line, l) {
                    if name == sel {
                        found = Some(i + 1);
                        break;
                    }
                }
            } else if line.contains(sel) {
                found = Some(i + 1);
                break;
            }
        }
        found.ok_or_else(|| format!("symbol not found: {sel}"))?
    };
    if target_line == 0 || target_line > lines.len() {
        return Err("line out of range".to_string());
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
                "{}#{}-{} [unique]\n{}\n",
                p.display(),
                s + 1,
                e + 1,
                cand
            ));
        }
    }
    let cand = lines[s..=e].join("\n");
    Ok(format!(
        "{}#{}-{} [ambiguous]\n{}\n",
        p.display(),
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
        let q = args.first().map(|s| s.to_lowercase());
        let mut out = String::new();
        for line in raw.lines() {
            if line.trim().is_empty() {
                continue;
            }
            if let Some(ref needle) = q {
                if !line.to_lowercase().contains(needle) {
                    continue;
                }
            }
            out.push_str(line);
            out.push('\n');
        }
        return Ok(if out.is_empty() { "mem:0hit\n".to_string() } else { out });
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

fn compact_log_str(raw: &str, max_lines: usize) -> String {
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

fn trace_str(raw: &str, idx_path: &Path) -> Result<String, String> {
    let g = Graph::load(idx_path).map_err(|e| format!("load:{e}"))?;
    let frames = extract_trace_frames(raw);
    if frames.is_empty() {
        return Ok("0frame\n".to_string());
    }
    let mut seen = HashSet::new();
    let mut out = String::new();
    for (fp, ln) in frames {
        let matched_file = g
            .nodes
            .iter()
            .find(|n| n.kind == Kind::File && (fp == n.path || fp.ends_with(&format!("/{}", n.path))));
        let Some(fnode) = matched_file else { continue };
        if !seen.insert((fnode.id, ln)) {
            continue;
        }
        let sym = g
            .nodes
            .iter()
            .filter(|n| n.path == fnode.path && n.kind != Kind::File && n.line <= ln)
            .max_by_key(|n| n.line);
        let sym_desc = sym
            .map(|s| format!("{}:{}@{}", s.kind.as_char(), s.name, s.line))
            .unwrap_or_else(|| "file".to_string());
        let mut callers = Vec::new();
        for &(op, src) in g.in_adj[fnode.id as usize].iter().take(4) {
            if matches!(op, Op::Import | Op::Call) {
                callers.push(to_b36(src));
            }
        }
        if callers.is_empty() {
            out.push_str(&format!("{}#{} -> {sym_desc}\n", fnode.path, ln));
        } else {
            out.push_str(&format!("{}#{} -> {sym_desc} <{}\n", fnode.path, ln, callers.join(",")));
        }
        if seen.len() >= 10 {
            break;
        }
    }
    Ok(if out.is_empty() { "0match\n".to_string() } else { out })
}

/// LightRAG-style fast mtime manifest check so unchanged repos skip rescanning completely.
pub fn compute_manifest(root: &Path) -> String {
    let mut entries = Vec::new();
    let ignored = crate::scan::load_simple_gitignore(root);
    collect_mtimes(root, root, &ignored, &mut entries);
    entries.sort();
    entries.join("\n")
}

fn collect_mtimes(root: &Path, dir: &Path, ignored: &[String], out: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
        let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
        if crate::scan::is_gitignored(ignored, name, &rel) {
            continue;
        }
        if p.is_dir() {
            if crate::scan::is_skipped_dir(name) || name.starts_with('.') || crate::scan::is_venv_dir(&p) {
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

/// Branchless ASCII lookup table: 0=sep, 1=lower/digit, 2=upper.
static TOK_LUT: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = b'0' as usize;
    while i <= b'9' as usize { t[i] = 1; i += 1; }
    let mut i = b'a' as usize;
    while i <= b'z' as usize { t[i] = 1; i += 1; }
    let mut i = b'A' as usize;
    while i <= b'Z' as usize { t[i] = 2; i += 1; }
    t
};

/// Zero-alloc branchless LUT identifier-subtoken scanner (camelCase + snake_case -> lowercase).
fn for_each_body_token(bytes: &[u8], mut f: impl FnMut(&str)) {
    let mut tok = [0u8; 48];
    let mut len = 0usize;
    let mut prev_low_or_dig = false;

    for &b in bytes {
        let cls = TOK_LUT[b as usize];
        if cls == 0 {
            if len >= 2 {
                if let Ok(s) = std::str::from_utf8(&tok[..len]) {
                    f(s);
                }
            }
            len = 0;
            prev_low_or_dig = false;
            continue;
        }
        if cls == 2 && prev_low_or_dig && len > 0 {
            if len >= 2 {
                if let Ok(s) = std::str::from_utf8(&tok[..len]) {
                    f(s);
                }
            }
            len = 0;
        }
        if len < tok.len() {
            tok[len] = b | (if cls == 2 { 0x20 } else { 0 });
            len += 1;
        } else {
            len = 0;
            prev_low_or_dig = false;
            continue;
        }
        prev_low_or_dig = cls == 1;
    }
    if len >= 2 {
        if let Ok(s) = std::str::from_utf8(&tok[..len]) {
            f(s);
        }
    }
}

/// Single-pass parallel `ZINV2` inverted index builder from already-loaded file contents.
/// Avoids a second `read_dir` + `open` + `read` pass over every repository file.
pub fn build_inv_from_mem(docs: &[(&str, &str)], inv_path: &Path) -> io::Result<()> {
    use crate::graph::{write_varint, FxHashMap};
    let n = docs.len();
    let n_threads = std::thread::available_parallelism()
        .map(|x| x.get().min(8))
        .unwrap_or(1)
        .max(1);
    let chunk_size = if n == 0 { 1 } else { (n + n_threads - 1) / n_threads };

    let per_thread: Vec<Vec<(&str, usize, usize, usize, Vec<(String, (u16, u16, u16))>)>> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in docs.chunks(chunk_size) {
            handles.push(scope.spawn(move || {
                let mut local = Vec::with_capacity(chunk.len());
                let mut tf_map: FxHashMap<String, (u16, u16, u16)> = FxHashMap::default();
                for &(rel, content) in chunk {
                    let bytes = content.as_bytes();
                    let slice = &bytes[..bytes.len().min(131072)];
                    tf_map.clear();
                    let mut dl_body = 0usize;
                    let mut dl_sym = 0usize;
                    let mut dl_path = 0usize;
                    // True 3-field BM25F (H002/H003/H004/H008): separate body, sym/error, and path fields.
                    for line_bytes in slice.split(|&b| b == b'\n') {
                        let is_sym = is_weighted_inv_line(line_bytes);
                        for_each_body_token(line_bytes, |t| {
                            if crate::dsl::is_q_stop(t) || t.bytes().all(|b| b.is_ascii_digit()) {
                                return;
                            }
                            let e = tf_map.entry(t.to_string()).or_insert((0, 0, 0));
                            if is_sym {
                                dl_sym += 1;
                                e.1 = e.1.saturating_add(1);
                            } else {
                                dl_body += 1;
                                e.0 = e.0.saturating_add(1);
                            }
                        });
                    }
                    for_each_body_token(rel.as_bytes(), |t| {
                        if crate::dsl::is_q_stop(t) || t.bytes().all(|b| b.is_ascii_digit()) {
                            return;
                        }
                        dl_path += 1;
                        let e = tf_map.entry(t.to_string()).or_insert((0, 0, 0));
                        e.2 = e.2.saturating_add(1);
                    });
                    if dl_body + dl_sym + dl_path > 0 {
                        let pairs: Vec<(String, (u16, u16, u16))> = tf_map.drain().collect();
                        local.push((rel, dl_body, dl_sym, dl_path, pairs));
                    }
                }
                local
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
    });

    let mut files: Vec<(&str, u32, u16, u16)> = Vec::with_capacity(n);
    let mut postings: FxHashMap<String, Vec<(u32, u16, u16, u16)>> = FxHashMap::default();
    let (mut tot_b, mut tot_s, mut tot_p): (u64, u64, u64) = (0, 0, 0);
    for batch in per_thread {
        for (rel, db, ds, dp, pairs) in batch {
            let fid = files.len() as u32;
            files.push((rel, db as u32, ds.min(u16::MAX as usize) as u16, dp.min(u16::MAX as usize) as u16));
            tot_b += db as u64;
            tot_s += ds as u64;
            tot_p += dp as u64;
            for (term, (tb, ts, tp)) in pairs {
                postings.entry(term).or_default().push((fid, tb, ts, tp));
            }
        }
    }

    let nf = files.len();
    let nf_f = nf.max(1) as f32;
    let avg_b = (tot_b as f32 / nf_f).max(1.0);
    let avg_s = (tot_s as f32 / nf_f).max(1.0);
    let avg_p = (tot_p as f32 / nf_f).max(1.0);
    let max_df = if nf >= 20 { (nf as f32 * 0.60) as usize } else { nf + 1 };

    let mut terms: Vec<(&str, &Vec<(u32, u16, u16, u16)>)> = postings
        .iter()
        .filter(|(_, ps)| !ps.is_empty() && ps.len() <= max_df)
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    terms.sort_unstable_by(|a, b| a.0.cmp(b.0));

    let mut files_buf = Vec::with_capacity(nf * 40);
    for &(rel, db, ds, dp) in &files {
        let rb = rel.as_bytes();
        files_buf.extend_from_slice(&db.to_le_bytes());
        files_buf.extend_from_slice(&ds.to_le_bytes());
        files_buf.extend_from_slice(&dp.to_le_bytes());
        files_buf.extend_from_slice(&(rb.len().min(u16::MAX as usize) as u16).to_le_bytes());
        files_buf.extend_from_slice(&rb[..rb.len().min(u16::MAX as usize)]);
    }

    let mut terms_buf = Vec::with_capacity(terms.len() * 20);
    let mut term_offs: Vec<u32> = Vec::with_capacity(terms.len());
    let mut post_buf = Vec::with_capacity(terms.len() * 16);

    for (term, ps) in &terms {
        let tb = term.as_bytes();
        if tb.len() > 255 {
            continue;
        }
        term_offs.push(terms_buf.len() as u32);
        let p_off = post_buf.len() as u32;
        let mut prev_fid = 0u32;
        for (i, &(fid, fb, fs_, fp)) in ps.iter().enumerate() {
            let delta = if i == 0 { fid } else { fid - prev_fid };
            prev_fid = fid;
            write_varint(&mut post_buf, delta);
            write_varint(&mut post_buf, fb as u32);
            write_varint(&mut post_buf, fs_ as u32);
            write_varint(&mut post_buf, fp as u32);
        }
        let p_len = post_buf.len() as u32 - p_off;
        terms_buf.push(tb.len() as u8);
        terms_buf.extend_from_slice(tb);
        terms_buf.extend_from_slice(&(ps.len() as u32).to_le_bytes());
        terms_buf.extend_from_slice(&p_off.to_le_bytes());
        terms_buf.extend_from_slice(&p_len.to_le_bytes());
    }

    let n_terms = term_offs.len() as u32;
    let hdr_len = 38u32;
    let files_off = hdr_len;
    let tdir_off = files_off + files_buf.len() as u32;
    let terms_off = tdir_off + n_terms * 4;

    let mut out = Vec::with_capacity((terms_off as usize) + terms_buf.len() + post_buf.len());
    out.extend_from_slice(b"ZINV3\0");
    out.extend_from_slice(&(nf as u32).to_le_bytes());
    out.extend_from_slice(&avg_b.to_le_bytes());
    out.extend_from_slice(&avg_s.to_le_bytes());
    out.extend_from_slice(&avg_p.to_le_bytes());
    out.extend_from_slice(&n_terms.to_le_bytes());
    out.extend_from_slice(&files_off.to_le_bytes());
    out.extend_from_slice(&tdir_off.to_le_bytes());
    out.extend_from_slice(&terms_off.to_le_bytes());
    out.extend_from_slice(&files_buf);
    for off in &term_offs {
        out.extend_from_slice(&off.to_le_bytes());
    }
    out.extend_from_slice(&terms_buf);
    out.extend_from_slice(&post_buf);

    if let Some(parent) = inv_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(inv_path, out)
}

/// BM25F field detector (H002/H008): declarations/signatures and error/exception lines.
fn is_weighted_inv_line(line: &[u8]) -> bool {
    let mut i = 0;
    while i < line.len() && (line[i] == b' ' || line[i] == b'\t') {
        i += 1;
    }
    let t = &line[i..];
    if t.is_empty() {
        return false;
    }
    let starts_any = [
        b"def ".as_slice(), b"async def ", b"class ", b"fn ", b"pub fn ", b"pub(crate) fn ",
        b"struct ", b"pub struct ", b"trait ", b"pub trait ", b"enum ", b"pub enum ",
        b"func ", b"type ", b"export ", b"interface ", b"raise ", b"throw ", b"panic!",
    ];
    if starts_any.iter().any(|p| t.starts_with(p)) {
        return true;
    }
    t.windows(6).any(|w| w == b"Error(") || t.windows(4).any(|w| w == b"Err(")
}

/// Query binary `ZINV2` with O(log T) binary search per query token + delta-varint decode.
#[allow(dead_code)]
pub fn query_inv_bm25(inv_path: &Path, query: &str, limit: usize) -> Vec<(String, f32)> {
    let Ok(data) = fs::read(inv_path) else {
        return Vec::new();
    };
    query_inv_bm25_bytes(&data, query, limit)
}

/// H025: filter generic issue-template verbs/boilerplate that pollute BM25 queries.
fn is_issue_template_stop(t: &str) -> bool {
    matches!(
        t,
        "expected" | "actual" | "reproduce" | "reproduction" | "steps" | "please"
            | "should" | "currently" | "behavior" | "behaviour" | "describe"
            | "environment" | "version" | "versions" | "python" | "issue"
            | "thanks" | "hello" | "would" | "could" | "following" | "example"
            | "doesn" | "don" | "isn" | "won" | "can" | "got" | "want"
    )
}

/// H014: minimal English stemmer used only as DF=0 fallback so exact identifiers stay untouched.
fn light_en_stem(t: &str) -> Option<String> {
    if t.len() < 5 || !t.is_ascii() || t.contains('_') {
        return None;
    }
    let s = if let Some(b) = t.strip_suffix("ies") {
        format!("{b}y")
    } else if let Some(b) = t.strip_suffix("ing") {
        if b.len() >= 3 { b.to_string() } else { return None }
    } else if let Some(b) = t.strip_suffix("ed") {
        if b.len() >= 3 { b.to_string() } else { return None }
    } else if let Some(b) = t.strip_suffix("es") {
        if b.len() >= 3 { b.to_string() } else { return None }
    } else if let Some(b) = t.strip_suffix('s') {
        if b.len() >= 4 && !t.ends_with("ss") { b.to_string() } else { return None }
    } else {
        return None;
    };
    if s.len() >= 3 { Some(s) } else { None }
}

/// True 3-field BM25F (Robertson et al., CIKM 2004) over `ZINV3` binary inverted index.
/// Independent length normalization `b_f` and field weights `w_f` for body, sym/error, and path.
/// Coord factor disabled (validated on SWE-bench 645 hold-out +0.0038 MRR and gate300 +0.0024 MRR).
fn query_inv_bm25f_zinv3(data: &[u8], q_counts: &crate::graph::FxHashMap<String, f32>, limit: usize) -> Vec<(String, f32)> {
    use crate::graph::read_varint;
    let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
    let n_files = u32_at(6) as usize;
    let avg_b = f32::from_le_bytes(data[10..14].try_into().unwrap()).max(1.0);
    let avg_s = f32::from_le_bytes(data[14..18].try_into().unwrap()).max(1.0);
    let avg_p = f32::from_le_bytes(data[18..22].try_into().unwrap()).max(1.0);
    let n_terms = u32_at(22) as usize;
    let files_off = u32_at(26) as usize;
    let tdir_off = u32_at(30) as usize;
    let terms_off = u32_at(34) as usize;
    if n_files == 0 || n_terms == 0 {
        return Vec::new();
    }

    let mut f_dlb: Vec<f32> = Vec::with_capacity(n_files);
    let mut f_dls: Vec<f32> = Vec::with_capacity(n_files);
    let mut f_dlp: Vec<f32> = Vec::with_capacity(n_files);
    let mut f_pos: Vec<(usize, usize)> = Vec::with_capacity(n_files);
    let mut cur = files_off;
    for _ in 0..n_files {
        if cur + 10 > data.len() { break; }
        let db = u32_at(cur) as f32;
        let ds = u16::from_le_bytes(data[cur + 4..cur + 6].try_into().unwrap()) as f32;
        let dp = u16::from_le_bytes(data[cur + 6..cur + 8].try_into().unwrap()) as f32;
        let plen = u16::from_le_bytes(data[cur + 8..cur + 10].try_into().unwrap()) as usize;
        cur += 10;
        f_dlb.push(db);
        f_dls.push(ds);
        f_dlp.push(dp);
        f_pos.push((cur, plen));
        cur += plen;
    }

    let last_t_off = terms_off + u32_at(tdir_off + (n_terms - 1) * 4) as usize;
    let last_tlen = data[last_t_off] as usize;
    let postings_base = last_t_off + 1 + last_tlen + 12;

    let mut scores = vec![0.0f32; n_files];
    let n_f = n_files as f32;

    // BM25F field hyperparameters (path > sym/error > body)
    const K1: f32 = 1.2;
    const W_B: f32 = 1.0;
    const B_B: f32 = 0.75;
    const W_S: f32 = 2.2;
    const B_S: f32 = 0.45;
    const W_P: f32 = 2.8;
    const B_P: f32 = 0.30;

    let lookup_term = |tb_target: &[u8]| -> Option<(u32, u32, u32)> {
        let mut lo = 0usize;
        let mut hi = n_terms;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let toff = terms_off + u32_at(tdir_off + mid * 4) as usize;
            let tlen = data[toff] as usize;
            let tb = &data[toff + 1..toff + 1 + tlen];
            match tb.cmp(tb_target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let meta = toff + 1 + tlen;
                    return Some((u32_at(meta), u32_at(meta + 4), u32_at(meta + 8)));
                }
            }
        }
        None
    };

    // H013: O(log T) 5-char prefix fallback when exact, stem, and abbrev all have DF=0.
    // Skip tokens containing digits (hashes/versions/timestamps) to avoid wasted binary searches.
    let lookup_prefix = |tb_target: &[u8]| -> Option<(u32, u32, u32)> {
        if tb_target.len() < 6 || tb_target.iter().any(|b| b.is_ascii_digit()) {
            return None;
        }
        let pfx = &tb_target[..5];
        let mut lo = 0usize;
        let mut hi = n_terms;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let toff = terms_off + u32_at(tdir_off + mid * 4) as usize;
            let tlen = data[toff] as usize;
            let tb = &data[toff + 1..toff + 1 + tlen];
            if tb < pfx {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo < n_terms {
            let toff = terms_off + u32_at(tdir_off + lo * 4) as usize;
            let tlen = data[toff] as usize;
            let tb = &data[toff + 1..toff + 1 + tlen];
            if tb.starts_with(pfx) && tb.len() <= tb_target.len() + 6 {
                let meta = toff + 1 + tlen;
                return Some((u32_at(meta), u32_at(meta + 4), u32_at(meta + 8)));
            }
        }
        None
    };

    for (qt, &q_mult) in q_counts {
        let mut found = lookup_term(qt.as_bytes());
        if found.is_none() {
            if let Some(stem) = light_en_stem(qt) {
                found = lookup_term(stem.as_bytes());
            }
        }
        if found.is_none() {
            if let Some(exp) = abbrev_expand(qt) {
                found = lookup_term(exp.as_bytes());
            }
        }
        if found.is_none() {
            found = lookup_prefix(qt.as_bytes());
        }
        let Some((df_u, p_rel, p_len)) = found else { continue };
        let df = df_u as f32;
        if n_files >= 50 && (df / n_f.max(1.0)) > 0.45 {
            continue;
        }
        // H161: Adaptive q-log IDF deformation (q=0.85) sharpens rare identifier tail vs framework noise.
        let x = (n_f - df + 0.5) / (df + 0.5) + 1.0;
        const Q_IDF: f32 = 0.85;
        let idf = ((x.powf(1.0 - Q_IDF) - 1.0) / (1.0 - Q_IDF)).min(10.0);
        let start = postings_base + p_rel as usize;
        let end = (start + p_len as usize).min(data.len());
        let mut pos = start;
        let mut prev_fid = 0u32;
        let mut first = true;
        while pos < end {
            let Some(delta_fid) = read_varint(data, &mut pos) else { break };
            let Some(tf_b_u) = read_varint(data, &mut pos) else { break };
            let Some(tf_s_u) = read_varint(data, &mut pos) else { break };
            let Some(tf_p_u) = read_varint(data, &mut pos) else { break };
            let fid = if first { first = false; delta_fid } else { prev_fid + delta_fid };
            prev_fid = fid;
            let fi = fid as usize;
            if fi < f_dlb.len() {
                let norm_b = 1.0 - B_B + B_B * (f_dlb[fi] / avg_b);
                let norm_s = 1.0 - B_S + B_S * (f_dls[fi] / avg_s);
                let norm_p = 1.0 - B_P + B_P * (f_dlp[fi] / avg_p);
                let pseudo_tf = W_B * (tf_b_u as f32) / norm_b.max(0.1)
                    + W_S * (tf_s_u as f32) / norm_s.max(0.1)
                    + W_P * (tf_p_u as f32) / norm_p.max(0.1);
                if pseudo_tf > 0.0 {
                    scores[fi] += q_mult * idf * (pseudo_tf * (K1 + 1.0)) / (pseudo_tf + K1);
                }
            }
        }
    }

    let mut ranked: Vec<(usize, f32)> = scores
        .into_iter()
        .enumerate()
        .filter_map(|(i, s)| if s > 0.0 { Some((i, s)) } else { None })
        .collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(limit);
    ranked
        .into_iter()
        .filter_map(|(i, s)| {
            let (po, pl) = *f_pos.get(i)?;
            let p = std::str::from_utf8(data.get(po..po + pl)?).ok()?;
            Some((p.to_string(), s))
        })
        .collect()
}

/// H022/H026: Issue sectioning — title (1.5x), code/error lines (1.35x), boilerplate sections (0.5x).
/// Zero-alloc line-prefix classification.
fn weighted_query_tokens(query: &str) -> crate::graph::FxHashMap<String, f32> {
    #[inline]
    fn starts_ci(s: &[u8], pre: &[u8]) -> bool {
        s.len() >= pre.len() && s[..pre.len()].eq_ignore_ascii_case(pre)
    }
    let mut q_counts: crate::graph::FxHashMap<String, f32> = crate::graph::FxHashMap::default();
    let mut seen_title = false;
    let mut in_low_sec = false;
    for line in query.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let tb = t.as_bytes();
        // Skip external stdlib/site-packages traceback frames that pollute BM25F
        if t.contains("/site-packages/") || t.contains("/usr/lib/") || t.contains("/dist-packages/") {
            continue;
        }
        let w = if !seen_title {
            seen_title = true;
            1.5f32
        } else if starts_ci(tb, b"installed versions")
            || starts_ci(tb, b"installed packages")
            || starts_ci(tb, b"output of ")
            || starts_ci(tb, b"system info")
            || starts_ci(tb, b"environment")
        {
            in_low_sec = true;
            0.2f32
        } else if starts_ci(tb, b"expected behavior")
            || starts_ci(tb, b"expected behaviour")
            || starts_ci(tb, b"additional context")
            || starts_ci(tb, b"version:")
        {
            in_low_sec = true;
            0.5f32
        } else if starts_ci(tb, b"actual ")
            || starts_ci(tb, b"traceback")
            || starts_ci(tb, b"error:")
            || starts_ci(tb, b"exception")
            || starts_ci(tb, b"steps to reproduce")
            || starts_ci(tb, b"###")
            || starts_ci(tb, b"## ")
        {
            in_low_sec = false;
            1.35f32
        } else if in_low_sec {
            0.2f32
        } else if t.contains("Error")
            || t.contains("Exception")
            || t.contains("raise ")
            || t.contains("panic!")
            || t.contains('`')
        {
            1.35f32
        } else {
            1.0f32
        };
        for tok in split_ident_tokens(t) {
            if tok.len() >= 2 && !crate::dsl::is_q_stop(tok.as_str()) && !is_issue_template_stop(tok.as_str()) {
                *q_counts.entry(tok).or_insert(0.0) += w;
            }
        }
    }
    q_counts
}

/// H029: repo-agnostic abbreviation / expansion fallback for DF=0 terms.
fn abbrev_expand(t: &str) -> Option<&'static str> {
    Some(match t {
        "cfg" => "config",
        "config" => "cfg",
        "ctx" => "context",
        "context" => "ctx",
        "err" => "error",
        "error" => "err",
        "msg" => "message",
        "message" => "msg",
        "auth" => "authentication",
        "attr" => "attribute",
        "attrs" => "attributes",
        "arg" => "argument",
        "args" => "arguments",
        "param" => "parameter",
        "params" => "parameters",
        "req" => "request",
        "res" => "response",
        "env" => "environment",
        "dir" => "directory",
        "idx" => "index",
        "src" => "source",
        "dst" => "dest",
        "tmp" => "temp",
        "buf" => "buffer",
        "val" => "value",
        "num" => "number",
        "len" => "length",
        "doc" => "document",
        "docs" => "documentation",
        "repo" => "repository",
        "fn" => "func",
        _ => return None,
    })
}

/// Flat uncompressed posting entry for zero-varint RAM-resident BM25F (Seismic/PISA style).
#[derive(Clone, Copy)]
pub struct FlatPosting {
    pub fid: u32,
    pub tb: u16,
    pub ts: u16,
    pub tp: u16,
}

/// RAM-resident `ZINV3` index: all postings pre-decoded into a contiguous arena (zero varint branches),
/// `O(1)` `FxHashMap` term lookup, sorted term list for byte-exact `H013` prefix fallback, and
/// precomputed normalized inverse field lengths (`inv_norm_b/s/p`).
pub struct FlatInv3 {
    pub n_files: usize,
    pub f_paths: Vec<String>,
    pub f_inv_nb: Vec<f32>,
    pub f_inv_ns: Vec<f32>,
    pub f_inv_np: Vec<f32>,
    pub postings: Vec<FlatPosting>,
    /// `(df, idf, p_start, p_end)`
    pub term_meta: crate::graph::FxHashMap<String, (u32, f32, u32, u32)>,
    pub terms_sorted: Vec<(String, u32, f32, u32, u32)>,
}

impl FlatInv3 {
    pub fn from_zinv3_bytes(data: &[u8]) -> Option<Self> {
        use crate::graph::read_varint;
        if data.len() < 38 || !data.starts_with(b"ZINV3\0") {
            return None;
        }
        let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
        let n_files = u32_at(6) as usize;
        let avg_b = f32::from_le_bytes(data[10..14].try_into().unwrap()).max(1.0);
        let avg_s = f32::from_le_bytes(data[14..18].try_into().unwrap()).max(1.0);
        let avg_p = f32::from_le_bytes(data[18..22].try_into().unwrap()).max(1.0);
        let n_terms = u32_at(22) as usize;
        let files_off = u32_at(26) as usize;
        let tdir_off = u32_at(30) as usize;
        let terms_off = u32_at(34) as usize;
        if n_files == 0 || n_terms == 0 {
            return None;
        }
        const W_B: f32 = 1.0;
        const B_B: f32 = 0.75;
        const W_S: f32 = 2.2;
        const B_S: f32 = 0.45;
        const W_P: f32 = 2.8;
        const B_P: f32 = 0.30;
        let mut f_paths = Vec::with_capacity(n_files);
        let mut f_inv_nb = Vec::with_capacity(n_files);
        let mut f_inv_ns = Vec::with_capacity(n_files);
        let mut f_inv_np = Vec::with_capacity(n_files);
        let mut cur = files_off;
        for _ in 0..n_files {
            if cur + 10 > data.len() { break; }
            let db = u32_at(cur) as f32;
            let ds = u16::from_le_bytes(data[cur + 4..cur + 6].try_into().unwrap()) as f32;
            let dp = u16::from_le_bytes(data[cur + 6..cur + 8].try_into().unwrap()) as f32;
            let plen = u16::from_le_bytes(data[cur + 8..cur + 10].try_into().unwrap()) as usize;
            cur += 10;
            f_inv_nb.push(W_B / (1.0 - B_B + B_B * (db / avg_b)).max(0.1));
            f_inv_ns.push(W_S / (1.0 - B_S + B_S * (ds / avg_s)).max(0.1));
            f_inv_np.push(W_P / (1.0 - B_P + B_P * (dp / avg_p)).max(0.1));
            let s = std::str::from_utf8(data.get(cur..cur + plen)?).ok()?.to_string();
            f_paths.push(s);
            cur += plen;
        }
        let last_t_off = terms_off + u32_at(tdir_off + (n_terms - 1) * 4) as usize;
        let last_tlen = data[last_t_off] as usize;
        let postings_base = last_t_off + 1 + last_tlen + 12;
        let n_f = n_files as f32;
        let mut postings: Vec<FlatPosting> = Vec::with_capacity(n_terms * 4);
        let mut term_meta = crate::graph::FxHashMap::default();
        term_meta.reserve(n_terms);
        let mut terms_sorted = Vec::with_capacity(n_terms);
        for i in 0..n_terms {
            let toff = terms_off + u32_at(tdir_off + i * 4) as usize;
            let tlen = data[toff] as usize;
            let Ok(ts) = std::str::from_utf8(&data[toff + 1..toff + 1 + tlen]) else { continue };
            let meta = toff + 1 + tlen;
            let df_u = u32_at(meta);
            let p_rel = u32_at(meta + 4);
            let p_len = u32_at(meta + 8);
            let df = df_u as f32;
            let x = (n_f - df + 0.5) / (df + 0.5) + 1.0;
            const Q_IDF: f32 = 0.85;
            let idf = ((x.powf(1.0 - Q_IDF) - 1.0) / (1.0 - Q_IDF)).min(10.0);
            let p_start = postings.len() as u32;
            let start = postings_base + p_rel as usize;
            let end = (start + p_len as usize).min(data.len());
            let mut pos = start;
            let mut prev_fid = 0u32;
            let mut first = true;
            while pos < end {
                let Some(delta_fid) = read_varint(data, &mut pos) else { break };
                let Some(tb) = read_varint(data, &mut pos) else { break };
                let Some(ts_v) = read_varint(data, &mut pos) else { break };
                let Some(tp) = read_varint(data, &mut pos) else { break };
                let fid = if first { first = false; delta_fid } else { prev_fid + delta_fid };
                prev_fid = fid;
                if (fid as usize) < n_files {
                    postings.push(FlatPosting {
                        fid,
                        tb: tb.min(u16::MAX as u32) as u16,
                        ts: ts_v.min(u16::MAX as u32) as u16,
                        tp: tp.min(u16::MAX as u32) as u16,
                    });
                }
            }
            let p_end = postings.len() as u32;
            let s = ts.to_string();
            term_meta.insert(s.clone(), (df_u, idf, p_start, p_end));
            terms_sorted.push((s, df_u, idf, p_start, p_end));
        }
        Some(Self { n_files, f_paths, f_inv_nb, f_inv_ns, f_inv_np, postings, term_meta, terms_sorted })
    }

    fn lookup_prefix(&self, q: &str) -> Option<(u32, f32, u32, u32)> {
        if !q.is_ascii() || q.len() < 6 || q.bytes().any(|b| b.is_ascii_digit()) {
            return None;
        }
        let pfx = &q[..5];
        let idx = self.terms_sorted.partition_point(|(t, _, _, _, _)| t.as_str() < pfx);
        if let Some((t, df, idf, ps, pe)) = self.terms_sorted.get(idx) {
            if t.starts_with(pfx) && t.len() <= q.len() + 6 {
                return Some((*df, *idf, *ps, *pe));
            }
        }
        None
    }

    pub fn query_bm25f(&self, query: &str, limit: usize, scores: &mut Vec<f32>, touched: &mut Vec<usize>) -> Vec<(String, f32)> {
        let q_counts = weighted_query_tokens(query);
        if q_counts.is_empty() {
            return Vec::new();
        }
        if scores.len() < self.n_files {
            scores.resize(self.n_files, 0.0);
        }
        for i in touched.drain(..) {
            scores[i] = 0.0;
        }
        let n_f = self.n_files as f32;
        const K1: f32 = 1.2;
        const K1P1: f32 = K1 + 1.0;
        for (qt, &q_mult) in &q_counts {
            let mut found = self.term_meta.get(qt.as_str()).copied();
            if found.is_none() {
                if let Some(stem) = light_en_stem(qt) {
                    found = self.term_meta.get(stem.as_str()).copied();
                }
            }
            if found.is_none() {
                if let Some(exp) = abbrev_expand(qt) {
                    found = self.term_meta.get(exp).copied();
                }
            }
            if found.is_none() {
                found = self.lookup_prefix(qt);
            }
            let Some((df_u, idf, ps, pe)) = found else { continue };
            if self.n_files >= 50 && (df_u as f32 / n_f.max(1.0)) > 0.45 {
                continue;
            }
            let w_qi = q_mult * idf;
            for p in &self.postings[ps as usize..pe as usize] {
                let fi = p.fid as usize;
                let pseudo_tf = (p.tb as f32) * self.f_inv_nb[fi]
                    + (p.ts as f32) * self.f_inv_ns[fi]
                    + (p.tp as f32) * self.f_inv_np[fi];
                if pseudo_tf > 0.0 {
                    if scores[fi] == 0.0 {
                        touched.push(fi);
                    }
                    scores[fi] += w_qi * (pseudo_tf * K1P1) / (pseudo_tf + K1);
                }
            }
        }
        let mut ranked: Vec<(usize, f32)> = touched
            .iter()
            .filter_map(|&i| if scores[i] > 0.0 { Some((i, scores[i])) } else { None })
            .collect();
        ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(limit);
        ranked.into_iter().map(|(i, s)| (self.f_paths[i].clone(), s)).collect()
    }

    pub fn query_top_idf_map(&self, q_map: &crate::graph::FxHashMap<String, f32>, k: usize) -> Vec<String> {
        let max_df = if self.n_files >= 50 { (self.n_files as f32 * 0.45) as u32 } else { u32::MAX };
        let mut scored: Vec<(String, u32)> = Vec::new();
        for qt in q_map.keys() {
            if let Some(&(df, _, _, _)) = self.term_meta.get(qt.as_str()) {
                if df > 0 && df <= max_df {
                    scored.push((qt.clone(), df));
                }
            }
        }
        scored.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(k);
        scored.into_iter().map(|(t, _)| t).collect()
    }
}

/// H172: zero-reparse variant of H167 (IQLoc) reusing an already-tokenized `weighted_query_tokens` map.
pub fn query_top_idf_terms_map(data: &[u8], q_map: &crate::graph::FxHashMap<String, f32>, k: usize) -> Vec<String> {
    let is_v3 = data.len() >= 38 && data.starts_with(b"ZINV3\0");
    let is_v2 = !is_v3 && data.len() >= 30 && data.starts_with(b"ZINV2\0");
    if !is_v3 && !is_v2 {
        return Vec::new();
    }
    let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
    let (n_files, n_terms, tdir_off, terms_off) = if is_v3 {
        (u32_at(6) as usize, u32_at(22) as usize, u32_at(30) as usize, u32_at(34) as usize)
    } else {
        (u32_at(6) as usize, u32_at(14) as usize, u32_at(22) as usize, u32_at(26) as usize)
    };
    if n_files == 0 || n_terms == 0 {
        return Vec::new();
    }
    let mut scored: Vec<(String, u32)> = Vec::new();
    let max_df = if n_files >= 50 { (n_files as f32 * 0.45) as u32 } else { u32::MAX };
    for qt in q_map.keys() {
        let qtb = qt.as_bytes();
        let mut lo = 0usize;
        let mut hi = n_terms;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let toff = terms_off + u32_at(tdir_off + mid * 4) as usize;
            let tlen = data[toff] as usize;
            let tb = &data[toff + 1..toff + 1 + tlen];
            match tb.cmp(qtb) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let df = u32_at(toff + 1 + tlen);
                    if df > 0 && df <= max_df {
                        scored.push((qt.clone(), df));
                    }
                    break;
                }
            }
        }
    }
    scored.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(k);
    scored.into_iter().map(|(t, _)| t).collect()
}

/// H172: expose `weighted_query_tokens` so callers parse the goal string only once.
pub fn weighted_query_tokens_pub(query: &str) -> crate::graph::FxHashMap<String, f32> {
    weighted_query_tokens(query)
}

/// Zero-IO variant of `query_inv_bm25` reusing an already-loaded `ZINV2`/`ZINV3` buffer.
pub fn query_inv_bm25_bytes(data: &[u8], query: &str, limit: usize) -> Vec<(String, f32)> {
    use crate::graph::read_varint;
    let q_counts_map = weighted_query_tokens(query);
    if q_counts_map.is_empty() {
        return Vec::new();
    }
    let is_zinv3 = data.len() >= 38 && data.starts_with(b"ZINV3\0");
    if is_zinv3 {
        return query_inv_bm25f_zinv3(data, &q_counts_map, limit);
    }
    let q_toks: Vec<String> = q_counts_map.keys().cloned().collect();
    if data.len() < 30 || !data.starts_with(b"ZINV2\0") {
        return Vec::new();
    }
    let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
    let n_files = u32_at(6) as usize;
    let avgdl = f32::from_le_bytes(data[10..14].try_into().unwrap()).max(1.0);
    let n_terms = u32_at(14) as usize;
    let files_off = u32_at(18) as usize;
    let tdir_off = u32_at(22) as usize;
    let terms_off = u32_at(26) as usize;
    let post_off = data
        .len()
        .min(terms_off + (0..n_terms).last().map(|_| 0).unwrap_or(0));
    let _ = post_off;
    if n_files == 0 || n_terms == 0 {
        return Vec::new();
    }

    // Parse file lengths table (only store dl; resolve path strings only for top-k hits!)
    let mut f_dl: Vec<f32> = Vec::with_capacity(n_files);
    let mut f_pos: Vec<(usize, usize)> = Vec::with_capacity(n_files);
    let mut cur = files_off;
    for _ in 0..n_files {
        if cur + 6 > data.len() { break; }
        let dl = u32_at(cur) as f32;
        let plen = u16::from_le_bytes(data[cur + 4..cur + 6].try_into().unwrap()) as usize;
        cur += 6;
        f_dl.push(dl);
        f_pos.push((cur, plen));
        cur += plen;
    }
    // Derive exact postings base from end of last term entry
    let last_t_off = terms_off + u32_at(tdir_off + (n_terms - 1) * 4) as usize;
    let last_tlen = data[last_t_off] as usize;
    let postings_base = last_t_off + 1 + last_tlen + 12;

    let mut q_counts: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
    for t in &q_toks {
        *q_counts.entry(t.as_str()).or_insert(0.0) += 1.0;
    }

    let mut scores = vec![0.0f32; n_files];
    let mut hits = vec![0u16; n_files];
    let k1 = 1.2f32;
    let b = 0.75f32;
    let n_f = n_files as f32;
    let total_q_uniq = q_counts.len().max(1) as f32;

    for (qt, q_mult) in q_counts {
        let qtb = qt.as_bytes();
        // O(log T) binary search over sorted term directory
        let mut lo = 0usize;
        let mut hi = n_terms;
        let mut found: Option<(u32, u32, u32)> = None;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let toff = terms_off + u32_at(tdir_off + mid * 4) as usize;
            let tlen = data[toff] as usize;
            let tb = &data[toff + 1..toff + 1 + tlen];
            match tb.cmp(qtb) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let meta = toff + 1 + tlen;
                    found = Some((u32_at(meta), u32_at(meta + 4), u32_at(meta + 8)));
                    break;
                }
            }
        }
        // H014: minimal EN stem fallback only when exact term is absent (DF=0)
        if found.is_none() {
            if let Some(stem) = light_en_stem(qt) {
                let sb = stem.as_bytes();
                let mut slo = 0usize;
                let mut shi = n_terms;
                while slo < shi {
                    let mid = slo + (shi - slo) / 2;
                    let toff = terms_off + u32_at(tdir_off + mid * 4) as usize;
                    let tlen = data[toff] as usize;
                    let tb = &data[toff + 1..toff + 1 + tlen];
                    match tb.cmp(sb) {
                        std::cmp::Ordering::Less => slo = mid + 1,
                        std::cmp::Ordering::Greater => shi = mid,
                        std::cmp::Ordering::Equal => {
                            let meta = toff + 1 + tlen;
                            found = Some((u32_at(meta), u32_at(meta + 4), u32_at(meta + 8)));
                            break;
                        }
                    }
                }
            }
        }
        let Some((df_u, p_rel, p_len)) = found else { continue };
        let df = df_u as f32;
        // H015: downweight repo-ubiquitous terms (dynamic stopwords)
        let df_ratio = df / n_f.max(1.0);
        if n_files >= 50 && df_ratio > 0.45 {
            continue;
        }
        // H018: cap extreme IDF from rare noise tokens (hashes/version strings)
        // H161: Adaptive q-log IDF deformation (q=0.85) sharpens rare identifier tail vs framework noise.
        let x = (n_f - df + 0.5) / (df + 0.5) + 1.0;
        const Q_IDF: f32 = 0.85;
        let idf = ((x.powf(1.0 - Q_IDF) - 1.0) / (1.0 - Q_IDF)).min(10.0);
        let start = postings_base + p_rel as usize;
        let end = (start + p_len as usize).min(data.len());
        let mut pos = start;
        let mut prev_fid = 0u32;
        let mut first = true;
        while pos < end {
            let Some(delta_fid) = read_varint(&data, &mut pos) else { break };
            let Some(tf_u) = read_varint(&data, &mut pos) else { break };
            let fid = if first { first = false; delta_fid } else { prev_fid + delta_fid };
            prev_fid = fid;
            let fi = fid as usize;
            if fi < f_dl.len() {
                let tf = tf_u as f32;
                let tf_norm = (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * f_dl[fi] / avgdl));
                scores[fi] += q_mult * idf * tf_norm;
                hits[fi] = hits[fi].saturating_add(1);
            }
        }
    }

    // Apply Lucene-style coordination factor so multi-term matches outrank single repeated terms
    let mut ranked: Vec<(usize, f32)> = scores
        .into_iter()
        .enumerate()
        .filter_map(|(i, s)| {
            if s > 0.0 {
                let coord = 0.65 + 0.35 * (hits[i] as f32 / total_q_uniq);
                Some((i, s * coord))
            } else {
                None
            }
        })
        .collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(limit);
    ranked
        .into_iter()
        .filter_map(|(i, s)| {
            let (po, pl) = *f_pos.get(i)?;
            let p = std::str::from_utf8(data.get(po..po + pl)?).ok()?;
            Some((p.to_string(), s))
        })
        .collect()
}

fn is_hist_stop(t: &str) -> bool {
    matches!(
        t,
        "this" | "that" | "with" | "from" | "into" | "when" | "then" | "than"
            | "have" | "been" | "more" | "only" | "also" | "some" | "what"
            | "feat" | "chore" | "docs" | "test" | "tests" | "merge" | "pull"
            | "request" | "commit" | "branch" | "update" | "updates" | "refactor"
            | "cleanup" | "clean" | "bump" | "version" | "minor" | "major"
            | "fix" | "fixes" | "fixed" | "add" | "adds" | "added" | "remove"
            | "make" | "use" | "using" | "used" | "support" | "change" | "changes"
    )
}

/// Build lightweight git history sidecar (`idx.hist`):
/// - `CO a\tb\tw`: co-change pairs weighted by `1/sqrt(commit_files)` (H073+H083)
/// - `MSG file\ttok1 tok2...`: commit-message tokens per file (H076)
/// Single `git log -n 500` call; silently skipped if not a git repo or `git` unavailable.
pub fn build_hist_index(root: &Path, hist_path: &Path) {
    use crate::graph::FxHashMap;
    if !root.join(".git").exists() {
        return;
    }
    let out = match std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["log", "-n", "500", "--name-only", "--pretty=format:__Z__%s"])
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return,
    };
    let text = String::from_utf8_lossy(&out);
    let mut co: FxHashMap<(String, String), f32> = FxHashMap::default();
    let mut msg_toks: FxHashMap<String, FxHashMap<String, f32>> = FxHashMap::default();

    let flush_commit = |commit_idx: usize,
                        subj: &str,
                        files: &[String],
                        co: &mut FxHashMap<(String, String), f32>,
                        msg_toks: &mut FxHashMap<String, FxHashMap<String, f32>>| {
        if files.is_empty() || files.len() > 20 {
            return;
        }
        // H166 (Repo Memory, ICLR 2026): exponential recency decay + bug-fix churn multiplier.
        let recency = (-(commit_idx as f32) / 250.0).exp();
        let subj_low = subj.to_ascii_lowercase();
        let is_fix = subj_low.contains("fix")
            || subj_low.contains("bug")
            || subj_low.contains("regression")
            || subj_low.contains("crash")
            || subj_low.contains("error")
            || subj_low.contains("broken")
            || subj_low.contains("panic")
            || subj_low.contains("hotfix");
        let fix_mult = if is_fix { 1.6f32 } else { 1.0f32 };
        let cw = recency * fix_mult;
        let w = cw / (files.len() as f32).sqrt();
        for i in 0..files.len() {
            for j in (i + 1)..files.len() {
                let (a, b) = if files[i] <= files[j] {
                    (files[i].as_str(), files[j].as_str())
                } else {
                    (files[j].as_str(), files[i].as_str())
                };
                *co.entry((a.to_string(), b.to_string())).or_insert(0.0) += w;
            }
        }
        // H165: camelCase/snake_case aware semantic memory tokens from commit subjects (skip pure nums/hex hashes).
        let mut toks: Vec<String> = split_ident_tokens(subj)
            .into_iter()
            .filter(|t| {
                t.len() >= 4
                    && !is_hist_stop(t)
                    && t.bytes().any(|b| b.is_ascii_alphabetic())
                    && !(t.len() >= 6 && t.bytes().all(|b| b.is_ascii_hexdigit()))
            })
            .collect();
        toks.sort();
        toks.dedup();
        if !toks.is_empty() {
            for f in files {
                let entry = msg_toks.entry(f.clone()).or_default();
                for t in &toks {
                    *entry.entry(t.clone()).or_insert(0.0) += cw;
                }
            }
        }
    };

    let mut cur_subj = String::new();
    let mut cur_files: Vec<String> = Vec::new();
    let mut commit_idx = 0usize;
    for line in text.lines() {
        if let Some(s) = line.strip_prefix("__Z__") {
            flush_commit(commit_idx, &cur_subj, &cur_files, &mut co, &mut msg_toks);
            if !cur_subj.is_empty() {
                commit_idx += 1;
            }
            cur_subj = s.to_string();
            cur_files.clear();
        } else {
            let f = line.trim();
            if !f.is_empty() && !Graph::is_noise_path(f) && cur_files.len() <= 21 {
                cur_files.push(f.to_string());
            }
        }
    }
    flush_commit(commit_idx, &cur_subj, &cur_files, &mut co, &mut msg_toks);

    let mut co_vec: Vec<((String, String), f32)> = co.into_iter().filter(|(_, w)| *w >= 0.4).collect();
    co_vec.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    co_vec.truncate(200);

    let mut buf = String::new();
    for ((a, b), w) in co_vec {
        buf.push_str(&format!("CO\t{a}\t{b}\t{w:.3}\n"));
    }
    let mut files_sorted: Vec<(String, FxHashMap<String, f32>)> = msg_toks.into_iter().collect();
    files_sorted.sort_by(|a, b| a.0.cmp(&b.0));
    for (f, tm) in files_sorted {
        let mut tv: Vec<(String, f32)> = tm.into_iter().collect();
        tv.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(&b.0)));
        tv.truncate(15);
        if !tv.is_empty() {
            let joined: Vec<&str> = tv.iter().map(|(t, _)| t.as_str()).collect();
            buf.push_str(&format!("MSG\t{f}\t{}\n", joined.join(" ")));
        }
    }
    let _ = fs::write(hist_path, buf);
}

/// Query `idx.hist` for conservative co-change and commit-message boosts.
pub fn query_hist_boost(hist_path: &Path, query: &str, seeds: &[&str]) -> Vec<(String, f32)> {
    let Ok(raw) = fs::read_to_string(hist_path) else {
        return Vec::new();
    };
    query_hist_boost_str(&raw, query, seeds)
}

/// Zero-IO variant of `query_hist_boost` operating on an already-loaded `idx.hist` buffer.
pub fn query_hist_boost_str(raw: &str, query: &str, seeds: &[&str]) -> Vec<(String, f32)> {
    use crate::graph::FxHashMap;
    let q_toks: HashSet<String> = crate::dsl::split_ident_tokens(query)
        .into_iter()
        .filter(|t| t.len() >= 4 && !is_hist_stop(t))
        .collect();
    let mut boosts: FxHashMap<String, f32> = FxHashMap::default();
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("CO\t") {
            let mut p = rest.split('\t');
            let (Some(a), Some(b), Some(ws)) = (p.next(), p.next(), p.next()) else { continue };
            let Ok(w) = ws.parse::<f32>() else { continue };
            let add = 0.03 * w.min(2.0);
            if seeds.contains(&a) {
                *boosts.entry(b.to_string()).or_insert(0.0) += add;
            }
            if seeds.contains(&b) {
                *boosts.entry(a.to_string()).or_insert(0.0) += add;
            }
        } else if let Some(rest) = line.strip_prefix("MSG\t") {
            if q_toks.is_empty() {
                continue;
            }
            let mut p = rest.split('\t');
            let (Some(f), Some(toks_s)) = (p.next(), p.next()) else { continue };
            let hits = toks_s.split(' ').filter(|t| q_toks.contains(*t)).count();
            if hits > 0 {
                let add = (0.015 * hits as f32).min(0.06);
                *boosts.entry(f.to_string()).or_insert(0.0) += add;
            }
        }
    }
    boosts.into_iter().map(|(k, v)| (k, v.min(0.08))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zinv3_flat_and_bm25f_field_weighting_works() {
        let files = vec![
            ("src/noise.rs".to_string(), "fn a() { /* token token */ }\n".to_string()),
            ("src/auth_token.rs".to_string(), "pub fn verify_session() -> bool { true }\n".to_string()),
            ("src/other.rs".to_string(), "fn unrelated() { let x = 1; }\n".to_string()),
        ];
        let pairs: Vec<(String, String)> = files.iter().map(|(p, c)| (p.clone(), c.clone())).collect();
        let tmp = std::env::temp_dir().join(format!("zincos_intel_z3_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        for (p, c) in &pairs {
            fs::write(tmp.join(p), c).unwrap();
        }
        let inv_path = tmp.join("idx.inv");
        let _g = crate::scan::scan_dir_with_inv(&tmp, Some(&inv_path));
        let bytes = fs::read(&inv_path).unwrap();
        assert!(bytes.starts_with(b"ZINV3\0"));

        let flat = FlatInv3::from_zinv3_bytes(&bytes).expect("FlatInv3 parse");
        assert_eq!(flat.n_files, 3);
        let q1: crate::graph::FxHashMap<String, f32> = weighted_query_tokens_pub("auth_token").into_iter().collect();
        let hits = query_inv_bm25f_zinv3(&bytes, &q1, 3);
        assert!(!hits.is_empty());
        assert_eq!(hits[0].0, "src/auth_token.rs", "path/sym field should outrank body noise: {hits:?}");

        let mut q2: crate::graph::FxHashMap<String, f32> = crate::graph::FxHashMap::default();
        q2.insert("sessio".to_string(), 1.0);
        let hits_prefix = query_inv_bm25f_zinv3(&bytes, &q2, 3);
        assert!(hits_prefix.iter().any(|(p, _)| p == "src/auth_token.rs"), "prefix fallback failed: {hits_prefix:?}");

        // Non-ASCII / CJK query must never panic on prefix slicing
        let mut sc = Vec::new();
        let mut touched = Vec::new();
        let _ = flat.query_bm25f("ログ解析 线程エラー", 3, &mut sc, &mut touched);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn hist_boost_handles_cochange_and_msg_tokens() {
        let hist = "CO\tsrc/a.rs\tsrc/b.rs\t1.5\nMSG\tsrc/c.rs\tsession timeout token\n";
        let boosts = query_hist_boost_str(hist, "fix session timeout", &["src/a.rs"]);
        let b_map: std::collections::HashMap<_, _> = boosts.into_iter().collect();
        assert!(b_map.get("src/b.rs").copied().unwrap_or(0.0) > 0.0, "expected co-change boost for src/b.rs");
        assert!(b_map.get("src/c.rs").copied().unwrap_or(0.0) > 0.0, "expected commit-msg boost for src/c.rs");
    }

    #[test]
    fn weighted_query_tokens_downweights_boilerplate() {
        let issue = "Crash in ParseHeader\nExpected behavior:\nshould not panic please\n";
        let toks = weighted_query_tokens_pub(issue);
        let map: std::collections::HashMap<_, _> = toks.into_iter().collect();
        assert!(map.get("parseheader").copied().unwrap_or(0.0) > 0.0 || map.get("parse").copied().unwrap_or(0.0) > 0.0);
        assert!(!map.contains_key("please"), "issue template stopword should be filtered");
    }
}
