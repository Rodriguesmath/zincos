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

/// CoCoMIC-style cross-file callee signatures for an extracted file.
pub fn deps_for_file(file_path: &Path, idx_path: &Path, limit: usize, use_seen: bool) -> Option<String> {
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
    let label: String = task.chars().take(48).collect();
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
    collect_mtimes(root, root, &mut entries);
    entries.sort();
    entries.join("\n")
}

fn collect_mtimes(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
        if p.is_dir() {
            if crate::scan::is_skipped_dir(name) || name.starts_with('.') || crate::scan::is_venv_dir(&p) {
                continue;
            }
            collect_mtimes(root, &p, out);
        } else if detect_lang_pub(&p).is_some() {
            if let Ok(meta) = fs::metadata(&p) {
                let mt = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
                out.push(format!("{rel}\t{mt}\t{}", meta.len()));
            }
        }
    }
}

/// Zero-alloc ASCII identifier-subtoken scanner (camelCase + snake_case -> lowercase).
fn for_each_body_token(bytes: &[u8], mut f: impl FnMut(&str)) {
    let mut tok = [0u8; 48];
    let mut len = 0usize;
    let mut prev_lower_or_digit = false;

    let flush = |tok: &mut [u8; 48], len: &mut usize, f: &mut dyn FnMut(&str)| {
        if *len >= 2 {
            if let Ok(s) = std::str::from_utf8(&tok[..*len]) {
                f(s);
            }
        }
        *len = 0;
    };

    for &b in bytes {
        if !b.is_ascii_alphanumeric() {
            flush(&mut tok, &mut len, &mut f);
            prev_lower_or_digit = false;
            continue;
        }
        let is_upper = b.is_ascii_uppercase();
        if is_upper && prev_lower_or_digit && len > 0 {
            flush(&mut tok, &mut len, &mut f);
        }
        if len < tok.len() {
            tok[len] = b.to_ascii_lowercase();
            len += 1;
        } else {
            // Token longer than 48 bytes: drop overflow cleanly
            len = 0;
            prev_lower_or_digit = false;
            continue;
        }
        prev_lower_or_digit = b.is_ascii_lowercase() || b.is_ascii_digit();
    }
    flush(&mut tok, &mut len, &mut f);
}

/// Build a compact inverted body/docstring/string index (`{idx}.inv`) for non-noise code files.
/// Zero external deps; reuses buffers, zero-alloc tokenizer, caps per-file read to 32 KB.
pub fn build_inv_index(root: &Path, inv_path: &Path) -> io::Result<()> {
    use std::collections::HashMap;
    use std::fmt::Write as _;
    let mut files: Vec<(String, usize)> = Vec::new();
    let mut postings: HashMap<String, Vec<(u32, u16)>> = HashMap::new();
    let mut buf = vec![0u8; 32768];
    let mut tf_map: HashMap<String, u16> = HashMap::with_capacity(256);
    collect_inv_files(root, root, &mut files, &mut postings, &mut buf, &mut tf_map);
    let n = files.len();
    let total_dl: usize = files.iter().map(|(_, dl)| *dl).sum();
    let avgdl = if n > 0 { total_dl as f32 / n as f32 } else { 1.0 };
    let max_df = if n >= 20 { (n as f32 * 0.60) as usize } else { n + 1 };

    let mut out = String::with_capacity(n * 32 + postings.len() * 24);
    let _ = writeln!(out, "ZINV1\n{n} {avgdl:.2}");
    for (rel, dl) in &files {
        let _ = writeln!(out, "F\t{rel}\t{dl}");
    }
    let mut terms: Vec<(&str, &Vec<(u32, u16)>)> = postings
        .iter()
        .filter(|(_, ps)| !ps.is_empty() && ps.len() <= max_df)
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    terms.sort_unstable_by(|a, b| a.0.cmp(b.0));
    for (term, ps) in terms {
        out.push_str("T\t");
        out.push_str(term);
        out.push('\t');
        for (i, (fid, tf)) in ps.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(out, "{fid}:{tf}");
        }
        out.push('\n');
    }
    if let Some(parent) = inv_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(inv_path, out)
}

fn collect_inv_files(
    root: &Path,
    dir: &Path,
    files: &mut Vec<(String, usize)>,
    postings: &mut std::collections::HashMap<String, Vec<(u32, u16)>>,
    buf: &mut Vec<u8>,
    tf_map: &mut std::collections::HashMap<String, u16>,
) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
        if p.is_dir() {
            if crate::scan::is_skipped_dir(name) || name.starts_with('.') || crate::scan::is_venv_dir(&p) {
                continue;
            }
            collect_inv_files(root, &p, files, postings, buf, tf_map);
            continue;
        }
        let Some(lang) = detect_lang_pub(&p) else { continue };
        if matches!(lang, Lang::Md) {
            continue;
        }
        let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
        if Graph::is_noise_path(&rel) {
            continue;
        }
        let Ok(mut f) = fs::File::open(&p) else { continue };
        buf.resize(32768, 0);
        let Ok(nread) = f.read(buf) else { continue };

        tf_map.clear();
        let mut dl = 0usize;
        for_each_body_token(&buf[..nread], |t| {
            if crate::dsl::is_q_stop(t) || t.bytes().all(|b| b.is_ascii_digit()) {
                return;
            }
            dl += 1;
            if let Some(c) = tf_map.get_mut(t) {
                *c = c.saturating_add(1);
            } else {
                tf_map.insert(t.to_string(), 1);
            }
        });
        // Include path tokens with small boost
        for_each_body_token(rel.as_bytes(), |t| {
            if crate::dsl::is_q_stop(t) || t.bytes().all(|b| b.is_ascii_digit()) {
                return;
            }
            dl += 1;
            if let Some(c) = tf_map.get_mut(t) {
                *c = c.saturating_add(2);
            } else {
                tf_map.insert(t.to_string(), 2);
            }
        });
        if dl == 0 {
            continue;
        }
        let fid = files.len() as u32;
        files.push((rel, dl));
        for (term, tf) in tf_map.drain() {
            postings.entry(term).or_default().push((fid, tf));
        }
    }
}

/// Query `{idx}.inv` with BM25 (k1=1.2, b=0.75) using streaming BufReader + early exit
/// (terms are sorted, so reading stops right after the lexicographically largest query token).
pub fn query_inv_bm25(inv_path: &Path, query: &str, limit: usize) -> Vec<(String, f32)> {
    use std::io::{BufRead, BufReader};
    let Ok(file) = fs::File::open(inv_path) else {
        return Vec::new();
    };
    let q_toks: Vec<String> = split_ident_tokens(query)
        .into_iter()
        .filter(|t| t.len() >= 2 && !crate::dsl::is_q_stop(t.as_str()))
        .collect();
    if q_toks.is_empty() {
        return Vec::new();
    }
    let q_set: HashSet<&str> = q_toks.iter().map(String::as_str).collect();
    let max_q = q_set.iter().copied().max().unwrap_or("");

    let mut reader = BufReader::with_capacity(65536, file);
    let mut line = String::with_capacity(256);
    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim_end() != "ZINV1" {
        return Vec::new();
    }
    line.clear();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return Vec::new();
    }
    let mut hp = line.split_whitespace();
    let n_files: usize = hp.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let avgdl: f32 = hp.next().and_then(|s| s.parse::<f32>().ok()).unwrap_or(1.0).max(1.0);
    if n_files == 0 {
        return Vec::new();
    }

    let mut files: Vec<(String, f32)> = Vec::with_capacity(n_files);
    let mut scores = vec![0.0f32; n_files];
    let k1 = 1.2f32;
    let b = 0.75f32;
    let n_f = n_files as f32;

    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let ln = line.trim_end_matches(&['\n', '\r'][..]);
        if let Some(rest) = ln.strip_prefix("F\t") {
            if let Some((path, dl_s)) = rest.rsplit_once('\t') {
                let dl: f32 = dl_s.parse().unwrap_or(1.0);
                files.push((path.to_string(), dl));
            }
        } else if let Some(rest) = ln.strip_prefix("T\t") {
            let Some((term, plist)) = rest.split_once('\t') else { continue };
            if term > max_q {
                break;
            }
            if !q_set.contains(term) {
                continue;
            }
            let q_mult = q_toks.iter().filter(|t| t.as_str() == term).count() as f32;
            let entries: Vec<(usize, f32)> = plist
                .split(',')
                .filter_map(|pair| {
                    let (fid_s, tf_s) = pair.split_once(':')?;
                    Some((fid_s.parse::<usize>().ok()?, tf_s.parse::<f32>().ok()?))
                })
                .collect();
            let df = entries.len() as f32;
            let idf = ((n_f - df + 0.5) / (df + 0.5) + 1.0).ln();
            for (fid, tf) in entries {
                if let Some((_, dl)) = files.get(fid) {
                    scores[fid] += q_mult * idf * (tf * (k1 + 1.0))
                        / (tf + k1 * (1.0 - b + b * (*dl) / avgdl));
                }
            }
        }
    }

    let mut ranked: Vec<(String, f32)> = files
        .into_iter()
        .enumerate()
        .filter_map(|(i, (p, _))| {
            let s = scores[i];
            if s > 0.0 { Some((p, s)) } else { None }
        })
        .collect();
    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    ranked.truncate(limit);
    ranked
}
