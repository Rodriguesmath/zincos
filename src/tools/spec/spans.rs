use crate::scan::{extract_c_typedef_closing, strip_comments_line, Lang};
use crate::tools::MAX_EXTRACT_LINES;

/// Structural range separating declaration start, symbol name line, optional body, and declaration end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SymbolSpan {
    pub declaration_start: usize,
    pub name_line: usize,
    pub body_start: Option<usize>,
    pub body_end: Option<usize>,
    pub declaration_end: usize,
    pub truncated: bool,
}

fn py_scan_line(
    line: &str,
    in_triple: &mut Option<&'static str>,
    bracket_depth: &mut usize,
) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let mut single_quote: Option<u8> = None;
    let mut colon_at_zero: Option<usize> = None;
    while i < bytes.len() {
        if let Some(tq) = *in_triple {
            let tb = tq.as_bytes();
            if i + 2 < bytes.len() && &bytes[i..i + 3] == tb {
                *in_triple = None;
                i += 3;
            } else if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(q) = single_quote {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
            } else {
                if bytes[i] == q {
                    single_quote = None;
                }
                i += 1;
            }
            continue;
        }
        let b = bytes[i];
        if b == b'#' {
            break;
        }
        if i + 2 < bytes.len() && &bytes[i..i + 3] == b"\"\"\"" {
            *in_triple = Some("\"\"\"");
            i += 3;
            continue;
        }
        if i + 2 < bytes.len() && &bytes[i..i + 3] == b"'''" {
            *in_triple = Some("'''");
            i += 3;
            continue;
        }
        if b == b'"' || b == b'\'' {
            single_quote = Some(b);
            i += 1;
            continue;
        }
        match b {
            b'(' | b'[' | b'{' => *bracket_depth += 1,
            b')' | b']' | b'}' => *bracket_depth = bracket_depth.saturating_sub(1),
            b':' if *bracket_depth == 0 && colon_at_zero.is_none() => {
                colon_at_zero = Some(i);
            }
            _ => {}
        }
        i += 1;
    }
    colon_at_zero
}

fn py_find_decorator_start(lines: &[&str], def_idx: usize, base_indent: usize) -> usize {
    let mut decl_start = def_idx;
    let mut k = def_idx;
    let mut paren_balance: i32 = 0;
    while k > 0 {
        k -= 1;
        let ln = lines[k];
        let t = ln.trim();
        if t.is_empty() {
            if paren_balance == 0 {
                break;
            }
            continue;
        }
        let indent = ln.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        let mut in_str: Option<u8> = None;
        let bytes = ln.as_bytes();
        let mut bi = 0usize;
        let mut opens = 0i32;
        let mut closes = 0i32;
        while bi < bytes.len() {
            let b = bytes[bi];
            if let Some(q) = in_str {
                if b == b'\\' && bi + 1 < bytes.len() {
                    bi += 2;
                    continue;
                }
                if b == q {
                    in_str = None;
                }
                bi += 1;
                continue;
            }
            if b == b'#' {
                break;
            }
            if b == b'"' || b == b'\'' {
                in_str = Some(b);
            } else if matches!(b, b'(' | b'[' | b'{') {
                opens += 1;
            } else if matches!(b, b')' | b']' | b'}') {
                closes += 1;
            }
            bi += 1;
        }
        if paren_balance == 0 {
            if indent == base_indent && t.starts_with('@') {
                decl_start = k;
                continue;
            }
            if closes > opens && indent >= base_indent {
                paren_balance += closes - opens;
                continue;
            }
            break;
        } else {
            paren_balance += closes - opens;
            if paren_balance <= 0 {
                paren_balance = 0;
                if indent == base_indent && t.starts_with('@') {
                    decl_start = k;
                    continue;
                }
                break;
            }
        }
    }
    decl_start
}

fn compute_py_span(lines: &[&str], start_line: usize) -> SymbolSpan {
    let idx0 = start_line - 1;
    let first = lines[idx0];
    let trimmed0 = first.trim();
    let base_indent = first
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .count();
    let is_block_header = trimmed0.starts_with("def ")
        || trimmed0.starts_with("async def ")
        || trimmed0.starts_with("class ");

    let decl_start_idx = if is_block_header {
        py_find_decorator_start(lines, idx0, base_indent)
    } else {
        idx0
    };

    let mut in_triple: Option<&'static str> = None;
    let mut bracket_depth: usize = 0;
    let mut header_end_idx = idx0;
    let mut inline_body = false;

    if is_block_header {
        for (i, ln) in lines.iter().enumerate().skip(idx0) {
            let colon_pos = py_scan_line(ln, &mut in_triple, &mut bracket_depth);
            header_end_idx = i;
            if in_triple.is_none() && bracket_depth == 0 {
                if let Some(cp) = colon_pos {
                    let after = ln[cp + 1..].trim();
                    if !after.is_empty() && !after.starts_with('#') {
                        inline_body = true;
                    }
                    break;
                }
                if !ln.trim_end().ends_with('\\') && i > idx0 {
                    break;
                }
            }
        }
        if inline_body {
            let ln = header_end_idx + 1;
            return SymbolSpan {
                declaration_start: decl_start_idx + 1,
                name_line: start_line,
                body_start: Some(ln),
                body_end: Some(ln),
                declaration_end: ln,
                truncated: false,
            };
        }
    } else {
        py_scan_line(first, &mut in_triple, &mut bracket_depth);
    }

    let mut body_start: Option<usize> = None;
    let mut last_body_idx: Option<usize> = None;
    let scan_limit = (decl_start_idx + 10_000).min(lines.len());
    for (i, &ln) in lines
        .iter()
        .enumerate()
        .take(scan_limit)
        .skip(header_end_idx + 1)
    {
        let t = ln.trim();
        let was_in_multiline = in_triple.is_some() || bracket_depth > 0;
        if was_in_multiline {
            if body_start.is_none() {
                body_start = Some(i + 1);
            }
            last_body_idx = Some(i);
            py_scan_line(ln, &mut in_triple, &mut bracket_depth);
            continue;
        }
        if t.is_empty() {
            continue;
        }
        let indent = ln.chars().take_while(|c| *c == ' ' || *c == '\t').count();
        if indent <= base_indent {
            break;
        }
        if body_start.is_none() {
            body_start = Some(i + 1);
        }
        last_body_idx = Some(i);
        py_scan_line(ln, &mut in_triple, &mut bracket_depth);
    }

    let decl_end = last_body_idx.map(|i| i + 1).unwrap_or(header_end_idx + 1);
    SymbolSpan {
        declaration_start: decl_start_idx + 1,
        name_line: start_line,
        body_start,
        body_end: last_body_idx.map(|i| i + 1),
        declaration_end: decl_end,
        truncated: false,
    }
}

fn c_clean_lines(lines: &[&str]) -> Vec<String> {
    let mut in_block = false;
    lines
        .iter()
        .map(|l| strip_comments_line(l, Lang::C, &mut in_block))
        .collect()
}

fn compute_c_span(lines: &[&str], start_line: usize) -> SymbolSpan {
    let mut idx0 = start_line - 1;
    let raw0 = lines[idx0].trim();
    if raw0.starts_with('#') {
        let mut end = idx0;
        while end + 1 < lines.len() && lines[end].trim_end().ends_with('\\') {
            end += 1;
        }
        return SymbolSpan {
            declaration_start: start_line,
            name_line: start_line,
            body_start: None,
            body_end: None,
            declaration_end: end + 1,
            truncated: false,
        };
    }

    let cleaned = c_clean_lines(lines);
    let mut name_line = start_line;
    let eff0_trim = cleaned[idx0].trim();

    if eff0_trim.starts_with('}') && extract_c_typedef_closing(eff0_trim).is_some() {
        let mut rev_depth: i32 = 0;
        let mut found_start = None;
        for k in (0..=idx0).rev() {
            for b in cleaned[k].bytes().rev() {
                if b == b'}' {
                    rev_depth += 1;
                } else if b == b'{' {
                    rev_depth -= 1;
                }
            }
            if rev_depth <= 0 && cleaned[k].trim().starts_with("typedef ") {
                found_start = Some(k);
                break;
            }
        }
        if let Some(s) = found_start {
            idx0 = s;
        }
    }

    let start_trim = cleaned[idx0].trim();
    let needs_trailing_semi = start_trim.starts_with("typedef ")
        || start_trim.starts_with("struct ")
        || start_trim.starts_with("enum ")
        || start_trim.starts_with("union ")
        || start_trim.starts_with("class ");

    let mut brace_depth: i32 = 0;
    let mut paren_depth: i32 = 0;
    let mut saw_brace = false;
    let mut body_start: Option<usize> = None;
    let mut body_end: Option<usize> = None;
    let mut decl_end = idx0 + 1;
    let scan_limit = (idx0 + 10_000).min(lines.len());

    for (i, cleaned_line) in cleaned.iter().enumerate().take(scan_limit).skip(idx0) {
        let eff = cleaned_line.as_str();
        let mut closed_brace_here = false;
        let mut semi_after_close = false;
        let mut semi_at_zero = false;
        for b in eff.bytes() {
            match b {
                b'{' => {
                    if !saw_brace {
                        body_start = Some(i + 1);
                    }
                    brace_depth += 1;
                    saw_brace = true;
                }
                b'}' => {
                    brace_depth -= 1;
                    if saw_brace && brace_depth <= 0 {
                        body_end = Some(i + 1);
                        closed_brace_here = true;
                    }
                }
                b'(' if !saw_brace => paren_depth += 1,
                b')' if !saw_brace => paren_depth = (paren_depth - 1).max(0),
                b';' => {
                    if saw_brace && brace_depth <= 0 {
                        semi_after_close = true;
                    } else if !saw_brace && paren_depth == 0 {
                        semi_at_zero = true;
                    }
                }
                _ => {}
            }
        }
        decl_end = i + 1;
        if saw_brace && brace_depth <= 0 {
            if needs_trailing_semi {
                if semi_after_close {
                    if start_trim.starts_with("typedef ") {
                        name_line = i + 1;
                    }
                    break;
                }
            } else if closed_brace_here {
                break;
            }
        } else if !saw_brace && semi_at_zero {
            body_start = None;
            body_end = None;
            break;
        }
    }

    SymbolSpan {
        declaration_start: idx0 + 1,
        name_line,
        body_start,
        body_end,
        declaration_end: decl_end,
        truncated: false,
    }
}

fn compute_brace_span(lines: &[&str], lang: Option<Lang>, start_line: usize) -> SymbolSpan {
    let idx0 = start_line - 1;
    let mut in_block = false;
    if let Some(l) = lang {
        for ln in lines.iter().take(idx0) {
            let _ = strip_comments_line(ln, l, &mut in_block);
        }
    }
    let mut depth: i32 = 0;
    let mut saw_brace = false;
    let mut body_start: Option<usize> = None;
    let mut body_end: Option<usize> = None;
    let mut decl_end = idx0 + 1;
    let scan_limit = (idx0 + 10_000).min(lines.len());
    for (i, ln) in lines.iter().enumerate().take(scan_limit).skip(idx0) {
        let clean = match lang {
            Some(l) => strip_comments_line(ln, l, &mut in_block),
            None => (*ln).to_string(),
        };
        let mut saw_semi_top = false;
        for ch in clean.chars() {
            if ch == '{' {
                if !saw_brace {
                    body_start = Some(i + 1);
                }
                depth += 1;
                saw_brace = true;
            } else if ch == '}' {
                depth -= 1;
                if saw_brace && depth <= 0 {
                    body_end = Some(i + 1);
                }
            } else if ch == ';' && !saw_brace {
                saw_semi_top = true;
            }
        }
        decl_end = i + 1;
        if saw_brace && depth <= 0 {
            break;
        }
        if !saw_brace && saw_semi_top && matches!(lang, Some(Lang::Rs | Lang::Js)) {
            break;
        }
        if !saw_brace && i - idx0 >= 25 {
            break;
        }
    }
    SymbolSpan {
        declaration_start: start_line,
        name_line: start_line,
        body_start,
        body_end,
        declaration_end: decl_end,
        truncated: false,
    }
}

pub(crate) fn compute_symbol_span(
    lines: &[&str],
    lang: Option<Lang>,
    start_line: usize,
) -> SymbolSpan {
    let mut span = match lang {
        Some(Lang::Py) => compute_py_span(lines, start_line),
        Some(Lang::C) => compute_c_span(lines, start_line),
        _ => compute_brace_span(lines, lang, start_line),
    };
    // `///` sits above the item in Rust, outside the definition, so a slice started at the
    // `fn` line never showed the one paragraph that says what the function is for.
    if lang == Some(Lang::Rs) {
        span.declaration_start = rust_doc_start(lines, span.declaration_start);
    }
    if span.declaration_end.saturating_sub(span.declaration_start) + 1 > MAX_EXTRACT_LINES {
        span.truncated = true;
    }
    span
}

/// Walk up over the doc block and attributes attached to a Rust item.
///
/// Contiguity is the rule Rust itself uses: a blank line detaches a comment from the item
/// below it, so the walk stops there instead of dragging in the previous item's `}` or a
/// section divider.
fn rust_doc_start(lines: &[&str], decl_line: usize) -> usize {
    let mut start = decl_line;
    let mut i = decl_line;
    while i > 1 {
        let prev = lines[i - 2].trim();
        if prev.starts_with("///") || prev.starts_with("#[") {
            start = i - 1;
            i -= 1;
            continue;
        }
        if prev.ends_with("*/") && !prev.starts_with("/*!") {
            // A block doc is one unit: take it from its opener, not from its tail.
            let mut open = i - 1;
            while open > 1 && !lines[open - 2].trim().starts_with("/**") {
                open -= 1;
            }
            if open > 1 && lines[open - 2].trim().starts_with("/**") {
                start = open - 1;
                i = open - 1;
                continue;
            }
        }
        break;
    }
    start
}
