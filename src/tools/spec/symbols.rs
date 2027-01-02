use super::{kind_label, FileSymbol};
use crate::graph::Kind;
use crate::scan::{
    detect_lang_pub, extract_c_typedef_closing, extract_cpp_member_def, extract_def_pub,
    strip_comments_line, Lang,
};
use std::path::Path;

fn parse_rust_impl_header(header: &str) -> Option<(String, Option<String>)> {
    let trimmed = header.trim();
    let after_impl = trimmed.strip_prefix("impl")?;
    if !after_impl.is_empty()
        && !after_impl.starts_with(char::is_whitespace)
        && !after_impl.starts_with('<')
    {
        return None;
    }
    let before_brace = trimmed.split('{').next().unwrap_or(trimmed).trim();
    let before_where = before_brace
        .split(" where ")
        .next()
        .unwrap_or(before_brace)
        .trim();
    let extract_type_ident = |part: &str| -> String {
        let mut s = part.trim();
        // Strip leading generic parameter list `<...>` if present
        if s.starts_with('<') {
            let mut depth = 0usize;
            let mut end = 0usize;
            for (idx, ch) in s.char_indices() {
                if ch == '<' {
                    depth += 1;
                } else if ch == '>' {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end = idx + 1;
                        break;
                    }
                }
            }
            if end > 0 {
                s = s[end..].trim();
            }
        }
        let no_gen = s.split('<').next().unwrap_or(s).trim();
        let ident: String = no_gen
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == ':')
            .collect();
        ident.rsplit("::").next().unwrap_or(&ident).to_string()
    };

    if let Some((lhs, rhs)) = before_where.rsplit_once(" for ") {
        let ty = extract_type_ident(rhs);
        let tr = extract_type_ident(lhs.strip_prefix("impl").unwrap_or(lhs));
        if ty.is_empty() {
            return None;
        }
        let tr_opt = if tr.is_empty() { None } else { Some(tr) };
        Some((ty, tr_opt))
    } else {
        let ty = extract_type_ident(before_where.strip_prefix("impl").unwrap_or(before_where));
        if ty.is_empty() {
            None
        } else {
            Some((ty, None))
        }
    }
}

fn parse_go_receiver(line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix("func ")?.trim_start();
    if !rest.starts_with('(') {
        return None;
    }
    let close = rest.find(')')?;
    let inside = rest[1..close].trim();
    let ty_tok = inside.split_whitespace().last()?;
    let ty = ty_tok.trim_start_matches('*');
    let clean: String = ty
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

/// Collect all symbol definitions in a file together with lexical/type container qualification.
pub(crate) fn collect_file_symbols(p: &Path, raw: &str) -> Vec<FileSymbol> {
    let display_path = p.to_string_lossy().replace('\\', "/");
    let Some(lang) = detect_lang_pub(p) else {
        return Vec::new();
    };
    let mut syms: Vec<FileSymbol> = Vec::new();
    let mut in_block_comment = false;

    // Language-specific scope trackers
    let mut brace_depth: usize = 0;
    // Rust/JS/C++ brace scopes: (scope_name, optional_trait_name, open_brace_depth)
    let mut brace_scopes: Vec<(String, Option<String>, usize)> = Vec::new();
    let mut pending_rs_scope: Option<(String, Option<String>)> = None;
    let mut pending_cpp_class: Option<String> = None;
    let mut cur_cpp_class: Option<(String, usize)> = None;
    let mut in_c_typedef = false;
    let mut c_typedef_depth: usize = 0;
    let mut c_typedef_start: usize = 0;
    let mut c_typedef_saw_brace = false;
    let mut c_typedef_awaiting_alias = false;

    // Python indentation scope tracker: (indent, scope_name)
    let mut py_scopes: Vec<(usize, String)> = Vec::new();
    let mut py_decorators: Vec<String> = Vec::new();

    let update_braces = |s: &str,
                         depth: &mut usize,
                         scopes: &mut Vec<(String, Option<String>, usize)>,
                         cpp_cls: &mut Option<(String, usize)>| {
        for b in s.bytes() {
            if b == b'{' {
                *depth += 1;
            } else if b == b'}' {
                *depth = depth.saturating_sub(1);
                while scopes
                    .last()
                    .is_some_and(|(_, _, open_d)| *depth <= *open_d)
                {
                    scopes.pop();
                }
                if let Some((_, open_d)) = cpp_cls.as_ref() {
                    if *depth <= *open_d {
                        *cpp_cls = None;
                    }
                }
            }
        }
    };

    for (idx, line) in raw.lines().enumerate() {
        let line_no = idx + 1;
        let clean = strip_comments_line(line, lang, &mut in_block_comment);
        let eff = if matches!(lang, Lang::Md | Lang::Toml) {
            line
        } else {
            clean.as_str()
        };
        let eff_trim = eff.trim();

        if lang == Lang::Py {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let indent = line.chars().take_while(|c| *c == ' ' || *c == '\t').count();
            if trimmed.starts_with('@') {
                while py_scopes.last().is_some_and(|(d, _)| *d >= indent) {
                    py_scopes.pop();
                }
                py_decorators.push(trimmed.to_string());
                continue;
            }
            if let Some((kind, name, _exp)) = extract_def_pub(eff, lang) {
                while py_scopes.last().is_some_and(|(d, _)| *d >= indent) {
                    py_scopes.pop();
                }
                let qualified = if py_scopes.is_empty() {
                    name.clone()
                } else {
                    let prefix = py_scopes
                        .iter()
                        .map(|(_, s)| s.as_str())
                        .collect::<Vec<_>>()
                        .join(".");
                    format!("{prefix}.{name}")
                };
                let decorator_hint = py_decorators.last().cloned();
                py_decorators.clear();
                syms.push(FileSymbol {
                    path: display_path.clone(),
                    line: line_no,
                    kind,
                    name: name.clone(),
                    qualified,
                    alt_qualified: None,
                    decorator_hint,
                });
                if matches!(kind, Kind::Class | Kind::Fn) {
                    py_scopes.push((indent, name));
                }
            } else {
                py_decorators.clear();
                while py_scopes.last().is_some_and(|(d, _)| *d >= indent) {
                    py_scopes.pop();
                }
            }
            continue;
        }

        if eff_trim.is_empty() {
            continue;
        }
        let depth_before = brace_depth;

        if lang == Lang::C {
            if in_c_typedef {
                if c_typedef_awaiting_alias {
                    if eff_trim.contains(';') {
                        if let Some((k, n, _exp)) = extract_c_typedef_closing(eff_trim) {
                            syms.push(FileSymbol {
                                path: display_path.clone(),
                                line: c_typedef_start,
                                kind: k,
                                name: n.clone(),
                                qualified: n,
                                alt_qualified: None,
                                decorator_hint: None,
                            });
                        }
                        in_c_typedef = false;
                        c_typedef_awaiting_alias = false;
                        c_typedef_saw_brace = false;
                    }
                    update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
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
                        if let Some((k, n, _exp)) = extract_c_typedef_closing(eff_trim) {
                            syms.push(FileSymbol {
                                path: display_path.clone(),
                                line: c_typedef_start,
                                kind: k,
                                name: n.clone(),
                                qualified: n,
                                alt_qualified: None,
                                decorator_hint: None,
                            });
                        }
                        in_c_typedef = false;
                        c_typedef_saw_brace = false;
                    } else {
                        c_typedef_awaiting_alias = true;
                    }
                } else if !c_typedef_saw_brace && eff_trim.ends_with(';') && c_typedef_depth == 0 {
                    in_c_typedef = false;
                }
                update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
                continue;
            }
            if eff_trim.starts_with("typedef ")
                && (eff_trim.contains("struct")
                    || eff_trim.contains("enum")
                    || eff_trim.contains("union"))
                && !eff_trim.ends_with(';')
            {
                let opens = eff_trim.bytes().filter(|&b| b == b'{').count();
                let closes = eff_trim.bytes().filter(|&b| b == b'}').count();
                c_typedef_depth = opens.saturating_sub(closes);
                c_typedef_start = line_no;
                c_typedef_saw_brace = opens > 0;
                c_typedef_awaiting_alias = false;
                in_c_typedef = true;
                update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
                continue;
            }
            if let Some(cls) = pending_cpp_class.clone() {
                if eff_trim.contains('{') {
                    cur_cpp_class = Some((cls, depth_before));
                    pending_cpp_class = None;
                    update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
                    continue;
                } else if eff_trim.contains(';') {
                    pending_cpp_class = None;
                }
            }
            if let Some((ref cls, open_d)) = cur_cpp_class.clone() {
                if depth_before == open_d + 1 {
                    if let Some((k, name, _exp)) = extract_cpp_member_def(eff_trim, cls) {
                        let short = name.rsplit("::").next().unwrap_or(&name).to_string();
                        let qualified = if name.contains("::") {
                            name
                        } else {
                            format!("{cls}::{short}")
                        };
                        syms.push(FileSymbol {
                            path: display_path.clone(),
                            line: line_no,
                            kind: k,
                            name: short,
                            qualified,
                            alt_qualified: None,
                            decorator_hint: None,
                        });
                    }
                }
                update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
                continue;
            }
        }

        if lang == Lang::Rs {
            if let Some(pending) = pending_rs_scope.clone() {
                if eff_trim.contains('{') {
                    pending_rs_scope = None;
                    update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
                    if brace_depth > depth_before {
                        brace_scopes.push((pending.0, pending.1, depth_before));
                    }
                    continue;
                } else if eff_trim.contains(';') {
                    pending_rs_scope = None;
                }
            }
            if let Some((ty, tr)) = parse_rust_impl_header(eff_trim) {
                if let Some(open_pos) = eff_trim.find('{') {
                    let after_open = eff_trim[open_pos + 1..].trim();
                    let inner_body = after_open.strip_suffix('}').unwrap_or(after_open).trim();
                    if !inner_body.is_empty() {
                        if let Some((kind, raw_name, _exp)) = extract_def_pub(inner_body, Lang::Rs)
                        {
                            let short = raw_name
                                .rsplit("::")
                                .next()
                                .unwrap_or(&raw_name)
                                .to_string();
                            let pfx = if brace_scopes.is_empty() {
                                ty.clone()
                            } else {
                                let outer = brace_scopes
                                    .iter()
                                    .map(|(s, _, _)| s.as_str())
                                    .collect::<Vec<_>>()
                                    .join("::");
                                format!("{outer}::{ty}")
                            };
                            syms.push(FileSymbol {
                                path: display_path.clone(),
                                line: line_no,
                                kind,
                                name: short.clone(),
                                qualified: format!("{pfx}::{short}"),
                                alt_qualified: tr.as_ref().map(|t| format!("{t}::{short}")),
                                decorator_hint: None,
                            });
                        }
                    }
                    update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
                    if brace_depth > depth_before {
                        brace_scopes.push((ty, tr, depth_before));
                    }
                } else if !eff_trim.contains(';') {
                    pending_rs_scope = Some((ty, tr));
                    update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
                }
                continue;
            }
            if let Some(mod_rest) = eff_trim
                .strip_prefix("pub mod ")
                .or_else(|| eff_trim.strip_prefix("mod "))
            {
                let mod_name: String = mod_rest
                    .trim_start()
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if !mod_name.is_empty() && eff_trim.contains('{') {
                    let qualified = if brace_scopes.is_empty() {
                        mod_name.clone()
                    } else {
                        let pfx = brace_scopes
                            .iter()
                            .map(|(s, _, _)| s.as_str())
                            .collect::<Vec<_>>()
                            .join("::");
                        format!("{pfx}::{mod_name}")
                    };
                    syms.push(FileSymbol {
                        path: display_path.clone(),
                        line: line_no,
                        kind: Kind::Heading,
                        name: mod_name.clone(),
                        qualified,
                        alt_qualified: None,
                        decorator_hint: None,
                    });
                    update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
                    if brace_depth > depth_before {
                        brace_scopes.push((mod_name, None, depth_before));
                    }
                    continue;
                }
            }
        }

        if let Some((kind, raw_name, _exp)) = extract_def_pub(eff, lang) {
            let (name, qualified, alt_qualified) = match lang {
                Lang::Rs => {
                    let short = raw_name
                        .rsplit("::")
                        .next()
                        .unwrap_or(&raw_name)
                        .to_string();
                    if brace_scopes.is_empty() {
                        (short.clone(), raw_name.clone(), None)
                    } else {
                        let pfx = brace_scopes
                            .iter()
                            .map(|(s, _, _)| s.as_str())
                            .collect::<Vec<_>>()
                            .join("::");
                        let q = format!("{pfx}::{short}");
                        let alt = brace_scopes
                            .last()
                            .and_then(|(_, tr, _)| tr.as_ref().map(|t| format!("{t}::{short}")));
                        (short, q, alt)
                    }
                }
                Lang::C => {
                    if raw_name.contains("::") {
                        let short = raw_name
                            .rsplit("::")
                            .next()
                            .unwrap_or(&raw_name)
                            .to_string();
                        (short, raw_name.clone(), None)
                    } else {
                        (raw_name.clone(), raw_name.clone(), None)
                    }
                }
                Lang::Js => {
                    if let Some((cls, _, _)) = brace_scopes.last() {
                        (
                            raw_name.clone(),
                            format!("{cls}.{raw_name}"),
                            Some(format!("{cls}::{raw_name}")),
                        )
                    } else {
                        (raw_name.clone(), raw_name.clone(), None)
                    }
                }
                Lang::Go => {
                    if let Some(recv) = parse_go_receiver(eff_trim) {
                        (
                            raw_name.clone(),
                            format!("{recv}.{raw_name}"),
                            Some(format!("{recv}::{raw_name}")),
                        )
                    } else {
                        (raw_name.clone(), raw_name.clone(), None)
                    }
                }
                _ => (raw_name.clone(), raw_name.clone(), None),
            };

            syms.push(FileSymbol {
                path: display_path.clone(),
                line: line_no,
                kind,
                name: name.clone(),
                qualified,
                alt_qualified,
                decorator_hint: None,
            });

            if lang == Lang::C && kind == Kind::Class {
                if eff_trim.contains('{') {
                    update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
                    if brace_depth > depth_before {
                        cur_cpp_class = Some((name, depth_before));
                    }
                    continue;
                } else if !eff_trim.contains(';') {
                    pending_cpp_class = Some(name);
                }
            } else if lang == Lang::Rs && kind == Kind::Class && eff_trim.contains("trait ") {
                if eff_trim.contains('{') {
                    update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
                    if brace_depth > depth_before {
                        brace_scopes.push((name, None, depth_before));
                    }
                    continue;
                }
            } else if lang == Lang::Js && kind == Kind::Class && eff_trim.contains('{') {
                update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
                if brace_depth > depth_before {
                    brace_scopes.push((name, None, depth_before));
                }
                continue;
            }
        }

        update_braces(eff, &mut brace_depth, &mut brace_scopes, &mut cur_cpp_class);
    }

    syms
}

fn symbol_matches_query(sym: &FileSymbol, query: &str) -> bool {
    let is_qualified_query = query.contains("::") || query.contains('.');
    if is_qualified_query {
        if sym.qualified == query {
            return true;
        }
        if sym.alt_qualified.as_deref() == Some(query) {
            return true;
        }
        // Suffix scope match on full boundary (e.g. `MpvPlayer::new` matching `sub::MpvPlayer::new`)
        if sym.qualified.ends_with(&format!("::{query}"))
            || sym.qualified.ends_with(&format!(".{query}"))
        {
            return true;
        }
        false
    } else {
        sym.name == query || sym.qualified == query
    }
}

fn format_ambiguous_error(
    file_display: &str,
    query: &str,
    candidates: &[FileSymbol],
    extra_reason: Option<&str>,
) -> String {
    let mut msg = match extra_reason {
        Some(r) => format!(
            "{r} for '{query}' in {file_display} ({} candidates):\n",
            candidates.len()
        ),
        None => format!(
            "ambiguous symbol '{query}' in {file_display} ({} candidates):\n",
            candidates.len()
        ),
    };
    for (i, c) in candidates.iter().enumerate() {
        let dec = c
            .decorator_hint
            .as_deref()
            .map(|d| format!("  [{d}]"))
            .unwrap_or_default();
        msg.push_str(&format!(
            "  #{}  {}:{}  {}  {}{}\n",
            i + 1,
            c.path,
            c.line,
            kind_label(c.kind),
            c.qualified,
            dec
        ));
    }
    let first_ln = candidates.first().map(|c| c.line).unwrap_or(1);
    msg.push_str(&format!(
        "disambiguate with :line (e.g. {file_display}:{first_ln}), @line ({query}@{first_ln}), #occurrence ({query}#1), kind (f:{query}), or qualified name"
    ));
    msg
}

/// What to say when a symbol selector matches nothing: the names the file does define,
/// preferring the ones that look like the query, so a typo costs no extra call.
fn symbol_not_found_hint(p: &Path, raw: &str, query: &str) -> String {
    let all = collect_file_symbols(p, raw);
    if all.is_empty() {
        return String::new();
    }
    let q = query.to_lowercase();
    // A name that starts with what was typed is the likelier typo target; a name merely
    // contained in it (`alpha` inside `alphab`) is a weaker guess and sorts after.
    let mut hits: Vec<(u8, &FileSymbol)> = all
        .iter()
        .filter_map(|s| {
            let n = s.name.to_lowercase();
            if n.starts_with(&q) {
                Some((0, s))
            } else if n.len() >= 3 && (n.contains(&q) || q.contains(&n)) {
                Some((1, s))
            } else {
                None
            }
        })
        .collect();
    hits.sort_by_key(|(tier, _)| *tier);
    let near: Vec<&FileSymbol> = hits.into_iter().take(5).map(|(_, s)| s).collect();
    if near.is_empty() {
        return format!(
            " ({} defined; `zincos sig {}` lists them)",
            all.len(),
            p.display()
        );
    }
    let list: Vec<String> = near
        .iter()
        .map(|s| format!("{}:{}", s.name, s.line))
        .collect();
    format!(" ({} defined; closest: {})", all.len(), list.join(", "))
}

/// Resolve a symbol selector inside `p` deterministically; never picks first silently on ambiguity.
pub(crate) fn resolve_file_symbol(
    p: &Path,
    raw: &str,
    qualified_symbol: &str,
    kind: Option<Kind>,
    occurrence: Option<usize>,
    line_hint: Option<usize>,
) -> Result<FileSymbol, String> {
    let file_display = p.to_string_lossy().replace('\\', "/");
    let lang = detect_lang_pub(p);
    let mut candidates: Vec<FileSymbol> = if lang.is_some() {
        collect_file_symbols(p, raw)
            .into_iter()
            .filter(|s| symbol_matches_query(s, qualified_symbol))
            .filter(|s| kind.is_none_or(|k| s.kind == k))
            .filter(|s| line_hint.is_none_or(|ln| s.line == ln))
            .collect()
    } else {
        raw.lines()
            .enumerate()
            .filter(|(_, line)| line.contains(qualified_symbol))
            .filter(|(i, _)| line_hint.is_none_or(|ln| i + 1 == ln))
            .map(|(i, _)| FileSymbol {
                path: file_display.clone(),
                line: i + 1,
                kind: Kind::Val,
                name: qualified_symbol.to_string(),
                qualified: qualified_symbol.to_string(),
                alt_qualified: None,
                decorator_hint: None,
            })
            .collect()
    };

    // Deterministic ordering by (path, line, kind, qualified, name) — zero ranking heuristics.
    candidates.sort_by(|a, b| {
        (
            a.path.as_str(),
            a.line,
            kind_label(a.kind),
            a.qualified.as_str(),
            a.name.as_str(),
        )
            .cmp(&(
                b.path.as_str(),
                b.line,
                kind_label(b.kind),
                b.qualified.as_str(),
                b.name.as_str(),
            ))
    });

    if candidates.is_empty() {
        // A miss is where a caller learns nothing and spends a turn on `sig` to recover.
        // The definitions are one scan away -- say what the file does have.
        return Err(format!(
            "symbol not found: {qualified_symbol}{}",
            symbol_not_found_hint(p, raw, qualified_symbol)
        ));
    }
    if let Some(occ) = occurrence {
        if occ == 0 || occ > candidates.len() {
            return Err(format_ambiguous_error(
                &file_display,
                qualified_symbol,
                &candidates,
                Some(&format!("occurrence #{occ} out of range")),
            ));
        }
        return Ok(candidates.swap_remove(occ - 1));
    }
    if candidates.len() > 1 {
        return Err(format_ambiguous_error(
            &file_display,
            qualified_symbol,
            &candidates,
            None,
        ));
    }
    Ok(candidates.pop().unwrap())
}
