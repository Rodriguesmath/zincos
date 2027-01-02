use super::log_gain;
use crate::scan::{
    detect_lang_pub, extract_c_typedef_closing, extract_cpp_member_def, extract_def_pub,
    strip_comments_keep_strings, strip_comments_line, Lang,
};
use std::fs;
use std::path::Path;

/// `zincos sig <file>` — Repomix-style full signatures/types without function bodies.
#[cfg(test)]
pub fn cmd_sig(target: &Path) -> Result<String, String> {
    cmd_sig_opts(target, false)
}

/// Signature extractor with optional `--compact` minification (H132),
/// Go struct field folding >15 fields (H136), and TS/JS union folding >5 branches (H137).
pub fn cmd_sig_opts(target: &Path, compact: bool) -> Result<String, String> {
    if target.is_dir() {
        return Err(format!(
            "is a directory; `zincos sig` lists one file, `zincos m {}` maps a tree",
            target.display()
        ));
    }
    if !target.is_file() {
        return Err(format!("not found: {}", target.display()));
    }
    let raw = fs::read_to_string(target).map_err(|e| format!("read:{e}"))?;
    let Some(lang) = detect_lang_pub(target) else {
        return Err("unsupported file type".to_string());
    };
    let lines: Vec<&str> = raw.lines().collect();
    let mut out = format!(
        "{} {}L [sig]\n",
        crate::tools::display_path(target),
        lines.len()
    );
    let mut i = 0;
    let mut brace_depth: usize = 0;
    let mut cur_impl: Option<(String, usize)> = None;
    let mut cur_cpp_class: Option<(String, usize)> = None;
    let mut pending_cpp_class: Option<String> = None;
    let mut in_block_comment = false;
    let mut in_c_typedef = false;
    let mut c_typedef_depth: usize = 0;
    let mut c_typedef_start: usize = 0;
    let mut c_typedef_saw_brace = false;
    let mut c_typedef_awaiting_alias = false;
    let update_braces = |line: &str,
                         depth: &mut usize,
                         cur_impl: &mut Option<(String, usize)>,
                         cur_cpp: &mut Option<(String, usize)>| {
        for b in line.bytes() {
            if b == b'{' {
                *depth += 1;
            } else if b == b'}' {
                *depth = depth.saturating_sub(1);
                if let Some((_, open_d)) = cur_impl.as_ref() {
                    if *depth <= *open_d {
                        *cur_impl = None;
                    }
                }
                if let Some((_, open_d)) = cur_cpp.as_ref() {
                    if *depth <= *open_d {
                        *cur_cpp = None;
                    }
                }
            }
        }
    };
    // The range is the only thing that tells a caller how much code sits behind a
    // signature, and `sig` is the surface an agent uses to decide what to read next.
    let span_end: std::collections::HashMap<usize, usize> =
        if matches!(lang, Lang::Md | Lang::Sql | Lang::Toml) {
            std::collections::HashMap::new()
        } else {
            crate::scan::def_spans(&raw, lang)
                .into_iter()
                .map(|d| (d.start, d.end))
                .collect()
        };
    let lrange = |start: usize| -> String {
        match span_end.get(&start) {
            Some(&e) if e > start => format!("L{start}-{e}"),
            _ => format!("L{start}"),
        }
    };
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        let block_before = in_block_comment;
        let clean_owned = if matches!(lang, Lang::C | Lang::Js) {
            strip_comments_line(line, lang, &mut in_block_comment)
        } else {
            String::new()
        };
        let disp_owned = if matches!(lang, Lang::C | Lang::Js) {
            let mut disp_block = block_before;
            strip_comments_keep_strings(line, lang, &mut disp_block)
        } else {
            String::new()
        };
        let eff_line = if matches!(lang, Lang::C | Lang::Js) {
            clean_owned.as_str()
        } else {
            line
        };
        let eff_trim = eff_line.trim();
        let disp_trim = if matches!(lang, Lang::C | Lang::Js) {
            disp_owned.trim()
        } else {
            trimmed
        };
        if matches!(lang, Lang::C | Lang::Js) && eff_trim.is_empty() {
            i += 1;
            continue;
        }
        if lang == Lang::C {
            if in_c_typedef {
                if c_typedef_awaiting_alias {
                    if eff_trim.contains(';') {
                        if let Some((kind, name, _exp)) = extract_c_typedef_closing(eff_trim) {
                            out.push_str(&format!(
                                "{}:{}: typedef {name}\n",
                                lrange(c_typedef_start),
                                kind.as_char()
                            ));
                        }
                        in_c_typedef = false;
                        c_typedef_awaiting_alias = false;
                        c_typedef_saw_brace = false;
                    }
                    update_braces(
                        eff_line,
                        &mut brace_depth,
                        &mut cur_impl,
                        &mut cur_cpp_class,
                    );
                    i += 1;
                    continue;
                }
                for b in eff_trim.bytes() {
                    if b == b'{' {
                        c_typedef_depth += 1;
                        c_typedef_saw_brace = true;
                    } else if b == b'}' {
                        c_typedef_depth = c_typedef_depth.saturating_sub(1);
                    }
                }
                if c_typedef_saw_brace && c_typedef_depth == 0 {
                    if eff_trim.contains(';') {
                        if let Some((kind, name, _exp)) = extract_c_typedef_closing(eff_trim) {
                            out.push_str(&format!(
                                "{}:{}: typedef {name}\n",
                                lrange(c_typedef_start),
                                kind.as_char()
                            ));
                        }
                        in_c_typedef = false;
                        c_typedef_saw_brace = false;
                    } else {
                        c_typedef_awaiting_alias = true;
                    }
                } else if !c_typedef_saw_brace && eff_trim.ends_with(';') && c_typedef_depth == 0 {
                    in_c_typedef = false;
                }
                update_braces(
                    eff_line,
                    &mut brace_depth,
                    &mut cur_impl,
                    &mut cur_cpp_class,
                );
                i += 1;
                continue;
            }
            if eff_trim.starts_with("typedef ")
                && (eff_trim.contains("struct")
                    || eff_trim.contains("enum")
                    || eff_trim.contains("union"))
                && !eff_trim.ends_with(';')
            {
                let mut opens = 0usize;
                let mut closes = 0usize;
                for b in eff_trim.bytes() {
                    if b == b'{' {
                        opens += 1;
                    } else if b == b'}' {
                        closes += 1;
                    }
                }
                c_typedef_depth = opens.saturating_sub(closes);
                c_typedef_start = i + 1;
                c_typedef_saw_brace = opens > 0;
                c_typedef_awaiting_alias = false;
                in_c_typedef = true;
                update_braces(
                    eff_line,
                    &mut brace_depth,
                    &mut cur_impl,
                    &mut cur_cpp_class,
                );
                i += 1;
                continue;
            }
            let depth_before = brace_depth;
            if let Some(cls) = pending_cpp_class.clone() {
                if eff_trim.contains('{') {
                    cur_cpp_class = Some((cls, depth_before));
                    pending_cpp_class = None;
                    update_braces(
                        eff_line,
                        &mut brace_depth,
                        &mut cur_impl,
                        &mut cur_cpp_class,
                    );
                    i += 1;
                    continue;
                } else if eff_trim.contains(';') {
                    pending_cpp_class = None;
                }
            }
            if let Some((ref cls, open_d)) = cur_cpp_class.clone() {
                if depth_before == open_d + 1 {
                    if let Some((kind, _name, _exp)) = extract_cpp_member_def(eff_trim, cls) {
                        let mut sig = eff_trim.to_string();
                        let mut j = i;
                        if !sig.contains('{') && !sig.ends_with(';') {
                            while j + 1 < lines.len() && j - i < 6 {
                                j += 1;
                                let next = lines[j].trim();
                                if next.is_empty() {
                                    break;
                                }
                                sig.push(' ');
                                sig.push_str(next);
                                if next.contains('{') || next.ends_with(';') {
                                    break;
                                }
                            }
                        }
                        if let Some(b) = sig.find('{') {
                            sig.truncate(b);
                            sig = sig.trim_end().to_string();
                        }
                        if compact {
                            sig = compact_sig_line(&sig);
                        }
                        out.push_str(&format!(
                            "{}:{}:   {cls}:: {sig}\n",
                            lrange(i + 1),
                            kind.as_char()
                        ));
                        for l in lines.iter().take(j + 1).skip(i) {
                            update_braces(l, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
                        }
                        i = j + 1;
                        continue;
                    }
                }
                update_braces(
                    eff_line,
                    &mut brace_depth,
                    &mut cur_impl,
                    &mut cur_cpp_class,
                );
                i += 1;
                continue;
            }
        }
        if lang == Lang::Rs && brace_depth == 0 && trimmed.starts_with("impl") {
            let after_impl = trimmed.strip_prefix("impl").unwrap_or("").trim_start();
            if after_impl.starts_with('<')
                || after_impl.starts_with(' ')
                || trimmed.starts_with("impl ")
            {
                let header = trimmed.split('{').next().unwrap_or(trimmed).trim();
                let target_part = if let Some((_, rhs)) = header.rsplit_once(" for ") {
                    rhs.trim()
                } else {
                    header.strip_prefix("impl").unwrap_or(header).trim()
                };
                // Skip generic params prefix like `impl<T> Foo<T>`
                let ty_clean = target_part.split('<').next().unwrap_or(target_part).trim();
                let ty_name: String = ty_clean
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':')
                    .collect();
                if !ty_name.is_empty() && trimmed.contains('{') {
                    out.push_str(&format!("L{}:I: {header}\n", i + 1));
                    let open_d = brace_depth;
                    update_braces(line, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
                    cur_impl = Some((ty_name, open_d));
                    i += 1;
                    continue;
                }
            }
        }
        if let Some((kind, name, _exp)) = extract_def_pub(eff_line, lang) {
            let depth_before = brace_depth;
            let mut sig = disp_trim.to_string();
            let mut j = i;
            let js_needs_close = |clean: &str| -> bool {
                let ct = clean.trim();
                let mut parens = 0i32;
                let mut bracks = 0i32;
                let mut angles = 0i32;
                let mut braces = 0i32;
                let mut top_body_brace = false;
                for b in ct.bytes() {
                    match b {
                        b'(' => parens += 1,
                        b')' => parens -= 1,
                        b'[' => bracks += 1,
                        b']' => bracks -= 1,
                        b'<' => angles += 1,
                        b'>' => angles -= 1,
                        b'{' => {
                            if parens == 0 && bracks == 0 && angles == 0 {
                                top_body_brace = true;
                            }
                            braces += 1;
                        }
                        b'}' => braces -= 1,
                        _ => {}
                    }
                }
                if parens > 0 || bracks > 0 || angles > 0 || braces > 0 {
                    return true;
                }
                if top_body_brace || ct.ends_with(';') {
                    return false;
                }
                ct.ends_with('=')
                    || ct.ends_with('|')
                    || ct.ends_with('&')
                    || ct.ends_with(',')
                    || ct.ends_with(':')
                    || ct.ends_with("=>")
                    || ct.ends_with("extends")
                    || ct.ends_with("implements")
            };
            let is_js_type_alias = lang == Lang::Js
                && (eff_trim.starts_with("type ") || eff_trim.starts_with("export type "));
            let needs_close = match lang {
                Lang::Py => !sig.ends_with(':'),
                Lang::Md => false,
                Lang::C if kind == crate::graph::Kind::Class => false,
                Lang::Js => js_needs_close(eff_trim),
                _ => !sig.contains('{') && !sig.ends_with(';'),
            };
            if needs_close {
                let mut cont_block = in_block_comment;
                let mut cont_clean_acc = eff_trim.to_string();
                let max_cont = if lang == Lang::Js { 16 } else { 8 };
                while j + 1 < lines.len() && j - i < max_cont {
                    let next_raw = lines[j + 1];
                    let mut next_block_clean = cont_block;
                    let next_clean = if matches!(lang, Lang::C | Lang::Js) {
                        strip_comments_line(next_raw, lang, &mut next_block_clean)
                    } else {
                        next_raw.to_string()
                    };
                    let next_clean_trim = next_clean.trim();
                    if next_clean_trim.is_empty() {
                        // Allow comment-only lines inside multi-line JS/TS parameter lists or union types.
                        if lang == Lang::Js && !next_raw.trim().is_empty() {
                            cont_block = next_block_clean;
                            j += 1;
                            continue;
                        }
                        break;
                    }
                    // Never merge a subsequent top-level declaration into this signature.
                    if extract_def_pub(&next_clean, lang).is_some() {
                        break;
                    }
                    let mut next_block_disp = cont_block;
                    let next_disp = if matches!(lang, Lang::C | Lang::Js) {
                        strip_comments_keep_strings(next_raw, lang, &mut next_block_disp)
                    } else {
                        next_raw.to_string()
                    };
                    cont_block = next_block_clean;
                    j += 1;
                    let next_t = next_disp.trim();
                    sig.push(' ');
                    sig.push_str(next_t);
                    cont_clean_acc.push(' ');
                    cont_clean_acc.push_str(next_clean_trim);
                    if matches!(lang, Lang::Py) && next_t.ends_with(':') {
                        break;
                    }
                    if lang == Lang::Js {
                        if is_js_type_alias {
                            // Keep consuming continuation `| ...` union branches if next non-comment line starts with `|`.
                            let mut peek_k = j + 1;
                            let mut peek_blk = cont_block;
                            let mut next_starts_pipe = false;
                            while peek_k < lines.len() && peek_k - j <= 3 {
                                let pc = strip_comments_line(lines[peek_k], lang, &mut peek_blk);
                                let pt = pc.trim();
                                if pt.is_empty() {
                                    if lines[peek_k].trim().is_empty() {
                                        break;
                                    }
                                    peek_k += 1;
                                    continue;
                                }
                                next_starts_pipe = pt.starts_with('|');
                                break;
                            }
                            if !js_needs_close(&cont_clean_acc) && !next_starts_pipe {
                                break;
                            }
                        } else if !js_needs_close(&cont_clean_acc) {
                            break;
                        }
                    } else if !matches!(lang, Lang::Py)
                        && (next_clean_trim.contains('{') || next_clean_trim.ends_with(';'))
                    {
                        break;
                    }
                }
                in_block_comment = cont_block;
            }
            if !matches!(lang, Lang::Py | Lang::Md) {
                let cut_pos = if lang == Lang::Js {
                    if is_js_type_alias && sig.contains('|') {
                        None
                    } else {
                        // Find first `{` outside `(...)` and `<...>` so inline object param types `(props: { ... })` stay intact.
                        let mut p_d = 0i32;
                        let mut a_d = 0i32;
                        let mut found = None;
                        for (idx, b) in sig.bytes().enumerate() {
                            match b {
                                b'(' => p_d += 1,
                                b')' => p_d = (p_d - 1).max(0),
                                b'<' => a_d += 1,
                                b'>' => a_d = (a_d - 1).max(0),
                                b'{' if p_d == 0 && a_d == 0 => {
                                    found = Some(idx);
                                    break;
                                }
                                _ => {}
                            }
                        }
                        found
                    }
                } else {
                    sig.find('{')
                };
                if let Some(b) = cut_pos {
                    sig.truncate(b);
                    sig = sig.trim_end().to_string();
                }
            }
            // H137: fold huge TS/JS literal/type unions (>5 `|` branches) in sig output.
            if lang == Lang::Js
                && (sig.starts_with("type ") || sig.starts_with("export type "))
                && sig.matches('|').count() > 5
            {
                let mut parts = sig.split('|');
                let kept: Vec<&str> = parts.by_ref().take(4).collect();
                let rest = parts.count();
                if rest > 0 {
                    sig = format!("{} | ... (+{rest} more)", kept.join("|").trim_end());
                }
            }
            // H132: --compact strips verbose Rust lifetimes and extra whitespace.
            if compact {
                sig = compact_sig_line(&sig);
            }
            let prefix = if lang == Lang::Rs && kind == crate::graph::Kind::Fn {
                if let Some((ref ty, _)) = cur_impl {
                    format!("  {ty}:: ")
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            // The doc line says what a symbol is for, and `sig` is the surface a caller reads
            // to decide whether to open the body at all. `--compact` keeps the old shape: a
            // signature list used inside a brief has no room for prose.
            let doc = if compact {
                None
            } else {
                crate::intel::doc_summary_before(&lines, i + 1, Some(lang))
            };
            let tail = match doc {
                Some(d) => format!(" -- {d}"),
                None => String::new(),
            };
            out.push_str(&format!(
                "{}:{}: {prefix}{sig}{tail}\n",
                lrange(i + 1),
                kind.as_char()
            ));
            if lang == Lang::C
                && depth_before == 0
                && kind == crate::graph::Kind::Class
                && (eff_trim.starts_with("class ") || eff_trim.starts_with("struct "))
            {
                if eff_trim.contains('{') {
                    cur_cpp_class = Some((name, depth_before));
                } else if !eff_trim.ends_with(';') {
                    pending_cpp_class = Some(name);
                }
            }
            // H136: for large Go structs (>15 fields), emit a compact folded field count line.
            if lang == Lang::Go
                && kind == crate::graph::Kind::Class
                && trimmed.contains("struct")
                && trimmed.contains('{')
                && !trimmed.contains('}')
            {
                let mut k = i + 1;
                let mut field_lines = 0usize;
                let mut depth = 1usize;
                while k < lines.len() && depth > 0 {
                    let lt = lines[k].trim();
                    for b in lt.bytes() {
                        if b == b'{' {
                            depth += 1;
                        } else if b == b'}' {
                            depth = depth.saturating_sub(1);
                        }
                    }
                    if depth == 1 && !lt.is_empty() && !lt.starts_with("//") {
                        field_lines += 1;
                    }
                    k += 1;
                }
                if field_lines > 15 {
                    out.push_str(&format!("  [struct: {field_lines} fields folded]\n"));
                }
            }
            for (k, &l) in lines.iter().enumerate().take(j + 1).skip(i) {
                if lang == Lang::C {
                    let s = if k == i { eff_line } else { l };
                    update_braces(s, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
                } else {
                    update_braces(l, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
                }
            }
            i = j + 1;
            continue;
        }
        if lang == Lang::Rs {
            update_braces(line, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
        } else if lang == Lang::C {
            update_braces(
                eff_line,
                &mut brace_depth,
                &mut cur_impl,
                &mut cur_cpp_class,
            );
        }
        i += 1;
    }
    log_gain("sig", raw.len(), out.len());
    Ok(out)
}

pub(super) fn compact_sig_line(sig: &str) -> String {
    let mut s = sig.to_string();
    for pat in ["<'a, ", "<'_, ", "<'static, "] {
        s = s.replace(pat, "<");
    }
    for pat in ["<'a>", "<'_>", "<'static>", "&'a ", "&'static ", "&'_ "] {
        s = s.replace(pat, if pat.starts_with('&') { "&" } else { "" });
    }
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(c);
            prev_ws = false;
        }
    }
    out.trim().to_string()
}
