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

/// CoCoMIC-style cross-file callee signatures for an extracted file.
pub fn deps_for_file(file_path: &Path, idx_path: &Path, limit: usize) -> Option<String> {
    let g = Graph::load(idx_path).ok()?;
    let norm = file_path.to_string_lossy().replace('\\', "/");
    let fnode = g
        .nodes
        .iter()
        .find(|n| n.kind == Kind::File && (norm == n.path || norm.ends_with(&format!("/{}", n.path))))?;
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
    if lines.is_empty() {
        return None;
    }
    Some(format!("DEPS:\n{}\n", lines.join("\n")))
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

/// `zincos ctx "<task>" [-i idx] [-b tokens]` — SpecRover + CoCoMIC + RepoFuse + U-shape context pack.
pub fn cmd_ctx(task: &str, idx_path: &Path, budget_tokens: usize) -> Result<String, String> {
    let g = Graph::load(idx_path).map_err(|e| format!("load:{e}"))?;
    let seeds = bm25_scores(&g, task);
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
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    ranked.truncate(6);
    let ordered = u_shape_order(ranked);

    let budget_bytes = budget_tokens.max(120) * 4;
    let mut out = format!("CTX:{task} [U-shape,{budget_tokens}t]\n");
    let mut dep_seen = HashSet::new();
    let mut deps = Vec::new();

    for (path, _) in ordered {
        let mut block = format!("@ {path}\n");
        if let Some(syms) = file_syms.get_mut(&path) {
            syms.sort_by_key(|x| x.1);
            for (sid, ln, k, name) in syms.iter().take(4) {
                let p = Path::new(&path);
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

        if let Some(&fid) = file_id_map.get(&path) {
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
