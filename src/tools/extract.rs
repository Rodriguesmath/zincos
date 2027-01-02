use super::spec::{compute_symbol_span, parse_target_spec, resolve_file_symbol, TargetSelector};
use super::{log_gain, MAX_EXTRACT_LINES};
use crate::dsl::split_ident_tokens;
use crate::graph::{from_b36, Graph};
use crate::scan::{detect_lang_pub, Lang};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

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

/// A path that does not exist as typed may still name exactly one file in the index.
///
/// Tracebacks, pytest output and issue text print `tests/test_settings.py` or
/// `django/core/checks.py` without the repository prefix, so the spelling a model copies
/// out of them is a suffix, not a path. Resolving it here saves the `zincos f` turn that
/// would otherwise be the only way to learn the prefix. Ambiguity is reported, never
/// guessed: two files ending in the same suffix is a question for the caller.
fn resolve_path_suffix(idx_path: &Path, wanted: &str) -> Result<Option<PathBuf>, String> {
    let want = wanted.trim_start_matches("./").replace('\\', "/");
    let Ok(g) = Graph::load(idx_path) else {
        return Ok(None);
    };
    let tail = format!("/{want}");
    let mut hits: Vec<&str> = Vec::new();
    for n in &g.nodes {
        if n.kind != crate::graph::Kind::File {
            continue;
        }
        if (n.path == want || n.path.ends_with(&tail)) && !hits.contains(&n.path.as_str()) {
            hits.push(n.path.as_str());
        }
    }
    match hits.len() {
        0 => Ok(None),
        1 => Ok(Some(PathBuf::from(hits[0]))),
        n => Err(format!(
            "ambiguous path '{wanted}' matches {n} files: {} (add the prefix)",
            hits.iter().take(5).copied().collect::<Vec<_>>().join(", ")
        )),
    }
}

/// `zincos x <id|file:a-b|file:sym> [--lean] [--slice <var>] [--hint "<goal>"]`
pub fn cmd_extract(
    spec: &str,
    idx_path: &Path,
    lean: bool,
    slice_var: Option<&str>,
    hint: Option<&str>,
) -> Result<String, String> {
    if !spec.contains('/') && !spec.contains('.') && !spec.contains(':') {
        if let (Some(id), Ok(g)) = (from_b36(spec), Graph::load(idx_path)) {
            if (id as usize) < g.nodes.len() {
                let n = &g.nodes[id as usize];
                let repo_root = crate::security::infer_repo_root_or_cwd(idx_path);
                let Some(p) = crate::security::resolve_contained_index_path(&repo_root, &n.path)
                else {
                    return Err(format!(
                        "path excluded or outside repository root: {}",
                        n.path
                    ));
                };
                if p.is_file() {
                    return extract_from_line(&p, n.line as usize, &n.name, lean, slice_var, hint);
                }
            }
        }
    }

    let parsed = parse_target_spec(spec, None)?;
    let resolved = if Path::new(&parsed.path).is_file() {
        None
    } else {
        resolve_path_suffix(idx_path, &parsed.path)?
    };
    let p = Path::new(resolved.as_deref().unwrap_or(Path::new(&parsed.path)));
    if !p.is_file() {
        return Err(format!("not found: {}", parsed.path));
    }
    if resolved.is_some() {
        // The caller validated the spelling it typed; this one came from the index, so it
        // has to cross the same boundary rather than ride in on the resolver's trust.
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        crate::security::validate_cli_path(&cwd, p).map_err(|e| e.to_string())?;
    }

    match parsed.selector {
        TargetSelector::LineRange(a, b) => extract_range(p, a, b, lean, slice_var, hint),
        TargetSelector::Line(line_no) => {
            // The tag slot holds a symbol name on every other path, so a bare line number
            // read as a symbol called `520`. Name the definition that owns the line.
            let span = enclosing_span(p, line_no);
            let label = span
                .as_ref()
                .map(|s| s.name.as_str())
                .unwrap_or("top-level");
            let out = extract_from_line(p, line_no, label, lean, slice_var, hint)?;
            Ok(match span {
                Some(s) if s.start < line_no => format!(
                    "# inside {}:{} L{}-{}; use :{} for the whole body\n{out}",
                    s.kind, s.name, s.start, s.end, s.start
                ),
                _ => out,
            })
        }
        TargetSelector::Symbol {
            qualified_symbol,
            kind,
            occurrence,
            line_hint,
        } => {
            let raw = fs::read_to_string(p).map_err(|e| format!("read:{e}"))?;
            let resolved =
                resolve_file_symbol(p, &raw, &qualified_symbol, kind, occurrence, line_hint)?;
            extract_from_line(p, resolved.line, &resolved.qualified, lean, slice_var, hint)
        }
    }
}

/// Prefix a slice with the definition it landed inside.
///
/// An agent that guesses a line number usually guesses one that is *in* the function it
/// means, not the `fn` line itself, and a slice starting mid-body answers nothing: the
/// first slice of `push_ranked_line` at a line inside it is two lines of closing brace.
/// One comment line names the enclosing definition and the range to ask for instead, which
/// is cheaper than the round trip it replaces and does not change what was sliced.
fn enclosing_span(p: &Path, line_no: usize) -> Option<crate::scan::DefSpan> {
    let lang = crate::scan::detect_lang_pub(p)?;
    let raw = fs::read_to_string(p).ok()?;
    let spans = crate::scan::def_spans(&raw, lang);
    crate::scan::enclosing_def(&spans, line_no).cloned()
}

fn is_control_flow_header(t: &str) -> bool {
    let t = t.trim_start_matches('}').trim_start();
    t.starts_with("if ")
        || t.starts_with("if(")
        || t.starts_with("else")
        || t.starts_with("elif ")
        || t.starts_with("match ")
        || t.starts_with("switch ")
        || t.starts_with("switch(")
        || t.starts_with("for ")
        || t.starts_with("for(")
        || t.starts_with("while ")
        || t.starts_with("while(")
        || t == "loop {"
        || t.starts_with("loop ")
        || t.starts_with("try")
        || t.starts_with("except")
        || t.starts_with("catch")
        || t.starts_with("case ")
        || t.starts_with("default:")
        || t.starts_with("def ")
        || t.starts_with("async def ")
        || t.starts_with("fn ")
        || t.starts_with("pub fn ")
        || t.starts_with("pub(crate) fn ")
        || t.starts_with("async fn ")
        || t.starts_with("pub async fn ")
        || t.starts_with("function ")
        || t.starts_with("async function ")
        || t.starts_with("class ")
}

fn leading_indent(line: &str) -> usize {
    let mut n = 0usize;
    for b in line.bytes() {
        match b {
            b' ' => n += 1,
            b'\t' => n += 4,
            _ => break,
        }
    }
    n
}

/// SWE-Pruner style goal-hint filtering + repeated-line dedup (SWE-Pruner Pro).
/// Preserves enclosing control-flow headers (`if`/`match`/`for`/`while`/`else`) around kept lines
/// so early returns and guarded branches remain self-explanatory.
pub(super) fn hint_filter_lines(block: Vec<(usize, String)>, hint: &str) -> Vec<(usize, String)> {
    let toks: HashSet<String> = split_ident_tokens(hint)
        .into_iter()
        .filter(|t| t.len() >= 2)
        .collect();
    if toks.is_empty() {
        return block;
    }
    let n = block.len();
    let mut keep = vec![false; n];
    for (pos, (_, text)) in block.iter().enumerate() {
        let t = text.trim();
        let line_toks: HashSet<String> = split_ident_tokens(t).into_iter().collect();
        keep[pos] = pos == 0
            || t.starts_with("return ")
            || t.starts_with("throw ")
            || t.starts_with("raise ")
            || is_doc_summary_row(t)
            || line_toks.iter().any(|x| toks.contains(x));
    }
    // Preserve enclosing control-flow guards for every kept inner line.
    let base_keep = keep.clone();
    for i in 1..n {
        if !base_keep[i] {
            continue;
        }
        let mut min_ind = leading_indent(&block[i].1);
        if min_ind == 0 {
            continue;
        }
        for p in (1..i).rev() {
            let pt = block[p].1.trim();
            if pt.is_empty() || matches!(pt, "}" | "};" | "}," | ");" | ")") {
                continue;
            }
            let ind = leading_indent(&block[p].1);
            if ind < min_ind {
                min_ind = ind;
                if is_control_flow_header(pt) {
                    keep[p] = true;
                }
                if min_ind == 0 {
                    break;
                }
            }
        }
    }
    // A pruned slice with a handful of matched lines is a stub: the caller sees the
    // signature, a `[+NL]` and no code, so the next turn is a second `x` without `--hint`
    // and the pruning cost a call instead of saving tokens. `blend_stage2` at hint
    // "top ranked file by bm25 and ppr blend" kept three of twenty-eight lines -- the whole
    // blending logic, the reason the symbol was asked for, was inside a gap.
    // Only when the whole block still fits the answer: past `MAX_EXTRACT_LINES` the pruned
    // view is the only one that reaches a match near the end, so it keeps its job there.
    let matched = base_keep.iter().skip(1).filter(|k| **k).count();
    if n < MIN_PRUNABLE_LINES || (matched < MIN_PRUNED_MATCHES && n <= MAX_EXTRACT_LINES) {
        return block;
    }
    let mut kept = Vec::new();
    let mut skipped = 0usize;
    for (pos, (ln, text)) in block.into_iter().enumerate() {
        // A marker is not a line. Counting one as skipped added a phantom line to the
        // next gap, so `...[+4L]` could stand for three real lines.
        if ln == 0 {
            if skipped > 0 {
                kept.push((0, format!("...[+{skipped}L]")));
                skipped = 0;
            }
            kept.push((0, text));
            continue;
        }
        if keep[pos] {
            if skipped > 0 {
                kept.push((0, format!("...[+{skipped}L]")));
                skipped = 0;
            }
            kept.push((ln, text));
        } else {
            skipped += 1;
        }
    }
    if skipped > 0 {
        kept.push((0, format!("...[+{skipped}L]")));
    }
    kept
}

/// Below this many matched lines the pruned view is a stub, not a summary.
const MIN_PRUNED_MATCHES: usize = 4;

/// Pruning a short block saves few tokens and risks the whole body.
const MIN_PRUNABLE_LINES: usize = 12;

/// A one-line docstring carries the function's contract, so a hint filter that shares no
/// word with it must not drop it: the line already stands in for a whole prose block, and
/// dropping it leaves the caller with code and no stated intent.
fn is_doc_summary_row(t: &str) -> bool {
    ["\"\"\"", "'''"]
        .iter()
        .any(|d| t.starts_with(d) && t.ends_with(d) && t.len() > d.len() * 2)
}

/// LLMLingua-2 + Selective Context: collapse multi-line docstrings to 1st line and monotonous runs.
fn lean_collapse(
    rows: Vec<(usize, String)>,
    lang: Option<Lang>,
    collapse_runs: bool,
) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut in_doc = false;
    let mut doc_delim = "";
    let mut doc_skipped = 0usize;
    // `"""` on a line of its own says nothing; the sentence one line below it is the
    // function's contract. The opener is rewritten to carry that sentence, so the
    // docstring costs one line instead of vanishing into a bare delimiter.
    let mut doc_bare_opener: Option<(usize, String)> = None;
    let mut doc_summary: Option<String> = None;
    let mut run_sig: Option<(usize, char)> = None;
    let mut run_count = 0usize;
    let mut run_buf: Vec<(usize, String)> = Vec::new();

    let flush_run = |out: &mut Vec<(usize, String)>, buf: &mut Vec<(usize, String)>| {
        if buf.len() >= 5 {
            out.push(buf[0].clone());
            out.push((0, format!("...[+{}L sim]", buf.len() - 2)));
            out.push(buf[buf.len() - 1].clone());
        } else {
            out.append(buf);
        }
        buf.clear();
    };

    for (ln, text) in rows {
        if ln == 0 {
            flush_run(&mut out, &mut run_buf);
            run_sig = None;
            run_count = 0;
            out.push((ln, text));
            continue;
        }
        let t = text.trim();
        if matches!(lang, Some(Lang::Py)) {
            if in_doc {
                if t.contains(doc_delim) {
                    in_doc = false;
                    // The closing delimiter is elided as well; leaving it out of the
                    // count made every `...[+NL doc]` one line short.
                    doc_skipped += 1;
                    if let Some((open_ln, open_text)) = doc_bare_opener.take() {
                        let indent = &open_text[..open_text.len() - open_text.trim_start().len()];
                        match doc_summary.take() {
                            Some(sum) => {
                                // The sentence rides on the opener's line number, so the
                                // summary line joins the elided range.
                                doc_skipped += 1;
                                out.push((open_ln, format!("{indent}{doc_delim}{sum}{doc_delim}")));
                            }
                            None => out.push((open_ln, open_text)),
                        }
                    }
                    if doc_skipped > 0 {
                        out.push((0, format!("...[+{doc_skipped}L doc]")));
                        doc_skipped = 0;
                    }
                } else if doc_summary.is_none() && !t.is_empty() && doc_bare_opener.is_some() {
                    doc_summary = Some(t.to_string());
                } else {
                    doc_skipped += 1;
                }
                continue;
            }
            for delim in ["\"\"\"", "'''"] {
                if t.starts_with(delim) && t.matches(delim).count() == 1 {
                    flush_run(&mut out, &mut run_buf);
                    run_sig = None;
                    run_count = 0;
                    let bare = t == delim;
                    if !bare {
                        out.push((ln, text.clone()));
                    }
                    in_doc = true;
                    doc_delim = delim;
                    doc_summary = None;
                    doc_bare_opener = bare.then(|| (ln, text.clone()));
                    break;
                }
            }
            if in_doc {
                continue;
            }
        }
        if is_low_entropy_comment(t, lang) {
            continue;
        }
        let indent = text.bytes().take_while(|&b| b == b' ').count();
        let last_ch = t.chars().last().unwrap_or(' ');
        let is_data_line =
            collapse_runs && matches!(last_ch, ',' | ';') && !t.starts_with("return ");
        let sig = if is_data_line {
            Some((indent, last_ch))
        } else {
            None
        };
        if sig.is_some() && sig == run_sig {
            run_count += 1;
            run_buf.push((ln, text));
        } else {
            flush_run(&mut out, &mut run_buf);
            run_sig = sig;
            run_count = if sig.is_some() { 1 } else { 0 };
            if sig.is_some() {
                run_buf.push((ln, text));
            } else {
                out.push((ln, text));
            }
        }
        let _ = run_count;
    }
    flush_run(&mut out, &mut run_buf);
    if let Some((open_ln, open_text)) = doc_bare_opener.take() {
        out.push((open_ln, open_text));
    }
    if doc_skipped > 0 {
        out.push((0, format!("...[+{doc_skipped}L doc]")));
    }
    out
}

/// Minimum symbol length (in lines) before `--lean` elides internal lines.
const LEAN_MIN_LINES: usize = 25;

fn render_block(
    block: &[(usize, &str)],
    lang: Option<Lang>,
    lean: bool,
    slice_var: Option<&str>,
    hint: Option<&str>,
) -> String {
    let mut rows: Vec<(usize, String)> = if let Some(v) = slice_var {
        slice_lines(block, v)
    } else {
        block.iter().map(|&(ln, t)| (ln, t.to_string())).collect()
    };
    let is_long = block.len() >= LEAN_MIN_LINES;
    if lean {
        // Prose first. `hint_filter_lines` keeps any line that shares a token with the
        // goal, and a docstring shares tokens by construction -- so a 300-line docstring
        // won every match, the filter kept its lines one by one, and the code the caller
        // asked for was elided. Collapsing the docstring first turns it into one summary
        // line plus `...[+NL doc]`, and the tokens the filter spends go to code.
        rows = lean_collapse(rows, lang, is_long);
    }
    if let Some(h) = hint {
        if !lean || is_long {
            rows = hint_filter_lines(rows, h);
        }
    }
    // Merge adjacent plain elision markers (`...[+aL]` followed by `...[+bL]`) so output stays compact.
    let mut merged: Vec<(usize, String)> = Vec::with_capacity(rows.len());
    for (ln, text) in rows {
        if ln == 0 {
            if let Some(cur_n) = text
                .strip_prefix("...[+")
                .and_then(|s| s.strip_suffix("L]"))
                .and_then(|n| n.parse::<usize>().ok())
            {
                if let Some((0, prev_t)) = merged.last_mut() {
                    if let Some(prev_n) = prev_t
                        .strip_prefix("...[+")
                        .and_then(|s| s.strip_suffix("L]"))
                        .and_then(|n| n.parse::<usize>().ok())
                    {
                        *prev_t = format!("...[+{}L]", prev_n + cur_n);
                        continue;
                    }
                }
            }
        }
        merged.push((ln, text));
    }
    let rows = merged;
    let mut out = String::new();
    let mut prev_text: Option<String> = None;
    let mut rep = 0usize;
    for (ln, text) in rows {
        if ln == 0 {
            if rep > 0 {
                out.push_str(&format!("  [x{}]\n", rep + 1));
                rep = 0;
            }
            out.push_str(&format!("  {text}\n"));
            prev_text = None;
            continue;
        }
        let rendered = if lean { lean_line(&text) } else { text };
        if lean && prev_text.as_deref() == Some(rendered.as_str()) {
            rep += 1;
            continue;
        }
        if rep > 0 {
            out.push_str(&format!("  [x{}]\n", rep + 1));
            rep = 0;
        }
        prev_text = if lean { Some(rendered.clone()) } else { None };
        out.push_str(&format!("{ln}|{rendered}\n"));
    }
    if rep > 0 {
        out.push_str(&format!("  [x{}]\n", rep + 1));
    }
    out
}

fn format_tags(lean: bool, slice_var: Option<&str>, hint: Option<&str>, truncated: bool) -> String {
    let mut tags = Vec::new();
    if lean {
        tags.push("lean".to_string());
    }
    if let Some(v) = slice_var {
        tags.push(format!("slice:{v}"));
    }
    if let Some(h) = hint {
        tags.push(format!("hint:{h}"));
    }
    if truncated {
        tags.push("truncated".to_string());
    }
    if tags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", tags.join(","))
    }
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
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
        let after_ok = end >= line.len()
            || !line[end..]
                .chars()
                .next()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
        if before_ok && after_ok {
            return true;
        }
        start = abs + ident.len().max(1);
    }
    false
}

fn extract_lhs_idents(lhs: &str) -> Vec<String> {
    let mut s = lhs.trim();
    for kw in [
        "if ", "while ", "export ", "const ", "let ", "var ", "mut ", "ref ",
    ] {
        while let Some(rest) = s.strip_prefix(kw) {
            s = rest.trim_start();
        }
    }
    // Strip top-level type annotation (`x: Type` or `(a, b): (T, U)`), preserving `{ a: alias }`.
    let mut depth_brace = 0usize;
    let mut depth_paren = 0usize;
    let mut depth_brack = 0usize;
    let mut top_colon: Option<usize> = None;
    for (idx, ch) in s.char_indices() {
        match ch {
            '{' => depth_brace += 1,
            '}' => depth_brace = depth_brace.saturating_sub(1),
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '[' => depth_brack += 1,
            ']' => depth_brack = depth_brack.saturating_sub(1),
            ':' if depth_brace == 0 && depth_paren == 0 && depth_brack == 0 => {
                top_colon = Some(idx);
                break;
            }
            _ => {}
        }
    }
    if let Some(c) = top_colon {
        s = s[..c].trim();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &s[start..i];
            let mut j = i;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let next_ch = bytes.get(j).copied();
            // Skip field-rename key (`field: alias`), enum/struct constructors (`Some(x)`, `Foo { x }`), keywords, and `_`.
            let is_ctor = matches!(next_ch, Some(b'(') | Some(b'{') | Some(b':'));
            let is_kw = matches!(
                ident,
                "_" | "let"
                    | "const"
                    | "var"
                    | "mut"
                    | "ref"
                    | "if"
                    | "while"
                    | "for"
                    | "in"
                    | "pub"
            );
            if !is_ctor && !is_kw && ident.len() <= 32 {
                out.push(ident.to_string());
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Lightweight taint/dependency slice inside an extracted block
/// (supports tuple/struct/array destructuring, `for`, 1-hop backward RHS dependencies, and enclosing control-flow guards).
pub(super) fn slice_lines(block: &[(usize, &str)], var: &str) -> Vec<(usize, String)> {
    use std::collections::HashSet;
    let n = block.len();
    let mut tracked: HashSet<String> = HashSet::new();
    tracked.insert(var.to_string());
    let mut keep = vec![false; n];
    for (pos, &(_, text)) in block.iter().enumerate() {
        let t = text.trim();
        let hit =
            pos == 0 || t.starts_with("return ") || tracked.iter().any(|v| contains_ident(text, v));
        if hit {
            // Propagate `for <pat> in <tracked>` bindings.
            if let Some(rest) = t.strip_prefix("for ") {
                if let Some((pat, iter_expr)) = rest.split_once(" in ") {
                    if tracked.iter().any(|v| contains_ident(iter_expr, v)) {
                        for id in extract_lhs_idents(pat) {
                            tracked.insert(id);
                        }
                    }
                }
            }
            // Propagate LHS assignment & destructuring (`let (a, b) = <tracked>`, `const { x } = <tracked>`, `if let Some(v) = <tracked>`).
            if let Some((lhs, rhs)) = t.split_once('=') {
                if !rhs.starts_with('=')
                    && !lhs.ends_with(['!', '<', '>'])
                    && tracked.iter().any(|v| contains_ident(rhs, v))
                {
                    for id in extract_lhs_idents(lhs) {
                        tracked.insert(id);
                    }
                }
            }
            keep[pos] = true;
        }
    }
    // 1-hop backward data dependency: if a kept line references an identifier defined by an earlier
    // assignment in the same block (e.g. `dev->t_fine = var1 + var2;` needs `var2 = ...`), pull it in.
    let mut rhs_needed: HashSet<String> = HashSet::new();
    for (pos, &(_, text)) in block.iter().enumerate() {
        if !keep[pos] || pos == 0 {
            continue;
        }
        let t = text.trim();
        let rhs_slice = t
            .split_once('=')
            .filter(|(l, r)| !r.starts_with('=') && !l.ends_with(['!', '<', '>']))
            .map(|(_, r)| r)
            .unwrap_or(t);
        let bytes = rhs_slice.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                let s = i;
                i += 1;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let id = &rhs_slice[s..i];
                if id.len() >= 2 && id.len() <= 32 && !tracked.contains(id) {
                    rhs_needed.insert(id.to_string());
                }
            } else {
                i += 1;
            }
        }
    }
    if !rhs_needed.is_empty() {
        for (pos, &(_, text)) in block.iter().enumerate() {
            if keep[pos] || pos == 0 {
                continue;
            }
            let t = text.trim();
            if let Some((lhs, rhs)) = t.split_once('=') {
                if !rhs.starts_with('=') && !lhs.ends_with(['!', '<', '>']) {
                    let lhs_ids = extract_lhs_idents(lhs);
                    if lhs_ids.iter().any(|id| rhs_needed.contains(id)) {
                        keep[pos] = true;
                    }
                }
            }
        }
    }
    // Preserve enclosing control-flow headers around every kept line so guarded returns are never orphaned.
    let base_keep = keep.clone();
    for i in 1..n {
        if !base_keep[i] {
            continue;
        }
        let mut min_ind = leading_indent(block[i].1);
        if min_ind == 0 {
            continue;
        }
        for p in (1..i).rev() {
            let pt = block[p].1.trim();
            if pt.is_empty() || matches!(pt, "}" | "};" | "}," | ");" | ")") {
                continue;
            }
            let ind = leading_indent(block[p].1);
            if ind < min_ind {
                min_ind = ind;
                if is_control_flow_header(pt) {
                    keep[p] = true;
                }
                if min_ind == 0 {
                    break;
                }
            }
        }
    }
    block
        .iter()
        .enumerate()
        .filter(|(pos, _)| keep[*pos])
        .map(|(_, &(ln, text))| (ln, text.to_string()))
        .collect()
}

fn extract_range(
    p: &Path,
    start: usize,
    end: usize,
    lean: bool,
    slice_var: Option<&str>,
    hint: Option<&str>,
) -> Result<String, String> {
    let raw = fs::read_to_string(p).map_err(|e| format!("read:{e}"))?;
    let lang = detect_lang_pub(p);
    let s = start.max(1);
    let req_end = end.max(s);
    let max_end = s.saturating_add(MAX_EXTRACT_LINES - 1);
    let truncated = req_end > max_end;
    let e = req_end.min(max_end);
    let block: Vec<(usize, &str)> = raw
        .lines()
        .enumerate()
        .filter_map(|(i, l)| {
            let ln = i + 1;
            if ln >= s && ln <= e {
                Some((ln, l))
            } else {
                None
            }
        })
        .collect();
    let mut out = format!(
        "{}#{s}-{e}{}\n",
        crate::tools::display_path(p),
        format_tags(lean, slice_var, hint, truncated)
    );
    out.push_str(&render_block(&block, lang, lean, slice_var, hint));
    if truncated {
        out.push_str(&format!(
            "  ...[truncated at {MAX_EXTRACT_LINES}L; full L{s}-L{req_end}]\n"
        ));
    }
    log_gain("x", raw.len(), out.len());
    Ok(out)
}

pub(super) fn extract_from_line(
    p: &Path,
    start_line: usize,
    label: &str,
    lean: bool,
    slice_var: Option<&str>,
    hint: Option<&str>,
) -> Result<String, String> {
    const MAX_FILTERED_SCAN_LINES: usize = 1500;
    let raw = fs::read_to_string(p).map_err(|e| format!("read:{e}"))?;
    let lines: Vec<&str> = raw.lines().collect();
    if start_line == 0 || start_line > lines.len() {
        return Err(format!(
            "line {start_line} out of range (file has {} lines)",
            lines.len()
        ));
    }
    let lang = detect_lang_pub(p);
    let span = compute_symbol_span(&lines, lang, start_line);
    let eff_start = span.declaration_start.max(1);
    let full_end = span.declaration_end.min(lines.len()).max(eff_start);
    let filtering = hint.is_some() || slice_var.is_some();
    let scan_end = if filtering {
        eff_start
            .saturating_add(MAX_FILTERED_SCAN_LINES - 1)
            .min(full_end)
    } else if span.truncated {
        eff_start
            .saturating_add(MAX_EXTRACT_LINES - 1)
            .min(full_end)
    } else {
        full_end
    };

    let block: Vec<(usize, &str)> = lines
        .iter()
        .enumerate()
        .take(scan_end)
        .skip(eff_start - 1)
        .map(|(i, l)| (i + 1, *l))
        .collect();
    let rendered_full = render_block(&block, lang, lean, slice_var, hint);
    let (rendered, was_truncated, header_end) = if filtering {
        let rendered_lines: Vec<&str> = rendered_full.lines().collect();
        if rendered_lines.len() > MAX_EXTRACT_LINES {
            let mut cut = rendered_lines[..MAX_EXTRACT_LINES].join("\n");
            cut.push('\n');
            (cut, true, scan_end)
        } else {
            let scan_trunc = scan_end < full_end;
            (rendered_full, scan_trunc, scan_end)
        }
    } else {
        (rendered_full, span.truncated, scan_end)
    };
    let mut out = format!(
        "{}#{eff_start}-{header_end} ({label}){}\n",
        crate::tools::display_path(p),
        format_tags(lean, slice_var, hint, was_truncated)
    );
    out.push_str(&rendered);
    if was_truncated {
        out.push_str(&format!(
            "  ...[truncated at {MAX_EXTRACT_LINES}L; full L{eff_start}-L{full_end}]\n"
        ));
    }
    log_gain("x", raw.len(), out.len());
    Ok(out)
}
