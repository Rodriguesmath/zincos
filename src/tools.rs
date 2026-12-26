use crate::dsl::{bm25_scores, split_ident_tokens};
use crate::graph::{from_b36, Graph, Kind};
use crate::scan::{
    detect_lang_pub, extract_c_typedef_closing, extract_cpp_member_def, extract_def_pub,
    load_simple_gitignore, strip_comments_line, Lang,
};
use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process::Command;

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

/// Per-command savings, grouped by how trustworthy the baseline is:
///  - READ: baseline = size of the whole file(s) a plain `Read` would have loaded (m on a file, sig, x).
///  - RAW:  baseline = the unfiltered output of the same command (d = full git diff, log = raw log).
///  - EST:  g only. Baseline is an estimate of `rg -n` output (every matching line, uncapped);
///          g is case-insensitive and rg is not, so it is NOT equivalent. Reported apart, never in TOT.
///  - loc/ctx/q/sim/impact: no equivalent baseline, not measured.
/// `m <dir>` is no longer logged (its old baseline was the size of every scanned file).
pub fn show_gain() -> String {
    let Some(path) = gain_path() else {
        return "gain:disabled\n".to_string();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return "gain:empty\n".to_string();
    };
    let mut ops: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
    for line in raw.lines() {
        let mut parts = line.split('\t');
        let (Some(op), Some(r), Some(o)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if let (Ok(rb), Ok(ob)) = (r.parse::<u64>(), o.parse::<u64>()) {
            let e = ops.entry(op.to_string()).or_insert((0, 0, 0));
            e.0 += 1;
            e.1 += rb;
            e.2 += ob;
        }
    }
    if ops.is_empty() {
        return "gain:empty\n".to_string();
    }
    let row = |op: &str, (n, r, o): (u64, u64, u64)| {
        let p = 100.0 * (r as f64 - o as f64) / r.max(1) as f64;
        format!("  {op} n={n} {r}->{o}B -{p:.1}%\n")
    };
    let mut out = String::new();
    let mut tot = (0u64, 0u64);
    for (title, group) in [
        ("READ (vs whole-file Read; upper bound, offset/limit would cost less)", &["m", "sig", "x"][..]),
        ("RAW (vs unfiltered output of the same command)", &["d", "log"][..]),
    ] {
        let rows: Vec<_> = group.iter().filter_map(|op| ops.get(*op).map(|v| (*op, *v))).collect();
        if rows.is_empty() {
            continue;
        }
        out.push_str(&format!("{title}\n"));
        for (op, v) in rows {
            tot.0 += v.1;
            tot.1 += v.2;
            out.push_str(&row(op, v));
        }
    }
    if tot.0 > 0 {
        let pct = 100.0 * (tot.0 as f64 - tot.1 as f64) / tot.0 as f64;
        out.push_str(&format!(
            "TOT (READ+RAW) raw={}B out={}B saved={:.1}% (~{} tok)\n",
            tot.0,
            tot.1,
            pct,
            tot.0.saturating_sub(tot.1) / 4
        ));
    }
    if let Some(v) = ops.get("g") {
        out.push_str("SEARCH g: ESTIMATE ONLY, no equivalent baseline (not in TOT)\n");
        out.push_str(&row("g~", *v));
        out.push_str("  baseline = est. `rg -n` output, uncapped; dominated by a few broad patterns\n");
    }
    out.push_str("loc/ctx/q/sim/impact: not measured (no equivalent baseline)\n");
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
        let mut files = Vec::new();
        let ignored = load_simple_gitignore(target);
        collect_code_files(target, target, &ignored, &mut files, MAX_GREP_FILES);
        // Greedy value/cost knapsack (LongCodeZip) when budget is set
        let mut rows: Vec<(f32, String)> = Vec::new();
        for (rel, full) in &files {
            let (score, _bytes, syms) = crate::intel::file_value_density(full);
            let row = if syms.is_empty() {
                format!("{rel}\n")
            } else {
                format!("{rel}: {}\n", syms.join(","))
            };
            let density = if budget_bytes.is_some() {
                (score as f32) / (row.len().max(1) as f32)
            } else {
                0.0
            };
            rows.push((density, row));
        }
        if budget_bytes.is_some() {
            rows.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        }
        let mut out = String::new();
        let mut shown = 0usize;
        for (_, row) in &rows {
            if shown >= limit {
                out.push_str(&format!("+{}\n", rows.len() - shown));
                break;
            }
            if let Some(bb) = budget_bytes {
                if out.len() + row.len() > bb {
                    out.push_str(&format!("+{}\n", rows.len() - shown));
                    break;
                }
            }
            out.push_str(row);
            shown += 1;
        }
        // No gain log: no equivalent baseline (nobody reads every file to get a map).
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TargetSelector {
    Line(usize),
    LineRange(usize, usize),
    Symbol {
        qualified_symbol: String,
        kind: Option<Kind>,
        occurrence: Option<usize>,
        line_hint: Option<usize>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedTargetSpec {
    pub path: String,
    pub selector: TargetSelector,
    pub raw_selector: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileSymbol {
    pub path: String,
    pub line: usize,
    pub kind: Kind,
    pub name: String,
    pub qualified: String,
    pub alt_qualified: Option<String>,
    pub decorator_hint: Option<String>,
}

/// Escape literal colons in `path` so `path:selector` round-trips unambiguously.
pub(crate) fn escape_target_spec(path: &str, selector: &str) -> String {
    let escaped = path.replace('\\', "\\\\").replace(':', "\\:");
    format!("{escaped}:{selector}")
}

fn unescape_target_path(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some(':') => out.push(':'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn kind_from_selector_prefix(prefix: &str) -> Option<Kind> {
    match prefix {
        "f" | "fn" | "func" | "function" | "method" => Some(Kind::Fn),
        "c" | "C" | "class" | "struct" | "trait" | "interface" => Some(Kind::Class),
        "t" | "type" | "enum" | "typedef" => Some(Kind::Type),
        "v" | "val" | "const" | "static" => Some(Kind::Val),
        "m" | "heading" | "mod" => Some(Kind::Heading),
        _ => None,
    }
}

fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::File => "file",
        Kind::Class => "class",
        Kind::Fn => "fn",
        Kind::Type => "type",
        Kind::Heading => "heading",
        Kind::Val => "val",
    }
}

pub(crate) fn parse_selector_str(sel: &str) -> Result<TargetSelector, String> {
    let sel = sel.trim();
    if sel.is_empty() {
        return Err("empty target selector".to_string());
    }
    if let Some((a_s, b_s)) = sel.split_once('-') {
        if !a_s.is_empty()
            && !b_s.is_empty()
            && a_s.bytes().all(|b| b.is_ascii_digit())
            && b_s.bytes().all(|b| b.is_ascii_digit())
        {
            let a = a_s.parse::<usize>().map_err(|_| "bad start line".to_string())?;
            let b = b_s.parse::<usize>().map_err(|_| "bad end line".to_string())?;
            return Ok(TargetSelector::LineRange(a, b));
        }
    }
    if sel.bytes().all(|b| b.is_ascii_digit()) {
        let ln = sel.parse::<usize>().map_err(|_| "bad line number".to_string())?;
        return Ok(TargetSelector::Line(ln));
    }

    let mut rest = sel;
    let mut occurrence: Option<usize> = None;
    if let Some((before, occ_s)) = rest.rsplit_once('#') {
        if !before.is_empty() && !occ_s.is_empty() && occ_s.bytes().all(|b| b.is_ascii_digit()) {
            let n = occ_s
                .parse::<usize>()
                .map_err(|_| format!("invalid occurrence '#{occ_s}'"))?;
            if n == 0 {
                return Err("occurrence index must be >= 1 (e.g. #1)".to_string());
            }
            occurrence = Some(n);
            rest = before;
        }
    }

    let mut line_hint: Option<usize> = None;
    if let Some((before, ln_s)) = rest.rsplit_once('@') {
        if !before.is_empty() && !ln_s.is_empty() && ln_s.bytes().all(|b| b.is_ascii_digit()) {
            let ln = ln_s
                .parse::<usize>()
                .map_err(|_| format!("invalid line hint '@{ln_s}'"))?;
            if ln == 0 {
                return Err("line hint must be >= 1".to_string());
            }
            line_hint = Some(ln);
            rest = before;
        }
    }

    let mut kind: Option<Kind> = None;
    if let Some(colon_pos) = rest.find(':') {
        let bytes = rest.as_bytes();
        // Only treat a single `:` (not `::`) with a known kind token as a kind prefix.
        let is_double = colon_pos + 1 < bytes.len() && bytes[colon_pos + 1] == b':';
        if !is_double {
            let prefix = &rest[..colon_pos];
            let after = &rest[colon_pos + 1..];
            if let Some(k) = kind_from_selector_prefix(prefix) {
                if !after.is_empty() {
                    kind = Some(k);
                    rest = after;
                }
            }
        }
    }

    if rest.is_empty() {
        return Err(format!("empty symbol in selector: {sel}"));
    }
    Ok(TargetSelector::Symbol {
        qualified_symbol: rest.to_string(),
        kind,
        occurrence,
        line_hint,
    })
}

/// Separate parsing of `<path>:<selector>` without ever splitting on `::`.
/// Supports `\:` escape for literal colons in paths and filesystem-aware disambiguation
/// when unescaped literal colons appear in a path.
pub(crate) fn parse_target_spec(
    spec: &str,
    base_dir: Option<&Path>,
) -> Result<ParsedTargetSpec, String> {
    let bytes = spec.as_bytes();
    // Collect candidate single-colon delimiter indices (never escaped `\:` and never part of `::`).
    let mut single_colons: Vec<usize> = Vec::new();
    let mut has_escape = false;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            if bytes[i + 1] == b':' || bytes[i + 1] == b'\\' {
                has_escape = true;
            }
            i += 2;
            continue;
        }
        if bytes[i] == b':' {
            if i + 1 < bytes.len() && bytes[i + 1] == b':' {
                // Skip full `::` run — never a path:selector delimiter.
                while i < bytes.len() && bytes[i] == b':' {
                    i += 1;
                }
                continue;
            }
            // Skip Windows drive letter like `C:\...` or `C:/...`
            if i == 1 && bytes[0].is_ascii_alphabetic() {
                i += 1;
                continue;
            }
            single_colons.push(i);
        }
        i += 1;
    }

    if single_colons.is_empty() {
        return Err(
            "usage: zincos x <id|file:a-b|file:sym> [--lean] [--slice <var>] [--hint <goal>]"
                .to_string(),
        );
    }

    let split_idx = if has_escape || single_colons.len() == 1 {
        single_colons[0]
    } else {
        // Multiple single colons (e.g. `ns:v1/mod:part.rs:sym` or `file.rs:f:sym`).
        // Prefer the rightmost split whose left side is an existing file.
        let mut chosen: Option<usize> = None;
        for &idx in single_colons.iter().rev() {
            let cand_path = unescape_target_path(&spec[..idx]);
            let p = Path::new(&cand_path);
            let exists = p.is_file()
                || base_dir.is_some_and(|b| b.join(p).is_file());
            if exists {
                chosen = Some(idx);
                break;
            }
        }
        chosen.unwrap_or(single_colons[0])
    };

    let raw_path = &spec[..split_idx];
    let raw_sel = &spec[split_idx + 1..];
    if raw_path.is_empty() {
        return Err(format!("missing file path in spec: {spec}"));
    }
    let path = unescape_target_path(raw_path);
    let selector = parse_selector_str(raw_sel)?;
    Ok(ParsedTargetSpec {
        path,
        selector,
        raw_selector: raw_sel.to_string(),
    })
}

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
    let before_where = before_brace.split(" where ").next().unwrap_or(before_brace).trim();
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
    if clean.is_empty() { None } else { Some(clean) }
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
                while scopes.last().is_some_and(|(_, _, open_d)| *depth <= *open_d) {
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
                && (eff_trim.contains("struct") || eff_trim.contains("enum") || eff_trim.contains("union"))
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
                        if let Some((kind, raw_name, _exp)) = extract_def_pub(inner_body, Lang::Rs) {
                            let short = raw_name.rsplit("::").next().unwrap_or(&raw_name).to_string();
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
                    let short = raw_name.rsplit("::").next().unwrap_or(&raw_name).to_string();
                    if brace_scopes.is_empty() {
                        (short.clone(), raw_name.clone(), None)
                    } else {
                        let pfx = brace_scopes
                            .iter()
                            .map(|(s, _, _)| s.as_str())
                            .collect::<Vec<_>>()
                            .join("::");
                        let q = format!("{pfx}::{short}");
                        let alt = brace_scopes.last().and_then(|(_, tr, _)| {
                            tr.as_ref().map(|t| format!("{t}::{short}"))
                        });
                        (short, q, alt)
                    }
                }
                Lang::C => {
                    if raw_name.contains("::") {
                        let short = raw_name.rsplit("::").next().unwrap_or(&raw_name).to_string();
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
        Some(r) => format!("{r} for '{query}' in {file_display} ({} candidates):\n", candidates.len()),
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
        return Err(format!("symbol not found: {qualified_symbol}"));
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
                let p = Path::new(&n.path);
                if p.is_file() {
                    return extract_from_line(p, n.line as usize, &n.name, lean, slice_var, hint);
                }
            }
        }
    }

    let parsed = parse_target_spec(spec, None)?;
    let p = Path::new(&parsed.path);
    if !p.is_file() {
        return Err(format!("not found: {}", parsed.path));
    }

    match parsed.selector {
        TargetSelector::LineRange(a, b) => extract_range(p, a, b, lean, slice_var, hint),
        TargetSelector::Line(line_no) => {
            extract_from_line(p, line_no, &line_no.to_string(), lean, slice_var, hint)
        }
        TargetSelector::Symbol {
            qualified_symbol,
            kind,
            occurrence,
            line_hint,
        } => {
            let raw = fs::read_to_string(p).map_err(|e| format!("read:{e}"))?;
            let resolved = resolve_file_symbol(
                p,
                &raw,
                &qualified_symbol,
                kind,
                occurrence,
                line_hint,
            )?;
            extract_from_line(p, resolved.line, &resolved.qualified, lean, slice_var, hint)
        }
    }
}

/// SWE-Pruner style goal-hint filtering + repeated-line dedup (SWE-Pruner Pro).
fn hint_filter_lines(block: Vec<(usize, String)>, hint: &str) -> Vec<(usize, String)> {
    let toks: HashSet<String> = split_ident_tokens(hint)
        .into_iter()
        .filter(|t| t.len() >= 2)
        .collect();
    if toks.is_empty() {
        return block;
    }
    let mut kept = Vec::new();
    let mut skipped = 0usize;
    for (pos, (ln, text)) in block.into_iter().enumerate() {
        let t = text.trim();
        let line_toks: HashSet<String> = split_ident_tokens(t).into_iter().collect();
        let important = pos == 0
            || t.starts_with("return ")
            || t.starts_with("throw ")
            || t.starts_with("raise ")
            || line_toks.iter().any(|x| toks.contains(x));
        if important {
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

/// LLMLingua-2 + Selective Context: collapse multi-line docstrings to 1st line and monotonous runs.
fn lean_collapse(rows: Vec<(usize, String)>, lang: Option<Lang>, collapse_runs: bool) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut in_doc = false;
    let mut doc_delim = "";
    let mut doc_skipped = 0usize;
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
                    if doc_skipped > 0 {
                        out.push((0, format!("...[+{doc_skipped}L doc]")));
                        doc_skipped = 0;
                    }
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
                    out.push((ln, text.clone()));
                    in_doc = true;
                    doc_delim = delim;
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
        let is_data_line = collapse_runs && matches!(last_ch, ',' | ';') && !t.starts_with("return ");
        let sig = if is_data_line { Some((indent, last_ch)) } else { None };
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
    if let Some(h) = hint {
        if !lean || is_long {
            rows = hint_filter_lines(rows, h);
        }
    }
    if lean {
        rows = lean_collapse(rows, lang, is_long);
    }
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
        if prev_text.as_deref() == Some(rendered.as_str()) {
            rep += 1;
            continue;
        }
        if rep > 0 {
            out.push_str(&format!("  [x{}]\n", rep + 1));
            rep = 0;
        }
        prev_text = Some(rendered.clone());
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
    let base_indent = first.chars().take_while(|c| *c == ' ' || *c == '\t').count();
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
    for i in (header_end_idx + 1)..scan_limit {
        let ln = lines[i];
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

    for i in idx0..scan_limit {
        let eff = cleaned[i].as_str();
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

pub(crate) fn compute_symbol_span(lines: &[&str], lang: Option<Lang>, start_line: usize) -> SymbolSpan {
    let mut span = match lang {
        Some(Lang::Py) => compute_py_span(lines, start_line),
        Some(Lang::C) => compute_c_span(lines, start_line),
        _ => compute_brace_span(lines, lang, start_line),
    };
    if span.declaration_end.saturating_sub(span.declaration_start) + 1 > MAX_EXTRACT_LINES {
        span.truncated = true;
    }
    span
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
            if ln >= s && ln <= e { Some((ln, l)) } else { None }
        })
        .collect();
    let mut out = format!("{}#{s}-{e}{}\n", p.display(), format_tags(lean, slice_var, hint, truncated));
    out.push_str(&render_block(&block, lang, lean, slice_var, hint));
    if truncated {
        out.push_str(&format!("  ...[truncated at {MAX_EXTRACT_LINES}L; full L{s}-L{req_end}]\n"));
    }
    log_gain("x", raw.len(), out.len());
    Ok(out)
}

fn extract_from_line(
    p: &Path,
    start_line: usize,
    label: &str,
    lean: bool,
    slice_var: Option<&str>,
    hint: Option<&str>,
) -> Result<String, String> {
    let raw = fs::read_to_string(p).map_err(|e| format!("read:{e}"))?;
    let lines: Vec<&str> = raw.lines().collect();
    if start_line == 0 || start_line > lines.len() {
        return Err("line out of range".to_string());
    }
    let lang = detect_lang_pub(p);
    let span = compute_symbol_span(&lines, lang, start_line);
    let eff_start = span.declaration_start.max(1);
    let full_end = span.declaration_end.min(lines.len()).max(eff_start);
    let clamped_end = if span.truncated {
        eff_start.saturating_add(MAX_EXTRACT_LINES - 1).min(full_end)
    } else {
        full_end
    };

    let block: Vec<(usize, &str)> = lines
        .iter()
        .enumerate()
        .take(clamped_end)
        .skip(eff_start - 1)
        .map(|(i, l)| (i + 1, *l))
        .collect();
    let mut out = format!(
        "{}#{eff_start}-{clamped_end} ({label}){}\n",
        p.display(),
        format_tags(lean, slice_var, hint, span.truncated)
    );
    out.push_str(&render_block(&block, lang, lean, slice_var, hint));
    if span.truncated {
        out.push_str(&format!(
            "  ...[truncated at {MAX_EXTRACT_LINES}L; full L{eff_start}-L{full_end}]\n"
        ));
    }
    log_gain("x", raw.len(), out.len());
    Ok(out)
}

/// `zincos sig <file>` — Repomix-style full signatures/types without function bodies.
#[cfg(test)]
pub fn cmd_sig(target: &Path) -> Result<String, String> {
    cmd_sig_opts(target, false)
}

/// Signature extractor with optional `--compact` minification (H132),
/// Go struct field folding >15 fields (H136), and TS/JS union folding >5 branches (H137).
pub fn cmd_sig_opts(target: &Path, compact: bool) -> Result<String, String> {
    if !target.is_file() {
        return Err(format!("not found: {}", target.display()));
    }
    let raw = fs::read_to_string(target).map_err(|e| format!("read:{e}"))?;
    let Some(lang) = detect_lang_pub(target) else {
        return Err("unsupported file type".to_string());
    };
    let lines: Vec<&str> = raw.lines().collect();
    let mut out = format!("{} {}L [sig]\n", target.display(), lines.len());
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
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        let clean_owned = if matches!(lang, Lang::C | Lang::Js) {
            strip_comments_line(line, lang, &mut in_block_comment)
        } else {
            String::new()
        };
        let eff_line = if matches!(lang, Lang::C | Lang::Js) {
            clean_owned.as_str()
        } else {
            line
        };
        let eff_trim = eff_line.trim();
        if matches!(lang, Lang::C | Lang::Js) && eff_trim.is_empty() {
            i += 1;
            continue;
        }
        if lang == Lang::C {
            if in_c_typedef {
                if c_typedef_awaiting_alias {
                    if eff_trim.contains(';') {
                        if let Some((kind, name, _exp)) = extract_c_typedef_closing(eff_trim) {
                            out.push_str(&format!("L{}:{}: typedef {name}\n", c_typedef_start, kind.as_char()));
                        }
                        in_c_typedef = false;
                        c_typedef_awaiting_alias = false;
                        c_typedef_saw_brace = false;
                    }
                    update_braces(eff_line, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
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
                            out.push_str(&format!("L{}:{}: typedef {name}\n", c_typedef_start, kind.as_char()));
                        }
                        in_c_typedef = false;
                        c_typedef_saw_brace = false;
                    } else {
                        c_typedef_awaiting_alias = true;
                    }
                } else if !c_typedef_saw_brace && eff_trim.ends_with(';') && c_typedef_depth == 0 {
                    in_c_typedef = false;
                }
                update_braces(eff_line, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
                i += 1;
                continue;
            }
            if eff_trim.starts_with("typedef ")
                && (eff_trim.contains("struct") || eff_trim.contains("enum") || eff_trim.contains("union"))
                && !eff_trim.ends_with(';')
            {
                let mut opens = 0usize;
                let mut closes = 0usize;
                for b in eff_trim.bytes() {
                    if b == b'{' { opens += 1; } else if b == b'}' { closes += 1; }
                }
                c_typedef_depth = opens.saturating_sub(closes);
                c_typedef_start = i + 1;
                c_typedef_saw_brace = opens > 0;
                c_typedef_awaiting_alias = false;
                in_c_typedef = true;
                update_braces(eff_line, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
                i += 1;
                continue;
            }
            let depth_before = brace_depth;
            if let Some(cls) = pending_cpp_class.clone() {
                if eff_trim.contains('{') {
                    cur_cpp_class = Some((cls, depth_before));
                    pending_cpp_class = None;
                    update_braces(eff_line, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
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
                        out.push_str(&format!("L{}:{}:   {cls}:: {sig}\n", i + 1, kind.as_char()));
                        for k in i..=j {
                            update_braces(lines[k], &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
                        }
                        i = j + 1;
                        continue;
                    }
                }
                update_braces(eff_line, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
                i += 1;
                continue;
            }
        }
        if lang == Lang::Rs && brace_depth == 0 && trimmed.starts_with("impl") {
            let after_impl = trimmed.strip_prefix("impl").unwrap_or("").trim_start();
            if after_impl.starts_with('<') || after_impl.starts_with(' ') || trimmed.starts_with("impl ") {
                let header = trimmed.split('{').next().unwrap_or(trimmed).trim();
                let target_part = if let Some((_, rhs)) = header.rsplit_once(" for ") {
                    rhs.trim()
                } else {
                    header.strip_prefix("impl").unwrap_or(header).trim()
                };
                // Skip generic params prefix like `impl<T> Foo<T>`
                let ty_clean = target_part
                    .split('<')
                    .next()
                    .unwrap_or(target_part)
                    .trim();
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
            let mut sig = eff_trim.to_string();
            let mut j = i;
            let needs_close = match lang {
                Lang::Py => !sig.ends_with(':'),
                Lang::Md => false,
                Lang::C if kind == crate::graph::Kind::Class => false,
                _ => !sig.contains('{') && !sig.ends_with(';'),
            };
            if needs_close {
                while j + 1 < lines.len() && j - i < 8 {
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
            // H137: fold huge TS/JS literal/type unions (>5 `|` branches) in sig output.
            if lang == Lang::Js && (sig.starts_with("type ") || sig.starts_with("export type ")) && sig.matches('|').count() > 5 {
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
            out.push_str(&format!("L{}:{}: {prefix}{sig}\n", i + 1, kind.as_char()));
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
            if lang == Lang::Go && kind == crate::graph::Kind::Class && trimmed.contains("struct") && trimmed.contains('{') && !trimmed.contains('}') {
                let mut k = i + 1;
                let mut field_lines = 0usize;
                let mut depth = 1usize;
                while k < lines.len() && depth > 0 {
                    let lt = lines[k].trim();
                    for b in lt.bytes() {
                        if b == b'{' { depth += 1; } else if b == b'}' { depth = depth.saturating_sub(1); }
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
            for k in i..=j {
                if lang == Lang::C {
                    let s = if k == i { eff_line } else { lines[k] };
                    update_braces(s, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
                } else {
                    update_braces(lines[k], &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
                }
            }
            i = j + 1;
            continue;
        }
        if lang == Lang::Rs {
            update_braces(line, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
        } else if lang == Lang::C {
            update_braces(eff_line, &mut brace_depth, &mut cur_impl, &mut cur_cpp_class);
        }
        i += 1;
    }
    log_gain("sig", raw.len(), out.len());
    Ok(out)
}

fn compact_sig_line(sig: &str) -> String {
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

/// Extract traceback file paths (Python `File "...", line N` & JS/TS `at fn (path:line:col)`)
/// with geometric decay favoring innermost repository frames.
fn extract_traceback_frames(goal: &str) -> Vec<(String, f32)> {
    let mut frames: Vec<String> = Vec::new();
    for line in goal.lines() {
        let t = line.trim();
        // Python: File "path/to/file.py", line 123, in func
        if let Some(rest) = t.strip_prefix("File \"") {
            if let Some((path, _)) = rest.split_once('"') {
                let p = path.replace('\\', "/");
                if p.ends_with(".py")
                    && !p.contains("site-packages/")
                    && !p.contains("dist-packages/")
                    && !p.contains("/lib/python")
                    && !p.starts_with("<")
                {
                    frames.push(p);
                }
            }
        } else if t.starts_with("at ") && t.contains(':') {
            // JS/TS: at func (src/foo.ts:12:34) or at src/foo.ts:12:34
            // Rust backtrace: at ./src/foo.rs:45:9
            let inner = if let Some((_, rhs)) = t.rsplit_once('(') {
                rhs.trim_end_matches(')')
            } else {
                t.trim_start_matches("at ").trim()
            };
            if let Some((path, _)) = inner.split_once(':') {
                let p = path.trim_start_matches("./").replace('\\', "/");
                if ((p.ends_with(".ts") || p.ends_with(".tsx") || p.ends_with(".js") || p.ends_with(".jsx"))
                    && !p.contains("node_modules/"))
                    || (p.ends_with(".rs") && !p.contains("/rustc/") && !p.contains(".cargo/registry/"))
                {
                    frames.push(p);
                }
            }
        } else if t.contains(".go:") || t.contains(".rs:") {
            // Go stack trace: `/path/file.go:123 +0x1a` or Rust panic: `panicked at src/foo.rs:45:9:`
            for tok in t.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '\'' | '"')) {
                if let Some((path, rest)) = tok.split_once(':') {
                    let has_line = rest.bytes().next().map_or(false, |b| b.is_ascii_digit());
                    if !has_line {
                        continue;
                    }
                    let p = path.trim_start_matches("./").replace('\\', "/");
                    if p.ends_with(".go")
                        && !p.contains("/go/src/")
                        && !p.contains("/pkg/mod/")
                    {
                        frames.push(p);
                    } else if p.ends_with(".rs")
                        && !p.contains("/rustc/")
                        && !p.contains(".cargo/registry/")
                    {
                        frames.push(p);
                    }
                }
            }
        }
    }
    // Innermost frames (end of traceback) get highest weight (geometric decay 0.72)
    let mut out = Vec::new();
    for (idx, p) in frames.into_iter().rev().enumerate() {
        let w = 0.030 * 0.72f32.powi(idx.min(6) as i32);
        out.push((p.to_lowercase(), w));
    }
    out
}

/// Measure fraction of code-like tokens (snake_case, CamelCase, paths, CLI flags) in query.
fn code_token_density(goal: &str) -> f32 {
    let mut total = 0usize;
    let mut codey = 0usize;
    for raw in goal.split(|c: char| c.is_whitespace() || "`'\"(),;:[]{}<>".contains(c)) {
        if raw.len() < 3 { continue; }
        total += 1;
        let has_upper_mid = raw.chars().skip(1).any(|c| c.is_ascii_uppercase());
        if raw.contains('_') || raw.contains('/') || raw.starts_with("--") || has_upper_mid || raw.contains('.') {
            codey += 1;
        }
    }
    if total == 0 { 0.5 } else { codey as f32 / total as f32 }
}

/// Extract lowercase literal filename/path hints from a goal/issue text.
fn literal_hints(goal: &str) -> Vec<String> {
    let mut hints = Vec::new();
    for raw in goal.split(|c: char| c.is_whitespace() || "`'\"(),;:[]{}<>".contains(c)) {
        let tok = raw.trim_matches(|c: char| c == '.' || c == '#');
        if tok.len() < 4 {
            continue;
        }
        let low = tok.to_lowercase();
        if low.contains('/') || low.ends_with(".py") || low.ends_with(".rs")
            || low.ends_with(".ts") || low.ends_with(".tsx") || low.ends_with(".js")
            || low.ends_with(".jsx") || low.ends_with(".go") || low.ends_with(".java")
            || low.contains('_')
        {
            hints.push(low);
        } else if low.contains('-') && low.len() >= 6 && !low.starts_with('-') {
            // Map CLI flags / event names `ignore-paths` -> `ignore_paths`
            let sn = low.replace('-', "_");
            hints.push(sn);
        } else if tok.chars().all(|c| c.is_ascii_alphanumeric()) && tok.len() >= 5 {
            hints.push(low);
        }
    }
    hints.sort();
    hints.dedup();
    hints
}

/// Compact head probe (DQP consensus): first 24 word tokens (>=3 chars, ASCII)
/// of the goal's head (600 chars) — mirrors the curated short-query protocol.
pub fn head_probe(goal: &str) -> String {
    let head_end = {
        let mut c = goal.len().min(600);
        while c > 0 && !goal.is_char_boundary(c) {
            c -= 1;
        }
        c
    };
    let head = &goal[..head_end];
    let b = head.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    let mut count = 0;
    while i < b.len() && count < 24 {
        // token start: [A-Za-z_]
        if b[i].is_ascii_alphabetic() || b[i] == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            if i - start >= 3 {
                if count > 0 {
                    out.push(' ');
                }
                out.push_str(&head[start..i]);
                count += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Fast-path BM25 over `FastLocGraph` SoA byte slices (zero-String-alloc on 40k+ nodes).
fn bm25_fast_loc(fg: &crate::graph::FastLocGraph<'_>, goal: &str) -> Vec<f32> {
    let q_toks: Vec<String> = crate::dsl::split_ident_tokens(goal)
        .into_iter()
        .filter(|t| t.len() >= 2 && !crate::dsl::is_q_stop(t.as_str()))
        .collect();
    let n = fg.n_nodes();
    let mut scores = vec![0.0f32; n];
    if q_toks.is_empty() || n == 0 {
        return scores;
    }
    let q_set: std::collections::HashSet<&str> = q_toks.iter().map(String::as_str).collect();
    let q_bytes: Vec<(&[u8], u8, u8)> = q_set
        .iter()
        .map(|s| {
            let b = s.as_bytes();
            (b, b[0].to_ascii_lowercase(), b[0].to_ascii_uppercase())
        })
        .collect();
    #[inline]
    fn contains_ci_b(hay: &[u8], needle: &[u8], lo: u8, up: u8) -> bool {
        let nl = needle.len();
        if nl > hay.len() {
            return false;
        }
        let end = hay.len() - nl + 1;
        let rest = &needle[1..];
        for i in 0..end {
            let c = hay[i];
            if (c == lo || c == up) && hay[i + 1..i + nl].eq_ignore_ascii_case(rest) {
                return true;
            }
        }
        false
    }

    let mut matching: Vec<(usize, Vec<String>)> = Vec::with_capacity(64);
    let mut total_len = 0usize;
    let mut df: crate::graph::FxHashMap<String, usize> = crate::graph::FxHashMap::default();
    for i in 0..n {
        let is_file = fg.kinds[i] == b'F';
        let nb = fg.names[i];
        let pid = fg.path_ids[i] as usize;
        let pb = fg.paths[pid].as_bytes();
        let maybe_hit = q_bytes.iter().any(|&(qb, lo, up)| {
            contains_ci_b(nb, qb, lo, up) || (is_file && contains_ci_b(pb, qb, lo, up))
        });
        if !maybe_hit {
            total_len += (nb.len() / 6).max(1) * 2 + if is_file { (pb.len() / 6).max(1) } else { 0 };
            continue;
        }
        let n_str = std::str::from_utf8(nb).unwrap_or("");
        let mut toks = crate::dsl::split_ident_tokens(n_str);
        if is_file {
            if n_str.eq_ignore_ascii_case("__init__")
                || n_str.eq_ignore_ascii_case("index")
                || n_str.eq_ignore_ascii_case("mod")
            {
                let p_str = fg.paths[pid];
                if let Some((parent, _)) = p_str.rsplit_once('/') {
                    let dir_name = parent.rsplit('/').next().unwrap_or(parent);
                    toks.extend(crate::dsl::split_ident_tokens(dir_name));
                }
            }
        }
        toks.extend(toks.clone());
        if is_file {
            toks.extend(crate::dsl::split_ident_tokens(fg.paths[pid]));
        }
        total_len += toks.len();
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for t in &toks {
            if q_set.contains(t.as_str()) && seen.insert(t.as_str()) {
                *df.entry(t.clone()).or_insert(0) += 1;
            }
        }
        matching.push((i, toks));
    }
    let avgdl = (total_len as f32 / n as f32).max(1.0);
    let k1 = 1.2f32;
    let b = 0.75f32;
    for (idx, toks) in &matching {
        let dl = toks.len() as f32;
        let mut s = 0.0f32;
        for qt in &q_toks {
            let tf = toks.iter().filter(|t| *t == qt).count() as f32;
            if tf == 0.0 {
                continue;
            }
            let df_t = *df.get(qt).unwrap_or(&0) as f32;
            let idf = ((n as f32 - df_t + 0.5) / (df_t + 0.5) + 1.0).ln();
            s += idf * (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / avgdl));
        }
        scores[*idx] = s;
    }
    scores
}

/// `zincos loc "<goal>" [-i idx] [-n limit] [--coarse]` — Agentless + LocAgent + SWE-Fixer + SubgraphRAG + RRF(BM25F).
/// Options for `cmd_loc` (cascade experiment).
#[derive(Default, Clone)]
pub struct LocOpts {
    /// Print intrinsic confidence signals (`zconf=<top>:<peak>:<share>:<near>`).
    pub conf: bool,
    /// Cascade: expand list to this K2 when confidence is below `cascade_thresh`.
    pub cascade: Option<usize>,
    /// Optional override for cascade confidence threshold (default 0.96).
    pub casc_thresh: Option<f32>,
    /// H128: optional session state file of already-seen paths to omit from output.
    pub seen_path: Option<std::path::PathBuf>,
    /// Exact symbol name match mode: boost matching symbol definitions (even in noise/test paths) and relax cutoff.
    pub exact: bool,
}

pub fn cmd_loc(goal: &str, idx_path: &Path, limit: usize, coarse: bool, opts: &LocOpts) -> Result<String, String> {
    // Nível 2: if a live `zincos serve` Unix socket exists for standard queries, answer from RAM (~0.4ms).
    #[cfg(unix)]
    if opts.cascade.is_none() && opts.casc_thresh.is_none() && opts.seen_path.is_none() && !opts.exact {
        if let Some(hit) = crate::serve::try_query_daemon(idx_path, goal, limit, coarse, opts.conf) {
            return Ok(hit);
        }
    }
    // Nível 1 + Nível 3: single-open read-only `mmap` over `ZBND1` bundle when present.
    let bnd_path = crate::serve::bundle_path_for(idx_path);
    if bnd_path.is_file() {
        if let Ok(mb) = crate::serve::MappedBuf::open_ro(&bnd_path) {
            if let Some(sp) = crate::serve::parse_bundle_spans(mb.as_slice()) {
                let all = mb.as_slice();
                let raw_idx = &all[sp.idx.0..sp.idx.1];
                let inv = &all[sp.inv.0..sp.inv.1];
                let ninv = &all[sp.ninv.0..sp.ninv.1];
                let hist_s = std::str::from_utf8(&all[sp.hist.0..sp.hist.1]).unwrap_or("");
                return cmd_loc_inner(
                    goal,
                    idx_path,
                    raw_idx,
                    if inv.is_empty() { None } else { Some(inv) },
                    if ninv.is_empty() { None } else { Some(ninv) },
                    if hist_s.is_empty() { None } else { Some(hist_s) },
                    limit,
                    coarse,
                    opts,
                );
            }
        }
    }
    let raw_idx = fs::read(idx_path).map_err(|e| format!("load:{e}"))?;
    let inv_path = std::path::PathBuf::from(format!("{}.inv", idx_path.display()));
    let inv_data = fs::read(&inv_path).ok();
    let ninv_path = std::path::PathBuf::from(format!("{}.ninv", idx_path.display()));
    let ninv_data = fs::read(&ninv_path).ok();
    let hist_path = std::path::PathBuf::from(format!("{}.hist", idx_path.display()));
    let hist_data = fs::read_to_string(&hist_path).ok();
    cmd_loc_inner(
        goal,
        idx_path,
        &raw_idx,
        inv_data.as_deref(),
        ninv_data.as_deref(),
        hist_data.as_deref(),
        limit,
        coarse,
        opts,
    )
}

/// Zero-alloc RAM-resident query scratch arena used by `RamIndex` (`zincos serve`).
pub struct RamScratch {
    pub ppr: crate::graph::PprScratch,
    pub bm_scores: Vec<f32>,
    pub bm_touched: Vec<usize>,
    pub p_ppr: Vec<f32>,
    pub p_b1: Vec<f32>,
    pub p_b2: Vec<f32>,
    pub p_b3: Vec<f32>,
    pub p_bm25: Vec<f32>,
    pub low_buf: Vec<u8>,
}

impl RamScratch {
    pub fn new(n_nodes: usize, n_paths: usize, n_files: usize) -> Self {
        Self {
            ppr: crate::graph::PprScratch::new(n_nodes),
            bm_scores: vec![0.0f32; n_files],
            bm_touched: Vec::with_capacity(n_files.min(2048)),
            p_ppr: vec![0.0f32; n_paths],
            p_b1: vec![0.0f32; n_paths],
            p_b2: vec![0.0f32; n_paths],
            p_b3: vec![0.0f32; n_paths],
            p_bm25: vec![0.0f32; n_paths],
            low_buf: Vec::with_capacity(128),
        }
    }
}

fn has_test_intent(goal: &str) -> bool {
    let low = goal.to_ascii_lowercase();
    if low.contains("_test") || low.contains("test_") {
        return true;
    }
    low.split(|c: char| !c.is_ascii_alphanumeric()).any(|tok| {
        matches!(
            tok,
            "test"
                | "tests"
                | "spec"
                | "specs"
                | "fixture"
                | "fixtures"
                | "conftest"
                | "mock"
                | "mocks"
                | "assert"
                | "pytest"
                | "unittest"
        )
    })
}

/// Zero-copy, zero-varint, touched-set `loc` hot path for RAM-resident `zincos serve`.
#[allow(clippy::too_many_arguments)]
pub fn cmd_loc_ram(
    goal: &str,
    fg: &crate::graph::OwnedFastLoc,
    inv: &crate::intel::FlatInv3,
    ninv_data: Option<&[u8]>,
    hist_data: Option<&str>,
    sc: &mut RamScratch,
    limit: usize,
    coarse: bool,
    conf: bool,
) -> Result<String, String> {
    let allow_tests = has_test_intent(goal);
    let is_eff_noise_path = |p: &str| {
        if allow_tests {
            Graph::is_non_test_noise(p)
        } else {
            Graph::is_noise_path(p)
        }
    };
    let is_eff_noise_pid = |pid: usize| {
        if allow_tests {
            fg.paths.get(pid).is_some_and(|p| Graph::is_non_test_noise(p))
        } else {
            fg.path_noise[pid]
        }
    };
    let is_eff_noise_node = |i: usize| {
        if allow_tests {
            fg.kinds[i] == b'm'
                || fg
                    .paths
                    .get(fg.path_ids[i] as usize)
                    .is_some_and(|p| Graph::is_non_test_noise(p))
        } else {
            fg.is_noise(i)
        }
    };
    let body_ranked = inv.query_bm25f(goal, 60, &mut sc.bm_scores, &mut sc.bm_touched);
    let n_nodes = fg.n_nodes();
    let seeds = ninv_data
        .and_then(|buf| Graph::query_node_inv_bytes(buf, goal, n_nodes))
        .unwrap_or_else(|| vec![0.0f32; n_nodes]);
    let has_graph_seeds = seeds.iter().any(|&x| x > 0.0);
    if !has_graph_seeds && body_ranked.is_empty() {
        return Ok("0hit\n".to_string());
    }
    if has_graph_seeds {
        fg.ppr_forward_push_scratch(&seeds, 0.85, &mut sc.ppr);
    } else {
        sc.ppr.pi.iter_mut().for_each(|v| *v = 0.0);
    }
    let np = fg.paths.len();
    if sc.p_ppr.len() < np {
        sc.p_ppr.resize(np, 0.0);
        sc.p_b1.resize(np, 0.0);
        sc.p_b2.resize(np, 0.0);
        sc.p_b3.resize(np, 0.0);
        sc.p_bm25.resize(np, 0.0);
    }
    sc.p_ppr[..np].fill(0.0);
    sc.p_b1[..np].fill(0.0);
    sc.p_b2[..np].fill(0.0);
    sc.p_b3[..np].fill(0.0);
    let ranks = &sc.ppr.pi;
    for i in 0..n_nodes {
        if is_eff_noise_node(i) { continue; }
        let pid = fg.path_ids[i] as usize;
        let b = seeds[i];
        if b > 0.0 {
            if b > sc.p_b1[pid] {
                sc.p_b3[pid] = sc.p_b2[pid];
                sc.p_b2[pid] = sc.p_b1[pid];
                sc.p_b1[pid] = b;
            } else if b > sc.p_b2[pid] {
                sc.p_b3[pid] = sc.p_b2[pid];
                sc.p_b2[pid] = b;
            } else if b > sc.p_b3[pid] {
                sc.p_b3[pid] = b;
            }
        }
        let p = ranks[i];
        if p > sc.p_ppr[pid] {
            sc.p_ppr[pid] = p;
        }
    }
    let mut max_b = 1e-6f32;
    let mut max_p = 1e-6f32;
    for pid in 0..np {
        if is_eff_noise_pid(pid) { sc.p_bm25[pid] = 0.0; continue; }
        let agg = sc.p_b1[pid] + 0.25 * sc.p_b2[pid] + 0.12 * sc.p_b3[pid];
        sc.p_bm25[pid] = agg;
        if agg > max_b { max_b = agg; }
        if sc.p_ppr[pid] > max_p { max_p = sc.p_ppr[pid]; }
    }
    let mut graph_ranked: Vec<(&str, f32)> = Vec::with_capacity(np);
    for pid in 0..np {
        if is_eff_noise_pid(pid) { continue; }
        let b = sc.p_bm25[pid];
        let p = sc.p_ppr[pid];
        let score = if b > 0.0 { 0.85 * (b / max_b) + 0.15 * (p / max_p) } else { 0.08 * (p / max_p) };
        graph_ranked.push((fg.paths[pid].as_str(), score));
    }
    graph_ranked.sort_unstable_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(b.0)));

    let ranked: Vec<(&str, f32)> = if !body_ranked.is_empty() {
        const RRF_K: f32 = 25.0;
        let density = code_token_density(goal);
        let q_words = goal.split_whitespace().count();
        let (len_g, len_b) = if q_words <= 25 { (0.12f32, -0.08f32) } else if q_words >= 150 { (-0.08f32, 0.12f32) } else { (0.0, 0.0) };
        let w_graph = (0.90 + 0.30 * density + len_g).max(0.60);
        let w_body = (1.10 - 0.25 * density + len_b).max(0.60);
        let mut fused: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
        for (i, &(path, s)) in graph_ranked.iter().take(60).enumerate() {
            if s > 0.0 {
                *fused.entry(path).or_insert(0.0) += w_graph / (RRF_K + (i as f32) + 1.0);
            }
        }
        for (i, (path, _)) in body_ranked.iter().enumerate() {
            if !is_eff_noise_path(path) {
                *fused.entry(path.as_str()).or_insert(0.0) += w_body / (RRF_K + (i as f32) + 1.0);
            }
        }
        // H163 test -> prod
        if !allow_tests {
            let mut prod_votes: Vec<String> = Vec::new();
            for (path, _) in body_ranked.iter().take(20) {
                if !Graph::is_noise_path(path) { continue; }
                let fname = path.rsplit('/').next().unwrap_or(path.as_str());
                let low = fname.to_ascii_lowercase();
                let stem = if let Some(r) = low.strip_prefix("test_") { r.split('.').next().unwrap_or("") }
                    else if let Some(r) = low.strip_suffix("_test.go") { r }
                    else if let Some(r) = low.strip_suffix("_test.rs") { r }
                    else { continue };
                if stem.len() >= 4 && !prod_votes.iter().any(|s| s == stem) {
                    prod_votes.push(stem.to_string());
                }
            }
            if !prod_votes.is_empty() {
                for p_s in &fg.paths {
                    let p_str = p_s.as_str();
                    if Graph::is_noise_path(p_str) { continue; }
                    let fname = p_str.rsplit('/').next().unwrap_or(p_str);
                    let pstem = fname.split('.').next().unwrap_or(fname).to_ascii_lowercase();
                    if prod_votes.iter().any(|s| s == &pstem) {
                        *fused.entry(p_str).or_insert(0.0) += 0.04;
                    }
                }
            }
        }
        // Stage-2 score-aware fusion
        {
            const ALPHA: f32 = 0.30;
            let mut inv_raw: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
            let mut inv_top1 = 0.0f32;
            let mut inv_top2 = 0.0f32;
            for (path, s) in &body_ranked {
                if *s > 0.0 && !is_eff_noise_path(path) {
                    inv_raw.insert(path.as_str(), *s);
                    if *s > inv_top1 { inv_top2 = inv_top1; inv_top1 = *s; } else if *s > inv_top2 { inv_top2 = *s; }
                }
            }
            let mut ninv_raw: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
            let mut ppr_raw: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
            for pid in 0..np {
                if is_eff_noise_pid(pid) { continue; }
                let p = fg.paths[pid].as_str();
                if fused.contains_key(p) {
                    if sc.p_bm25[pid] > 0.0 { ninv_raw.insert(p, sc.p_bm25[pid]); }
                    if sc.p_ppr[pid] > 0.0 { ppr_raw.insert(p, sc.p_ppr[pid]); }
                }
            }
            fn norm_cz<'a>(m: &crate::graph::FxHashMap<&'a str, f32>) -> crate::graph::FxHashMap<&'a str, f32> {
                let mut out: crate::graph::FxHashMap<&'a str, f32> = crate::graph::FxHashMap::default();
                if m.is_empty() { return out; }
                let cnt = m.len() as f32;
                let mean = m.values().copied().sum::<f32>() / cnt;
                let sigma = (m.values().map(|&v| (v - mean) * (v - mean)).sum::<f32>() / cnt).sqrt();
                if sigma < 1e-9 { return out; }
                let mut mx = 0.0f32;
                for (&k, &v) in m {
                    let z = ((v - mean) / (sigma + 1e-9)).max(0.0);
                    if z > mx { mx = z; }
                    out.insert(k, z);
                }
                if mx > 0.0 { for v in out.values_mut() { *v /= mx; } }
                out
            }
            let inv_n = norm_cz(&inv_raw);
            let ninv_n = norm_cz(&ninv_raw);
            let ppr_n = norm_cz(&ppr_raw);
            let (wi, wn, wp) = if inv_top2 > 0.0 && (inv_top1 / inv_top2) >= 1.5 { (0.65, 0.25, 0.10) } else { (0.50, 0.35, 0.15) };
            let max_rrf = fused.values().copied().fold(0.0f32, f32::max);
            if max_rrf > 0.0 {
                for (&path, score) in fused.iter_mut() {
                    let chan = wi * *inv_n.get(path).unwrap_or(&0.0) + wn * *ninv_n.get(path).unwrap_or(&0.0) + wp * *ppr_n.get(path).unwrap_or(&0.0);
                    *score = ALPHA * (*score / max_rrf) + (1.0 - ALPHA) * chan;
                }
            }
        }
        // Post Stage-2 traceback boost
        let tb_frames = extract_traceback_frames(goal);
        if !tb_frames.is_empty() {
            for p_s in &fg.paths {
                let p_str = p_s.as_str();
                if is_eff_noise_path(p_str) { continue; }
                let low = p_str.to_lowercase();
                for (fp, w) in &tb_frames {
                    if fp.ends_with(low.as_str()) || low.ends_with(fp.as_str()) {
                        *fused.entry(p_str).or_insert(0.0) += *w;
                        break;
                    }
                }
            }
        }
        let hints = literal_hints(goal);
        if !hints.is_empty() {
            for (path, score) in fused.iter_mut() {
                let low = path.to_lowercase();
                let (parent, fname) = low.rsplit_once('/').unwrap_or(("", low.as_str()));
                let stem = fname.split('.').next().unwrap_or(fname);
                let eff_stem = if stem == "__init__" || stem == "index" || stem == "mod" { parent.rsplit('/').next().unwrap_or(parent) } else { stem };
                let exact = hints.iter().any(|h| (h.contains('/') && low.ends_with(h.as_str())) || (h.contains('.') && fname == h.as_str()) || (eff_stem.len() >= 5 && eff_stem == h.as_str()));
                if exact {
                    *score += 0.18;
                } else if eff_stem.len() >= 5 && eff_stem.is_ascii() {
                    let sb = eff_stem.as_bytes();
                    let s_n = sb.len() - 3;
                    let hit4 = hints.iter().any(|h| {
                        if h.len() < 6 || !h.is_ascii() || h.contains('/') || h.contains('.') { return false; }
                        let hb = h.as_bytes();
                        let h_n = hb.len() - 3;
                        let mut inter = 0usize;
                        for i in 0..s_n { if hb.windows(4).any(|w| w == &sb[i..i + 4]) { inter += 1; } }
                        let union = s_n + h_n - inter.min(s_n.min(h_n));
                        union > 0 && (inter as f32 / union as f32) >= 0.45
                    });
                    if hit4 { *score += 0.04; } else if eff_stem.len() >= 5 && eff_stem.is_ascii() {
                        let sub_hit = hints.iter().any(|h| h.len() >= 6 && !h.contains('/') && !h.contains('.') && (eff_stem.contains(h.as_str()) || h.contains(eff_stem)));
                        if sub_hit { *score += 0.04; }
                    }
                }
            }
        }
        // Bigram phrase boost (zero-alloc)
        {
            let seq: Vec<String> = split_ident_tokens(goal).into_iter().filter(|t| t.len() >= 3 && !crate::dsl::is_q_stop(t.as_str())).take(40).collect();
            if seq.len() >= 2 {
                let mut pairs: Vec<String> = Vec::new();
                for w in seq.windows(2) {
                    if w[0] != w[1] {
                        let p = format!("{}_{}", w[0], w[1]);
                        if !pairs.contains(&p) { pairs.push(p); }
                        if pairs.len() >= 18 { break; }
                    }
                }
                if !pairs.is_empty() {
                    let mut active = vec![false; np];
                    for (pid, p_s) in fg.paths.iter().enumerate() {
                        if !is_eff_noise_pid(pid) && fused.contains_key(p_s.as_str()) { active[pid] = true; }
                    }
                    let pair_bytes: Vec<&[u8]> = pairs.iter().map(|s| s.as_bytes()).collect();
                    let mut matched = vec![false; np];
                    for (pid, p_s) in fg.paths.iter().enumerate() {
                        if !active[pid] { continue; }
                        sc.low_buf.clear();
                        sc.low_buf.extend(p_s.bytes().map(|b| b.to_ascii_lowercase()));
                        if pair_bytes.iter().any(|p| sc.low_buf.windows(p.len()).any(|w| w == *p)) { matched[pid] = true; }
                    }
                    for ni in 0..n_nodes {
                        let pid = fg.path_ids[ni] as usize;
                        if !active[pid] || matched[pid] { continue; }
                        let nb = &fg.names[ni];
                        if nb.len() < 7 { continue; }
                        sc.low_buf.clear();
                        sc.low_buf.extend(nb.iter().map(|b| b.to_ascii_lowercase()));
                        if pair_bytes.iter().any(|p| sc.low_buf.windows(p.len()).any(|w| w == *p)) { matched[pid] = true; }
                    }
                    for (pid, &m) in matched.iter().enumerate() {
                        if m { if let Some(s) = fused.get_mut(fg.paths[pid].as_str()) { *s += 0.05; } }
                    }
                }
            }
        }
        // DQP + title + entity + IDF probes (all hitting FlatInv3 zero-varint!)
        {
            let probe = head_probe(goal);
            if !probe.is_empty() {
                let mut probe_paths: Vec<String> = Vec::with_capacity(10);
                for (p, _) in inv.query_bm25f(&probe, 5, &mut sc.bm_scores, &mut sc.bm_touched) {
                    if !is_eff_noise_path(&p) && !probe_paths.contains(&p) { probe_paths.push(p); }
                }
                let seeds_p = ninv_data.and_then(|buf| Graph::query_node_inv_bytes(buf, &probe, n_nodes)).unwrap_or_default();
                if seeds_p.iter().any(|&x| x > 0.0) {
                    let mut idxs: Vec<usize> = (0..n_nodes).filter(|&i| seeds_p[i] > 0.0 && !is_eff_noise_node(i)).collect();
                    idxs.sort_unstable_by(|&a, &b| seeds_p[b].partial_cmp(&seeds_p[a]).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.cmp(&b)));
                    for ni in idxs {
                        let p = &fg.paths[fg.path_ids[ni] as usize];
                        if !is_eff_noise_path(p) && !probe_paths.contains(p) { probe_paths.push(p.clone()); }
                        if probe_paths.len() >= 10 { break; }
                    }
                }
                for (path, score) in fused.iter_mut() {
                    if probe_paths.iter().any(|p| p == *path) { *score += 0.15; }
                }
            }
            if let Some(title) = goal.lines().map(str::trim).find(|l| l.len() >= 12) {
                let t_slice: String = title.chars().take(200).collect();
                if t_slice.len() + 20 < goal.len() {
                    for (tp, _) in inv.query_bm25f(&t_slice, 5, &mut sc.bm_scores, &mut sc.bm_touched) {
                        if !is_eff_noise_path(&tp) { if let Some(s) = fused.get_mut(tp.as_str()) { *s += 0.06; } }
                    }
                }
            }
            let mut ent: Vec<&str> = Vec::new();
            for raw in goal.split(|c: char| c.is_whitespace() || "`'\"(),;:[]{}<>".contains(c)) {
                let tok = raw.trim_matches(|c: char| c == '.' || c == '#');
                if tok.len() < 4 || tok.len() > 64 { continue; }
                if tok.contains('_') || tok.starts_with("--") || tok.bytes().skip(1).any(|b| b.is_ascii_uppercase()) || tok.contains('.') {
                    if !ent.contains(&tok) { ent.push(tok); if ent.len() >= 24 { break; } }
                }
            }
            if ent.len() >= 2 {
                for (ep, _) in inv.query_bm25f(&ent.join(" "), 5, &mut sc.bm_scores, &mut sc.bm_touched) {
                    if !is_eff_noise_path(&ep) { if let Some(s) = fused.get_mut(ep.as_str()) { *s += 0.08; } }
                }
            }
            if q_words >= 40 {
                let q_map = crate::intel::weighted_query_tokens_pub(goal);
                let top_idf = inv.query_top_idf_map(&q_map, 10);
                if top_idf.len() >= 3 {
                    for (ip, _) in inv.query_bm25f(&top_idf.join(" "), 5, &mut sc.bm_scores, &mut sc.bm_touched) {
                        if !is_eff_noise_path(&ip) { if let Some(s) = fused.get_mut(ip.as_str()) { *s += 0.04; } }
                    }
                }
            }
        }
        let mut v: Vec<(&str, f32)> = fused.into_iter().collect();
        v.sort_unstable_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(b.0)));
        if let Some(hraw) = hist_data {
            let top_seeds: Vec<&str> = v.iter().take(3).map(|(p, _)| *p).collect();
            let hboost = crate::intel::query_hist_boost_str(hraw, goal, &top_seeds);
            if !hboost.is_empty() {
                let hmap: crate::graph::FxHashMap<&str, f32> = hboost.iter().map(|(k, w)| (k.as_str(), *w)).collect();
                for (path, score) in v.iter_mut() { if let Some(&add) = hmap.get(*path) { *score += add; } }
                v.sort_unstable_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(b.0)));
            }
        }
        if v.len() > 5 && v[0].1 >= 0.70 {
            let mut top3_pid = vec![false; np];
            for &(p, _) in v.iter().take(3) {
                if let Some(&pid) = fg.pid_of.get(p) { top3_pid[pid] = true; }
            }
            let mut nbr_of_top3 = vec![0u8; np];
            for &(p, _) in v.iter().take(3) {
                if let Some(&tpid) = fg.pid_of.get(p) {
                    let mut seen_dst = vec![false; np];
                    for u in 0..n_nodes {
                        if fg.path_ids[u] as usize != tpid { continue; }
                        for &dst in &fg.out_dst[fg.out_off[u] as usize..fg.out_off[u + 1] as usize] {
                            let dp = fg.path_ids[dst as usize] as usize;
                            if !top3_pid[dp] && !seen_dst[dp] { seen_dst[dp] = true; nbr_of_top3[dp] = nbr_of_top3[dp].saturating_add(1); }
                        }
                        for &src in &fg.in_dst[fg.in_off[u] as usize..fg.in_off[u + 1] as usize] {
                            let sp = fg.path_ids[src as usize] as usize;
                            if !top3_pid[sp] && !seen_dst[sp] { seen_dst[sp] = true; nbr_of_top3[sp] = nbr_of_top3[sp].saturating_add(1); }
                        }
                    }
                }
            }
            let top3_ref = v[0].1;
            let mut inv_has: crate::graph::FxHashMap<&str, bool> = crate::graph::FxHashMap::default();
            for (p, s) in &body_ranked { if *s > 0.0 { inv_has.insert(p.as_str(), true); } }
            let mut changed = false;
            for (p, s) in v.iter_mut().skip(5).take(25) {
                if let Some(&pid) = fg.pid_of.get(*p) {
                    if nbr_of_top3[pid] >= 2 { *s += 0.03 * top3_ref; changed = true; }
                    if (sc.p_bm25[pid] > 0.0 || *inv_has.get(*p).unwrap_or(&false)) && nbr_of_top3[pid] >= 1 { *s += 0.05 * top3_ref; changed = true; }
                }
            }
            if changed { v.sort_unstable_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)); }
        }
        v
    } else {
        graph_ranked
    };
    let Some(&(_, top_score)) = ranked.first() else { return Ok("0hit\n".to_string()); };
    let cutoff = top_score * 0.15;
    let mut out = String::new();
    if conf {
        let second = ranked.get(1).map(|&(_, s)| s).unwrap_or(0.0);
        let peak = if ranked.len() >= 2 { top_score / (second + 1e-9) } else { 999.0 };
        let mass: f32 = ranked.iter().take(5).map(|&(_, s)| s).sum();
        let near = ranked.iter().take(20).filter(|&&(_, s)| s >= top_score * 0.8).count();
        out.push_str(&format!("zconf={top_score:.4}:{peak:.4}:{:.4}:{near}\n", top_score / (mass + 1e-9)));
    }
    let top_paths: Vec<&str> = ranked.into_iter().take(limit.clamp(1, 20)).take_while(|&(_, s)| s >= cutoff).map(|(p, _)| p).collect();
    if coarse {
        for p in top_paths { out.push_str(p); out.push('\n'); }
    } else {
        append_fine_loc(
            &mut out,
            goal,
            &top_paths,
            top_score,
            conf,
            0.96,
            &fg.paths,
            &fg.kinds,
            &fg.path_ids,
            &fg.lines,
            &fg.names,
        );
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn append_fine_loc<P: AsRef<str>, N: AsRef<[u8]>>(
    out: &mut String,
    goal: &str,
    top_paths: &[&str],
    top_score: f32,
    conf: bool,
    cascade_thresh: f32,
    paths: &[P],
    kinds: &[u8],
    path_ids: &[u32],
    lines: &[u32],
    names: &[N],
) {
    // H087+H088: rank symbols within each top-K file against query tokens
    // instead of blindly showing the first 5 lines in file order.
    let q_toks: HashSet<String> = split_ident_tokens(goal).into_iter().filter(|t| t.len() >= 2).collect();
    let sym_score = |name: &str, kind: char| -> u32 {
        if q_toks.is_empty() {
            return 0;
        }
        let mut sc = 0u32;
        let low = name.to_ascii_lowercase();
        if q_toks.contains(&low) {
            sc += 8;
        }
        for tok in split_ident_tokens(name) {
            if q_toks.contains(&tok) {
                sc += 4;
            } else if tok.len() >= 3 && q_toks.iter().any(|qt| qt.len() >= 3 && (tok.contains(qt.as_str()) || qt.contains(tok.as_str()))) {
                sc += 1;
            }
        }
        if sc > 0 && kind == 'C' {
            sc += 1;
        }
        sc
    };
    let mut top1_term_hits = 0usize;
    let n_nodes = kinds.len();
    for (rank_idx, p) in top_paths.iter().enumerate() {
        let mut syms: Vec<(u32, u32, char, &str)> = Vec::new();
        for i in 0..n_nodes {
            if kinds[i] != b'F' && kinds[i] != b'm' && paths[path_ids[i] as usize].as_ref() == *p {
                if let Ok(ns) = std::str::from_utf8(names[i].as_ref()) {
                    let k = kinds[i] as char;
                    let sc = sym_score(ns, k);
                    if rank_idx == 0 && sc > 0 {
                        top1_term_hits += 1;
                    }
                    syms.push((sc, lines[i], k, ns));
                }
            }
        }
        if rank_idx == 0 {
            let plow = p.to_ascii_lowercase();
            if q_toks.iter().any(|qt| qt.len() >= 3 && plow.contains(qt.as_str())) {
                top1_term_hits += 1;
            }
        }
        // Pick top-5 by relevance score (ties broken by line order), then print in line order.
        syms.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        syms.truncate(5);
        syms.sort_unstable_by_key(|x| x.1);
        if syms.is_empty() {
            out.push_str(&format!("{p}\n"));
        } else {
            let list: Vec<String> = syms.iter().map(|(_, ln, k, n)| format!("{k}:{n}@{ln}")).collect();
            out.push_str(&format!("{p} -> {}\n", list.join(", ")));
        }
    }
    // H108: emit low-conf warning when top-1 has 0 query-token overlap OR score < CASCADE_THRESH.
    if !conf {
        if !q_toks.is_empty() && top1_term_hits == 0 {
            out.push_str("-- low conf (0 term match); try zincos g\n");
        } else if top_score < cascade_thresh {
            out.push_str(&format!("-- low conf (top={top_score:.2}); try zincos g\n"));
        }
    }
}

/// Zero-IO entry point used by `RamIndex` (`zincos serve`) with all buffers resident in RAM.
#[allow(clippy::too_many_arguments)]
pub fn cmd_loc_mem(
    goal: &str,
    raw_idx: &[u8],
    inv_data: Option<&[u8]>,
    ninv_data: Option<&[u8]>,
    hist_data: Option<&str>,
    limit: usize,
    coarse: bool,
    opts: &LocOpts,
) -> Result<String, String> {
    cmd_loc_inner(goal, Path::new("<ram>"), raw_idx, inv_data, ninv_data, hist_data, limit, coarse, opts)
}

#[allow(clippy::too_many_arguments)]
fn cmd_loc_inner(
    goal: &str,
    idx_path: &Path,
    raw_idx: &[u8],
    inv_data: Option<&[u8]>,
    ninv_data: Option<&[u8]>,
    hist_data: Option<&str>,
    limit: usize,
    coarse: bool,
    opts: &LocOpts,
) -> Result<String, String> {
    let allow_tests = has_test_intent(goal);
    let is_eff_noise_path = |p: &str| {
        if allow_tests {
            Graph::is_non_test_noise(p)
        } else {
            Graph::is_noise_path(p)
        }
    };
    let body_ranked = match inv_data {
        Some(buf) => crate::intel::query_inv_bm25_bytes(buf, goal, 60),
        None => Vec::new(),
    };

    if let Some(inv_buf) = inv_data {
        if inv_buf.len() >= 6 && !inv_buf.starts_with(b"ZINV3\0") && !inv_buf.starts_with(b"ZINV2\0") {
            eprintln!("W:stale inv schema at {}.inv (run `zincos b` to rebuild)", idx_path.display());
        }
    }
    if raw_idx.len() >= 4 && !raw_idx.starts_with(b"Z2C\0") && !raw_idx.starts_with(b"Z2B\0") {
        eprintln!("W:stale idx schema at {} (run `zincos b` to rebuild)", idx_path.display());
    }
    // Fast SoA + CSR path for Z2C/Z2B binary indexes (zero per-node String/Vec allocs)
    if let Some(fg) = Graph::load_fast_loc(raw_idx) {
        let is_eff_noise_pid = |pid: usize| {
            if allow_tests {
                fg.paths.get(pid).is_some_and(|p| Graph::is_non_test_noise(p))
            } else {
                fg.path_noise[pid]
            }
        };
        let is_eff_noise_node = |i: usize| {
            if allow_tests {
                fg.kinds[i] == b'm'
                    || fg
                        .paths
                        .get(fg.path_ids[i] as usize)
                        .is_some_and(|p| Graph::is_non_test_noise(p))
            } else {
                fg.is_noise(i)
            }
        };
        if let Some(nb) = ninv_data {
            if nb.len() >= 6 && !nb.starts_with(b"NINV1\0") {
                eprintln!("W:stale ninv schema at {}.ninv (run `zincos b` to rebuild)", idx_path.display());
            }
        }
        let seeds = ninv_data
            .and_then(|buf| Graph::query_node_inv_bytes(buf, goal, fg.n_nodes()))
            .unwrap_or_else(|| bm25_fast_loc(&fg, goal));
        let has_graph_seeds = seeds.iter().any(|&x| x > 0.0);
        let exact_pids: Vec<usize> = if opts.exact {
            let exact_toks: Vec<&str> = goal
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|t| t.len() >= 2)
                .collect();
            if exact_toks.is_empty() {
                Vec::new()
            } else {
                let mut seen_pid = vec![false; fg.paths.len()];
                let mut pids = Vec::new();
                for i in 0..fg.n_nodes() {
                    if fg.kinds[i] == b'm' || fg.kinds[i] == b'F' {
                        continue;
                    }
                    if let Ok(name) = std::str::from_utf8(fg.names[i]) {
                        if exact_toks.iter().any(|t| name.eq_ignore_ascii_case(t)) {
                            let pid = fg.path_ids[i] as usize;
                            if !seen_pid[pid] {
                                seen_pid[pid] = true;
                                pids.push(pid);
                            }
                        }
                    }
                }
                pids
            }
        } else {
            Vec::new()
        };
        if !has_graph_seeds && body_ranked.is_empty() && exact_pids.is_empty() {
            return Ok("0hit\n".to_string());
        }
        let ranks = if has_graph_seeds {
            fg.ppr_forward_push(&seeds, 0.85)
        } else {
            vec![0.0f32; fg.n_nodes()]
        };
        let np = fg.paths.len();
        let mut p_ppr = vec![0.0f32; np];
        // Track top-3 BM25 scores per file directly in fixed arrays (zero Vec allocs!)
        let mut p_b1 = vec![0.0f32; np];
        let mut p_b2 = vec![0.0f32; np];
        let mut p_b3 = vec![0.0f32; np];
        for i in 0..fg.n_nodes() {
            if is_eff_noise_node(i) {
                continue;
            }
            let pid = fg.path_ids[i] as usize;
            let b = seeds[i];
            if b > 0.0 {
                if b > p_b1[pid] {
                    p_b3[pid] = p_b2[pid];
                    p_b2[pid] = p_b1[pid];
                    p_b1[pid] = b;
                } else if b > p_b2[pid] {
                    p_b3[pid] = p_b2[pid];
                    p_b2[pid] = b;
                } else if b > p_b3[pid] {
                    p_b3[pid] = b;
                }
            }
            let p = ranks[i];
            if p > p_ppr[pid] {
                p_ppr[pid] = p;
            }
        }
        let mut max_b = 1e-6f32;
        let mut max_p = 1e-6f32;
        let mut p_bm25 = vec![0.0f32; np];
        for pid in 0..np {
            if is_eff_noise_pid(pid) {
                continue;
            }
            let agg = p_b1[pid] + 0.25 * p_b2[pid] + 0.12 * p_b3[pid];
            p_bm25[pid] = agg;
            if agg > max_b { max_b = agg; }
            if p_ppr[pid] > max_p { max_p = p_ppr[pid]; }
        }
        let mut graph_ranked: Vec<(&str, f32)> = Vec::with_capacity(np);
        for pid in 0..np {
            if is_eff_noise_pid(pid) {
                continue;
            }
            let b = p_bm25[pid];
            let p = p_ppr[pid];
            let score = if b > 0.0 {
                0.85 * (b / max_b) + 0.15 * (p / max_p)
            } else {
                0.08 * (p / max_p)
            };
            graph_ranked.push((fg.paths[pid], score));
        }
        graph_ranked.sort_unstable_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(b.0)));

        let ranked: Vec<(&str, f32)> = if !body_ranked.is_empty() {
            const RRF_K: f32 = 25.0;
            // H033: Query-length adaptive fusion + code-token density
            let density = code_token_density(goal);
            let q_words = goal.split_whitespace().count();
            let (len_g, len_b) = if q_words <= 25 {
                (0.12f32, -0.08f32)
            } else if q_words >= 150 {
                (-0.08f32, 0.12f32)
            } else {
                (0.0f32, 0.0f32)
            };
            let w_graph = (0.90 + 0.30 * density + len_g).max(0.60);
            let w_body = (1.10 - 0.25 * density + len_b).max(0.60);
            let mut fused: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
            for (i, &(path, s)) in graph_ranked.iter().take(60).enumerate() {
                if s > 0.0 {
                    *fused.entry(path).or_insert(0.0) += w_graph / (RRF_K + (i as f32) + 1.0);
                }
            }
            for (i, (path, _)) in body_ranked.iter().enumerate() {
                if !is_eff_noise_path(path) {
                    *fused.entry(path.as_str()).or_insert(0.0) += w_body / (RRF_K + (i as f32) + 1.0);
                }
            }
            // H163 (LARGER, 2026): test -> production link transfer.
            // If `.inv` matches a test file (e.g. test_foo.py / bar_test.go), softly vote its prod peer.
            if !allow_tests {
                let mut prod_votes: Vec<String> = Vec::new();
                for (path, _) in body_ranked.iter().take(20) {
                    if !Graph::is_noise_path(path) {
                        continue;
                    }
                    let fname = path.rsplit('/').next().unwrap_or(path.as_str());
                    let low = fname.to_ascii_lowercase();
                    let stem = if let Some(r) = low.strip_prefix("test_") {
                        r.split('.').next().unwrap_or("")
                    } else if let Some(r) = low.strip_suffix("_test.go") {
                        r
                    } else if let Some(r) = low.strip_suffix("_test.rs") {
                        r
                    } else {
                        continue;
                    };
                    if stem.len() >= 4 && !prod_votes.iter().any(|s| s == stem) {
                        prod_votes.push(stem.to_string());
                    }
                }
                if !prod_votes.is_empty() {
                    for &p_str in &fg.paths {
                        if Graph::is_noise_path(p_str) {
                            continue;
                        }
                        let fname = p_str.rsplit('/').next().unwrap_or(p_str);
                        let pstem = fname.split('.').next().unwrap_or(fname).to_ascii_lowercase();
                        if prod_votes.iter().any(|s| s == &pstem) {
                            *fused.entry(p_str).or_insert(0.0) += 0.04;
                        }
                    }
                }
            }
            // Stage-2 score-aware fusion (clamped z-norm, alpha=0.65): preserves sharp .inv/.ninv/PPR
            // confidence peaks that pure rank-based RRF compresses, with zero extra I/O.
            {
                const ALPHA: f32 = 0.30;
                let mut inv_raw: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
                let mut inv_top1 = 0.0f32;
                let mut inv_top2 = 0.0f32;
                for (path, s) in &body_ranked {
                    if *s > 0.0 && !is_eff_noise_path(path) {
                        inv_raw.insert(path.as_str(), *s);
                        if *s > inv_top1 {
                            inv_top2 = inv_top1;
                            inv_top1 = *s;
                        } else if *s > inv_top2 {
                            inv_top2 = *s;
                        }
                    }
                }
                let mut ninv_raw: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
                let mut ppr_raw: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
                for pid in 0..np {
                    if is_eff_noise_pid(pid) { continue; }
                    let p = fg.paths[pid];
                    if fused.contains_key(p) {
                        if p_bm25[pid] > 0.0 { ninv_raw.insert(p, p_bm25[pid]); }
                        if p_ppr[pid] > 0.0 { ppr_raw.insert(p, p_ppr[pid]); }
                    }
                }

                fn norm_clamped_z<'a>(m: &crate::graph::FxHashMap<&'a str, f32>) -> crate::graph::FxHashMap<&'a str, f32> {
                    let mut out: crate::graph::FxHashMap<&'a str, f32> = crate::graph::FxHashMap::default();
                    if m.is_empty() { return out; }
                    let cnt = m.len() as f32;
                    let mean = m.values().copied().sum::<f32>() / cnt;
                    let var = m.values().map(|&v| (v - mean) * (v - mean)).sum::<f32>() / cnt;
                    let sigma = var.sqrt();
                    if sigma < 1e-9 { return out; }
                    let mut max_z = 0.0f32;
                    for (&k, &v) in m {
                        let z = ((v - mean) / (sigma + 1e-9)).max(0.0);
                        if z > max_z { max_z = z; }
                        out.insert(k, z);
                    }
                    if max_z > 0.0 {
                        for v in out.values_mut() { *v /= max_z; }
                    }
                    out
                }

                let inv_n = norm_clamped_z(&inv_raw);
                let ninv_n = norm_clamped_z(&ninv_raw);
                let ppr_n = norm_clamped_z(&ppr_raw);

                let sharp_peak = inv_top2 > 0.0 && (inv_top1 / inv_top2) >= 1.5;
                let (w_inv, w_ninv, w_ppr) = if sharp_peak {
                    (0.65f32, 0.25f32, 0.10f32)
                } else {
                    (0.50f32, 0.35f32, 0.15f32)
                };

                let max_rrf = fused.values().copied().fold(0.0f32, f32::max);
                if max_rrf > 0.0 {
                    for (&path, score) in fused.iter_mut() {
                        let rrf_norm = *score / max_rrf;
                        let s_inv = *inv_n.get(path).unwrap_or(&0.0);
                        let s_ninv = *ninv_n.get(path).unwrap_or(&0.0);
                        let s_ppr = *ppr_n.get(path).unwrap_or(&0.0);
                        let chan = w_inv * s_inv + w_ninv * s_ninv + w_ppr * s_ppr;
                        *score = ALPHA * rrf_norm + (1.0 - ALPHA) * chan;
                    }
                }
            }
            // Traceback frames applied POST Stage-2 z-norm so innermost repo frame beats god-files.
            let tb_frames = extract_traceback_frames(goal);
            if !tb_frames.is_empty() {
                for &p_str in &fg.paths {
                    if is_eff_noise_path(p_str) { continue; }
                    let low = p_str.to_lowercase();
                    for (fp, w) in &tb_frames {
                        if fp.ends_with(low.as_str()) || low.ends_with(fp.as_str()) {
                            *fused.entry(p_str).or_insert(0.0) += *w;
                            break;
                        }
                    }
                }
            }
            let hints = literal_hints(goal);
            if !hints.is_empty() {
                for (path, score) in fused.iter_mut() {
                    let low = path.to_lowercase();
                    let (parent, fname) = low.rsplit_once('/').unwrap_or(("", low.as_str()));
                    let stem = fname.split('.').next().unwrap_or(fname);
                    let eff_stem = if stem == "__init__" || stem == "index" || stem == "mod" {
                        parent.rsplit('/').next().unwrap_or(parent)
                    } else {
                        stem
                    };
                    let exact = hints.iter().any(|h| {
                        (h.contains('/') && low.ends_with(h.as_str()))
                            || (h.contains('.') && fname == h.as_str())
                            || (eff_stem.len() >= 5 && eff_stem == h.as_str())
                    });
                    if exact {
                        *score += 0.18;
                    } else if eff_stem.len() >= 5 && eff_stem.is_ascii() {
                        // H171 (Luxical-style): lightweight char 4-gram Jaccard vs basename for typos/stems
                        let sb = eff_stem.as_bytes();
                        let s_n = sb.len() - 3;
                        let hit4 = hints.iter().any(|h| {
                            if h.len() < 6 || !h.is_ascii() || h.contains('/') || h.contains('.') {
                                return false;
                            }
                            let hb = h.as_bytes();
                            let h_n = hb.len() - 3;
                            let mut inter = 0usize;
                            for i in 0..s_n {
                                let g = &sb[i..i + 4];
                                if hb.windows(4).any(|w| w == g) {
                                    inter += 1;
                                }
                            }
                            let union = s_n + h_n - inter.min(s_n.min(h_n));
                            union > 0 && (inter as f32 / union as f32) >= 0.45
                        });
                        if hit4 {
                            *score += 0.04;
                        } else if eff_stem.len() >= 5 && eff_stem.is_ascii() {
                            let sub_hit = hints.iter().any(|h| {
                                h.len() >= 6
                                    && !h.contains('/')
                                    && !h.contains('.')
                                    && (eff_stem.contains(h.as_str()) || h.contains(eff_stem))
                            });
                            if sub_hit {
                                *score += 0.04;
                            }
                        }
                    }
                }
            }
            // H011/H012: adjacent bigram / phrase boost over paths & FastLocGraph symbol names (0 extra I/O)
            {
                let seq: Vec<String> = split_ident_tokens(goal)
                    .into_iter()
                    .filter(|t| t.len() >= 3 && !crate::dsl::is_q_stop(t.as_str()))
                    .take(40)
                    .collect();
                if seq.len() >= 2 {
                    let mut pairs: Vec<String> = Vec::new();
                    for w in seq.windows(2) {
                        if w[0] != w[1] {
                            let p = format!("{}_{}", w[0], w[1]);
                            if !pairs.contains(&p) {
                                pairs.push(p);
                            }
                            if pairs.len() >= 18 {
                                break;
                            }
                        }
                    }
                    if !pairs.is_empty() {
                        // Zero-alloc fast bigram check: precompute active pid mask (~60 hits) and reuse byte buffer.
                        let mut active = vec![false; np];
                        for (pid, &path) in fg.paths.iter().enumerate() {
                            if !is_eff_noise_pid(pid) && fused.contains_key(path) {
                                active[pid] = true;
                            }
                        }
                        let pair_bytes: Vec<&[u8]> = pairs.iter().map(|s| s.as_bytes()).collect();
                        let mut matched = vec![false; np];
                        let mut low_buf: Vec<u8> = Vec::with_capacity(128);
                        for (pid, &path) in fg.paths.iter().enumerate() {
                            if !active[pid] {
                                continue;
                            }
                            low_buf.clear();
                            low_buf.extend(path.bytes().map(|b| b.to_ascii_lowercase()));
                            if pair_bytes.iter().any(|p| low_buf.windows(p.len()).any(|w| w == *p)) {
                                matched[pid] = true;
                            }
                        }
                        for ni in 0..fg.n_nodes() {
                            let pid = fg.path_ids[ni] as usize;
                            if !active[pid] || matched[pid] {
                                continue;
                            }
                            let nb = fg.names[ni];
                            if nb.len() < 7 {
                                continue;
                            }
                            low_buf.clear();
                            low_buf.extend(nb.iter().map(|b| b.to_ascii_lowercase()));
                            if pair_bytes.iter().any(|p| low_buf.windows(p.len()).any(|w| w == *p)) {
                                matched[pid] = true;
                            }
                        }
                        for (pid, &m) in matched.iter().enumerate() {
                            if m {
                                if let Some(sc) = fused.get_mut(fg.paths[pid]) {
                                    *sc += 0.05;
                                }
                            }
                        }
                    }
                }
            }
            // DQP consensus boost: files ranked top-5 by the compact head probe
            // (24 word tokens) in .inv/.ninv get a small boost — restores the
            // sharp top-1 of curated short queries on top of full-text recall.
            {
                const PROBE_W: f32 = 0.15;
                const PROBE_TOP: usize = 5;
                let probe = head_probe(goal);
                if !probe.is_empty() {
                    let mut probe_paths: Vec<&str> = Vec::with_capacity(2 * PROBE_TOP);
                    let body_probe = match inv_data.as_deref() {
                        Some(buf) => crate::intel::query_inv_bm25_bytes(buf, &probe, PROBE_TOP),
                        None => Vec::new(),
                    };
                    for (p, _) in body_probe.iter() {
                        if !is_eff_noise_path(p) && !probe_paths.contains(&p.as_str()) {
                            probe_paths.push(p.as_str());
                        }
                    }
                    let seeds_p = ninv_data
                        .as_deref()
                        .and_then(|buf| Graph::query_node_inv_bytes(buf, &probe, fg.n_nodes()))
                        .unwrap_or_else(|| bm25_fast_loc(&fg, &probe));
                    if seeds_p.iter().any(|&x| x > 0.0) {
                        let mut idxs: Vec<usize> = (0..fg.n_nodes()).filter(|&i| seeds_p[i] > 0.0 && !is_eff_noise_node(i)).collect();
                        idxs.sort_unstable_by(|&a, &b| {
                            seeds_p[b].partial_cmp(&seeds_p[a]).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.cmp(&b))
                        });
                        for &ni in idxs.iter() {
                            if seeds_p[ni] <= 0.0 || is_eff_noise_node(ni) {
                                continue;
                            }
                            let p = fg.paths[fg.path_ids[ni] as usize];
                            if !is_eff_noise_path(p) && !probe_paths.contains(&p) {
                                probe_paths.push(p);
                            }
                            if probe_paths.len() >= 2 * PROBE_TOP {
                                break;
                            }
                        }
                    }
                    for (path, score) in fused.iter_mut() {
                        if probe_paths.contains(&path) {
                            *score += PROBE_W;
                        }
                    }
                }
                // H027: Title-anchored probe (first non-empty line, max 200 bytes) adds +0.04 consensus
                // when distinct from head_probe on multi-line issues/PRs.
                if let Some(title) = goal.lines().map(str::trim).find(|l| l.len() >= 12) {
                    let t_slice: String = title.chars().take(200).collect();
                    if t_slice.len() + 20 < goal.len() {
                        if let Some(buf) = inv_data.as_deref() {
                            let title_hits = crate::intel::query_inv_bm25_bytes(buf, &t_slice, 5);
                            for (tp, _) in title_hits {
                                if !is_eff_noise_path(&tp) {
                                    if let Some(sc) = fused.get_mut(tp.as_str()) {
                                        *sc += 0.06;
                                    }
                                }
                            }
                        }
                    }
                }
                // H168 (BoatSE): Entity-only probe — code identifiers/flags/backticks separated from prose (+0.05).
                if let Some(buf) = inv_data.as_deref() {
                    let mut ent: Vec<&str> = Vec::new();
                    for raw in goal.split(|c: char| c.is_whitespace() || "`'\"(),;:[]{}<>".contains(c)) {
                        let tok = raw.trim_matches(|c: char| c == '.' || c == '#');
                        if tok.len() < 4 || tok.len() > 64 { continue; }
                        let has_upper_mid = tok.bytes().skip(1).any(|b| b.is_ascii_uppercase());
                        if tok.contains('_') || tok.starts_with("--") || has_upper_mid || tok.contains('.') {
                            if !ent.contains(&tok) {
                                ent.push(tok);
                                if ent.len() >= 24 { break; }
                            }
                        }
                    }
                    if ent.len() >= 2 {
                        let ent_q = ent.join(" ");
                        for (ep, _) in crate::intel::query_inv_bm25_bytes(buf, &ent_q, 5) {
                            if !is_eff_noise_path(&ep) {
                                if let Some(sc) = fused.get_mut(ep.as_str()) {
                                    *sc += 0.08;
                                }
                            }
                        }
                    }
                    // H167 (IQLoc) + H172: reuse single tokenized goal map for top-10 IDF query reduction.
                    if goal.split_whitespace().count() >= 40 {
                        let q_map = crate::intel::weighted_query_tokens_pub(goal);
                        let top_idf = crate::intel::query_top_idf_terms_map(buf, &q_map, 10);
                        if top_idf.len() >= 3 {
                            let idf_q = top_idf.join(" ");
                            for (ip, _) in crate::intel::query_inv_bm25_bytes(buf, &idf_q, 5) {
                                if !is_eff_noise_path(&ip) {
                                    if let Some(sc) = fused.get_mut(ip.as_str()) {
                                        *sc += 0.04;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            for &pid in &exact_pids {
                *fused.entry(fg.paths[pid]).or_insert(0.0) += 2.0;
            }
            let mut v: Vec<(&str, f32)> = fused.into_iter().collect();
            v.sort_unstable_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(b.0)));
            // H073+H076+H084: subtle co-change & commit-message boost from cached `idx.hist`.
            if let Some(hraw) = hist_data {
                let top_seeds: Vec<&str> = v.iter().take(3).map(|(p, _)| *p).collect();
                let hboost = crate::intel::query_hist_boost_str(hraw, goal, &top_seeds);
                if !hboost.is_empty() {
                    let hmap: crate::graph::FxHashMap<&str, f32> =
                        hboost.iter().map(|(k, w)| (k.as_str(), *w)).collect();
                    for (path, score) in v.iter_mut() {
                        if let Some(&add) = hmap.get(*path) {
                            *score += add;
                        }
                    }
                    v.sort_unstable_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(b.0)));
                }
            }
            // Stage-3 soft 1-hop CSR boost with H162 LARGER active-set confidence gating:
            // only expand neighborhood when top anchor confidence is strong (>= 0.70).
            const HOP_W: f32 = 0.05;
            if v.len() > 5 && v[0].1 >= 0.70 {
                let mut pid_of: crate::graph::FxHashMap<&str, usize> = crate::graph::FxHashMap::default();
                for (pid, &p) in fg.paths.iter().enumerate() {
                    pid_of.insert(p, pid);
                }
                let mut top3_pid = vec![false; np];
                for &(p, _) in v.iter().take(3) {
                    if let Some(&pid) = pid_of.get(p) {
                        top3_pid[pid] = true;
                    }
                }
                let mut nbr_of_top3 = vec![0u8; np];
                for &(p, _) in v.iter().take(3) {
                    if let Some(&tpid) = pid_of.get(p) {
                        let mut seen_dst = vec![false; np];
                        for u in 0..fg.n_nodes() {
                            if fg.path_ids[u] as usize != tpid { continue; }
                            let os = fg.out_off[u] as usize;
                            let oe = fg.out_off[u + 1] as usize;
                            for &dst in &fg.out_dst[os..oe] {
                                let dp = fg.path_ids[dst as usize] as usize;
                                if !top3_pid[dp] && !seen_dst[dp] {
                                    seen_dst[dp] = true;
                                    nbr_of_top3[dp] = nbr_of_top3[dp].saturating_add(1);
                                }
                            }
                            let is = fg.in_off[u] as usize;
                            let ie = fg.in_off[u + 1] as usize;
                            for &src in &fg.in_dst[is..ie] {
                                let sp = fg.path_ids[src as usize] as usize;
                                if !top3_pid[sp] && !seen_dst[sp] {
                                    seen_dst[sp] = true;
                                    nbr_of_top3[sp] = nbr_of_top3[sp].saturating_add(1);
                                }
                            }
                        }
                    }
                }
                let top3_ref = v[0].1;
                let mut inv_has: crate::graph::FxHashMap<&str, bool> = crate::graph::FxHashMap::default();
                for (p, s) in &body_ranked {
                    if *s > 0.0 { inv_has.insert(p.as_str(), true); }
                }
                let mut changed = false;
                for (p, sc) in v.iter_mut().skip(5).take(25) {
                    if let Some(&pid) = pid_of.get(*p) {
                        let has_lex = p_bm25[pid] > 0.0 || *inv_has.get(*p).unwrap_or(&false);
                        // H034: co-import/co-neighbor consensus (>=2 of top-3 link to this candidate).
                        if nbr_of_top3[pid] >= 2 {
                            *sc += 0.03 * top3_ref;
                            changed = true;
                        }
                        if has_lex && nbr_of_top3[pid] >= 1 {
                            *sc += HOP_W * top3_ref;
                            changed = true;
                        }
                    }
                }
                if changed {
                    v.sort_unstable_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(b.0)));
                }
            }
            v
        } else if !exact_pids.is_empty() {
            let mut gmap: crate::graph::FxHashMap<&str, f32> = graph_ranked.into_iter().collect();
            for &pid in &exact_pids {
                *gmap.entry(fg.paths[pid]).or_insert(0.0) += 2.0;
            }
            let mut v: Vec<(&str, f32)> = gmap.into_iter().collect();
            v.sort_unstable_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(b.0)));
            v
        } else {
            graph_ranked
        };
        let Some(&(_, top_score)) = ranked.first() else {
            return Ok("0hit\n".to_string());
        };
        // Cascade confidence — intrinsic signals from the final score
        // distribution (no gold knowledge): top score, peak ratio (top1/top2),
        // top-1 share of top-5 mass, and near-peak crowd count (within 80%).
        let second_score = ranked.get(1).map(|&(_, s)| s).unwrap_or(0.0);
        let peak_ratio = if ranked.len() >= 2 {
            top_score / (second_score + 1e-9)
        } else {
            999.0
        };
        let top5_mass: f32 = ranked.iter().take(5).map(|&(_, s)| s).sum();
        let share = top_score / (top5_mass + 1e-9);
        let near = ranked.iter().take(20).filter(|&&(_, s)| s >= top_score * 0.8).count();
        let cascade_thresh = opts.casc_thresh.unwrap_or(0.96);
        let cascaded = opts.cascade.is_some() && top_score < cascade_thresh;
        let eff_limit = if cascaded { opts.cascade.unwrap() } else { limit };
        let cap = opts.cascade.map_or(20, |k2| k2.max(20)).min(200);
        let conf_line = if opts.conf {
            format!("zconf={top_score:.4}:{peak_ratio:.4}:{share:.4}:{near}\n")
        } else {
            String::new()
        };
        let mut seen_set: HashSet<String> = HashSet::new();
        if let Some(ref sp) = opts.seen_path {
            if let Ok(raw) = fs::read_to_string(sp) {
                for l in raw.lines() {
                    let t = l.trim();
                    if !t.is_empty() {
                        seen_set.insert(t.to_string());
                    }
                }
            }
        }
        let cutoff = top_score * if opts.exact { 0.05 } else { 0.15 };
        let top_paths: Vec<&str> = ranked
            .into_iter()
            .filter(|(p, _)| !seen_set.contains(*p))
            .take(eff_limit.clamp(1, cap))
            .take_while(|&(_, s)| s >= cutoff)
            .map(|(p, _)| p)
            .collect();
        if let Some(ref sp) = opts.seen_path {
            for p in &top_paths {
                seen_set.insert((*p).to_string());
            }
            let mut all: Vec<String> = seen_set.into_iter().collect();
            all.sort();
            let _ = fs::write(sp, all.join("\n"));
        }
        let mut out = String::new();
        out.push_str(&conf_line);
        if coarse {
            for p in top_paths {
                out.push_str(p);
                out.push('\n');
            }
        } else {
            append_fine_loc(
                &mut out,
                goal,
                &top_paths,
                top_score,
                opts.conf,
                cascade_thresh,
                &fg.paths,
                &fg.kinds,
                &fg.path_ids,
                &fg.lines,
                &fg.names,
            );
        }
        return Ok(out);
    }

    // Legacy Z2 text format fallback
    let g = Graph::load(idx_path).map_err(|e| format!("load:{e}"))?;
    let seeds = bm25_scores(&g, goal);
    let has_graph_seeds = seeds.iter().any(|&x| x > 0.0);
    if !has_graph_seeds && body_ranked.is_empty() {
        return Ok("0hit\n".to_string());
    }
    let ranks = if has_graph_seeds {
        g.pagerank_seeded(16, 0.85, Some(&seeds))
    } else {
        vec![0.0f32; g.nodes.len()]
    };
    let mut file_b_scores: crate::graph::FxHashMap<&str, Vec<f32>> = crate::graph::FxHashMap::default();
    let mut file_ppr: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
    let mut file_syms: BTreeMap<&str, Vec<(u32, char, &str)>> = BTreeMap::new();
    for node in &g.nodes {
        let node_noise = if allow_tests {
            node.kind == Kind::Heading || Graph::is_non_test_noise(&node.path)
        } else {
            g.is_noise_node(node.id)
        };
        if node_noise {
            continue;
        }
        let p_str = node.path.as_str();
        let b = seeds[node.id as usize];
        if b > 0.0 {
            file_b_scores.entry(p_str).or_default().push(b);
        }
        let p = ranks[node.id as usize];
        if let Some(ep) = file_ppr.get_mut(p_str) {
            if p > *ep {
                *ep = p;
            }
        } else {
            file_ppr.insert(p_str, p);
        }
        if !coarse && node.kind != Kind::File {
            file_syms
                .entry(p_str)
                .or_default()
                .push((node.line, node.kind.as_char(), node.name.as_str()));
        }
    }
    // Bounded per-file BM25 aggregation: max hit + damped top-2 extras.
    let mut file_bm25: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
    for (path, mut bs) in file_b_scores {
        bs.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        let mut agg = bs[0];
        if let Some(&b2) = bs.get(1) {
            agg += 0.25 * b2;
        }
        if let Some(&b3) = bs.get(2) {
            agg += 0.12 * b3;
        }
        file_bm25.insert(path, agg);
    }
    // Graph+symbol ranking (legacy hybrid score)
    let max_b = file_bm25.values().copied().fold(0.0f32, f32::max).max(1e-6);
    let max_p = file_ppr.values().copied().fold(0.0f32, f32::max).max(1e-6);
    let mut graph_ranked: Vec<(&str, f32)> = file_ppr
        .into_iter()
        .map(|(path, p)| {
            let b = *file_bm25.get(path).unwrap_or(&0.0);
            let score = if b > 0.0 {
                0.85 * (b / max_b) + 0.15 * (p / max_p)
            } else {
                0.08 * (p / max_p)
            };
            (path, score)
        })
        .collect();
    graph_ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    // Reciprocal Rank Fusion (Cormack et al., 2009) when `{idx}.inv` is available
    let ranked: Vec<(&str, f32)> = if !body_ranked.is_empty() {
        const RRF_K: f32 = 40.0;
        let mut fused: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
        for (i, &(path, s)) in graph_ranked.iter().take(60).enumerate() {
            if s > 0.0 {
                *fused.entry(path).or_insert(0.0) += 1.0 / (RRF_K + (i as f32) + 1.0);
            }
        }
        for (i, (path, _)) in body_ranked.iter().enumerate() {
            if !is_eff_noise_path(path) {
                *fused.entry(path.as_str()).or_insert(0.0) += 1.05 / (RRF_K + (i as f32) + 1.0);
            }
        }
        // Mild literal path/stem boost (BugLocator-style) for files explicitly named in goal
        let hints = literal_hints(goal);
        if !hints.is_empty() {
            for (path, score) in fused.iter_mut() {
                let low = path.to_lowercase();
                let fname = low.rsplit('/').next().unwrap_or(low.as_str());
                let stem = fname.split('.').next().unwrap_or(fname);
                let exact = hints.iter().any(|h| {
                    (h.contains('/') && low.ends_with(h.as_str()))
                        || (h.contains('.') && fname == h.as_str())
                        || (stem.len() >= 5 && stem != "__init__" && stem != "index" && stem == h.as_str())
                });
                if exact {
                    *score += 0.012;
                }
            }
        }
        let mut v: Vec<(&str, f32)> = fused.into_iter().collect();
        v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        v
    } else {
        graph_ranked
    };
    let Some(&(_, top_score)) = ranked.first() else {
        return Ok("0hit\n".to_string());
    };
    let cutoff = top_score * if opts.exact { 0.05 } else { 0.15 };
    let mut out = String::new();
    for (path, score) in ranked.into_iter().take(limit.clamp(1, 20)) {
        if score < cutoff && !out.is_empty() {
            break;
        }
        if coarse {
            out.push_str(&format!("{path}\n"));
        } else if let Some(syms) = file_syms.get_mut(path) {
            syms.sort_by_key(|x| x.0);
            let list: Vec<String> = syms
                .iter()
                .take(5)
                .map(|(ln, k, n)| format!("{k}:{n}@{ln}"))
                .collect();
            out.push_str(&format!("{path} -> {}\n", list.join(", ")));
        } else {
            out.push_str(&format!("{path}\n"));
        }
    }
    Ok(out)
}

fn impact_repo_root(idx_path: &Path) -> Option<std::path::PathBuf> {
    let p1 = idx_path.parent()?;
    let p2 = if p1.file_name().and_then(|s| s.to_str()) == Some("zincos") {
        let g = p1.parent()?;
        if g.file_name().and_then(|s| s.to_str()) == Some(".git") {
            g
        } else {
            return None;
        }
    } else if p1.file_name().and_then(|s| s.to_str()) == Some(".zincos") {
        p1
    } else {
        return None;
    };
    let root = p2.parent().map(|p| {
        if p.as_os_str().is_empty() {
            std::path::PathBuf::from(".")
        } else {
            p.to_path_buf()
        }
    })?;
    root.is_dir().then_some(root)
}

/// `zincos impact [-i idx] [--topo] [git-diff-args...]` — change-impact + UNTESTED + optional topo order.
pub fn cmd_impact(idx_path: &Path, git_args: &[String], topo: bool) -> Result<String, String> {
    let idx_bytes = fs::read(idx_path).map_err(|e| format!("load:{e}"))?;
    let hist_raw = fs::read_to_string(format!("{}.hist", idx_path.display())).ok();
    let arg_refs: Vec<&str> = git_args.iter().map(String::as_str).collect();
    cmd_impact_from_bytes(idx_path, &idx_bytes, hist_raw.as_deref(), &arg_refs, topo)
}

/// Zero-IO variant of `cmd_impact` operating on already-loaded index and history buffers.
pub fn cmd_impact_from_bytes(
    idx_path: &Path,
    idx_bytes: &[u8],
    hist_str: Option<&str>,
    git_args: &[&str],
    topo: bool,
) -> Result<String, String> {
    let g = Graph::load_from_bytes(idx_bytes).map_err(|e| format!("load:{e}"))?;
    let mut cmd = Command::new("git");
    if let Some(root) = impact_repo_root(idx_path) {
        cmd.current_dir(root);
    }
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
    let mut untested: BTreeSet<String> = BTreeSet::new();
    let mut depth_map: BTreeMap<String, usize> = BTreeMap::new();
    let mut matched = 0usize;

    for node in &g.nodes {
        if node.kind == crate::graph::Kind::File && changed_set.contains(node.path.as_str()) {
            matched += 1;
            let (ids, _) = g.bfs(node.id, 2, false, 40);
            let mut has_test = false;
            for (pos, cid) in ids.iter().enumerate() {
                let cn = &g.nodes[*cid as usize];
                if changed_set.contains(cn.path.as_str()) {
                    continue;
                }
                let low = cn.path.to_lowercase();
                if low.contains(".test.") || low.contains(".spec.") || low.contains("test_") {
                    tests.insert(cn.path.clone());
                    has_test = true;
                } else if !g.is_noise_node(*cid) {
                    callers.insert(cn.path.clone());
                    let entry = depth_map.entry(cn.path.clone()).or_insert(pos);
                    if pos < *entry {
                        *entry = pos;
                    }
                }
            }
            if !has_test && !g.is_noise_node(node.id) {
                untested.insert(node.path.clone());
            }
        }
    }

    let mut out = format!("CHG:{} MATCH:{matched}\n", changed.len());
    if !callers.is_empty() {
        let mut list: Vec<String> = callers.iter().cloned().collect();
        if topo {
            list.sort_by_key(|p| (*depth_map.get(p).unwrap_or(&99), p.clone()));
        }
        list.truncate(20);
        let label = if topo { "IMP[topo]" } else { "IMP" };
        out.push_str(&format!("{label}:{}\n", list.join(" ")));
    }
    if !tests.is_empty() {
        let list: Vec<&str> = tests.iter().take(15).map(String::as_str).collect();
        out.push_str(&format!("TST:{}\n", list.join(" ")));
        let py_tests: Vec<&str> = list.iter().copied().filter(|p| p.ends_with(".py")).collect();
        let js_tests: Vec<&str> = list
            .iter()
            .copied()
            .filter(|p| p.ends_with(".ts") || p.ends_with(".tsx") || p.ends_with(".js") || p.ends_with(".jsx"))
            .collect();
        if !py_tests.is_empty() {
            out.push_str(&format!("RUN:pytest {}\n", py_tests.join(" ")));
        }
        if !js_tests.is_empty() {
            out.push_str(&format!("RUN:pnpm test -- {}\n", js_tests.join(" ")));
        }
    }
    if !untested.is_empty() {
        let list: Vec<&str> = untested.iter().take(12).map(String::as_str).collect();
        out.push_str(&format!("UNTESTED:{}\n", list.join(" ")));
    }
    // H086: append historical co-change peers from `idx.hist` not already in `changed`/`callers`.
    if let Some(hraw) = hist_str {
        if !hraw.is_empty() {
            let seed_refs: Vec<&str> = changed.iter().map(String::as_str).collect();
            let mut co_peers = crate::intel::query_hist_boost_str(hraw, "", &seed_refs);
            co_peers.retain(|(p, _)| !changed_set.contains(p.as_str()) && !callers.contains(p));
            co_peers.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then_with(|| a.0.cmp(&b.0)));
            if !co_peers.is_empty() {
                let list: Vec<&str> = co_peers.iter().take(10).map(|(p, _)| p.as_str()).collect();
                out.push_str(&format!("CO:{}\n", list.join(" ")));
            }
        }
    }
    if out.lines().count() == 1 {
        out.push_str("IMP:0\n");
    }
    Ok(out)
}


pub use crate::grep::{
    cmd_diff, cmd_find_in_repo_opts, cmd_grep_in_repo, resolve_search_repo_root, GrepOpts,
};
#[cfg(test)]
pub use crate::grep::{cmd_find, cmd_find_in_repo, cmd_grep, cmd_grep_opts};
use crate::grep::{collect_code_files, MAX_GREP_FILES};

fn rebuild_idx_if_git(idx_path: &Path, repo_root: &Path) -> bool {
    if !repo_root.join(".git").exists() {
        return false;
    }
    if let Some(parent) = idx_path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let inv = std::path::PathBuf::from(format!("{}.inv", idx_path.display()));
    let g = crate::scan::scan_dir_with_inv(repo_root, Some(&inv));
    if g.save(idx_path).is_err() {
        return false;
    }
    let hist = std::path::PathBuf::from(format!("{}.hist", idx_path.display()));
    crate::intel::build_hist_index(repo_root, &hist);
    if crate::serve::write_bundle(idx_path).is_err() {
        let _ = fs::remove_file(crate::serve::bundle_path_for(idx_path));
    }
    true
}

/// One-shot agent briefing: combines `loc` + compact signatures + surgical lean slice
/// of the top-ranked symbol within a hard token budget (`budget_tokens * 4` bytes).
/// Cuts 2-4 LLM round-trips compared to calling `loc` -> `sig` -> `read_file` separately.
pub fn cmd_brief(
    goal: &str,
    idx_path: &Path,
    repo_root: &Path,
    limit: usize,
    budget_tokens: usize,
) -> Result<String, String> {
    let mut loc_out = cmd_loc(goal, idx_path, limit.max(1), false, &LocOpts::default())?;
    if (loc_out.trim() == "0hit" || loc_out.contains("-- low conf"))
        && rebuild_idx_if_git(idx_path, repo_root)
    {
        if let Ok(re_out) = cmd_loc(goal, idx_path, limit.max(1), false, &LocOpts::default()) {
            loc_out = re_out;
        }
    }
    cmd_brief_from_loc(goal, &loc_out, repo_root, budget_tokens)
}

pub fn cmd_brief_from_loc(
    goal: &str,
    loc_out: &str,
    repo_root: &Path,
    budget_tokens: usize,
) -> Result<String, String> {
    cmd_brief_from_loc_opts(goal, loc_out, repo_root, budget_tokens, false)
}

fn truncate_at_line_boundary(s: &str, cap: usize) -> &str {
    if s.len() <= cap {
        return s;
    }
    let safe = floor_char_boundary(s, cap);
    let prefix = &s[..safe];
    match prefix.rfind('\n') {
        Some(nl) if nl > 0 => &s[..nl],
        _ => prefix,
    }
}

fn reorder_sig_by_targets(sig: &str, target_lines: &[usize]) -> String {
    if target_lines.is_empty() {
        return sig.to_string();
    }
    let mut lines = sig.lines();
    let header = match lines.next() {
        Some(h) => h,
        None => return String::new(),
    };
    let mut prioritized = Vec::new();
    let mut rest = Vec::new();
    for line in lines {
        let ln = line
            .strip_prefix('L')
            .and_then(|s| s.split(':').next())
            .and_then(|n| n.parse::<usize>().ok());
        if ln.map_or(false, |n| target_lines.contains(&n)) {
            prioritized.push(line);
        } else {
            rest.push(line);
        }
    }
    let mut out = String::with_capacity(sig.len() + 32);
    out.push_str(header);
    out.push('\n');
    for line in prioritized {
        out.push_str(line);
        out.push('\n');
    }
    if !rest.is_empty() {
        for line in rest {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// Pick the highest-relevance `kind:sym@line` entry from a `LOC` symbol list for `goal`,
/// avoiding line-order bias toward unrelated top-of-file declarations.
fn pick_best_brief_sym<'a>(syms_s: &'a str, goal: &str) -> Option<(&'a str, usize)> {
    let mut goal_toks: Vec<String> = split_ident_tokens(goal)
        .into_iter()
        .filter(|t| t.len() >= 2)
        .collect();
    goal_toks.sort();
    goal_toks.dedup();

    let mut best: Option<(&'a str, usize, i32)> = None;
    for raw in syms_s.split(',') {
        let entry = raw.trim();
        let Some((sym_part, ln_s)) = entry.rsplit_once('@') else {
            continue;
        };
        let Ok(ln) = ln_s.trim().parse::<usize>() else {
            continue;
        };
        let (kind_prefix, label) = match sym_part.rsplit_once(':') {
            Some((k, l)) => (k.trim(), l.trim()),
            None => ("", sym_part.trim()),
        };
        let label_low = label.to_ascii_lowercase();
        let sym_toks = split_ident_tokens(label);
        let mut score: i32 = 0;
        for gt in &goal_toks {
            if label_low == *gt {
                score += 12;
            } else if sym_toks.iter().any(|st| st == gt) {
                score += 4;
            } else if gt.len() >= 4
                && (label_low.contains(gt.as_str())
                    || sym_toks.iter().any(|st| st.len() >= 4 && gt.contains(st.as_str())))
            {
                score += 2;
            }
        }
        // Mild tie-breaker favoring functions over type/struct headers when relevance ties.
        if score > 0 && kind_prefix == "f" {
            score += 1;
        }
        if best.map_or(true, |(_, _, bs)| score > bs) {
            best = Some((label, ln, score));
        }
    }
    best.map(|(l, ln, _)| (l, ln))
}

pub fn cmd_brief_from_loc_opts(
    goal: &str,
    loc_out: &str,
    repo_root: &Path,
    budget_tokens: usize,
    concise: bool,
) -> Result<String, String> {
    let max_bytes = budget_tokens.clamp(200, 1_000_000).saturating_mul(4);
    let mut out = String::from("LOC:\n");
    if concise {
        for line in loc_out.lines().filter(|l| !l.trim().is_empty()).take(2) {
            out.push_str(line);
            out.push('\n');
        }
    } else {
        out.push_str(loc_out);
        if !loc_out.ends_with('\n') {
            out.push('\n');
        }
    }
    if loc_out.trim() == "0hit" || loc_out.contains("-- low conf (0 term match)") {
        return Ok(out);
    }

    // Parse first ranked `file -> sym1@line, ...` entry
    let first_line = loc_out.lines().find(|l| l.contains(" -> "));
    if let Some(line) = first_line {
        let (file_s, syms_s) = line.split_once(" -> ").unwrap();
        let file_p = repo_root.join(file_s.trim());
        let picked = pick_best_brief_sym(syms_s, goal);
        let mut target_lines: Vec<usize> = syms_s
            .split(',')
            .filter_map(|s| s.trim().rsplit_once('@').and_then(|(_, ln)| ln.trim().parse::<usize>().ok()))
            .collect();
        if let Some((_, best_ln)) = picked {
            if let Some(pos) = target_lines.iter().position(|&ln| ln == best_ln) {
                target_lines.remove(pos);
                target_lines.insert(0, best_ln);
            }
        }
        if file_p.is_file() && out.len() < max_bytes {
            let mut slice_emitted = false;
            // 1. Surgical lean slice around the highest-relevance symbol for `goal`
            if let Some((label, ln)) = picked {
                if let Ok(slice) = extract_from_line(&file_p, ln, label, true, None, Some(goal)) {
                    let header = format!("\nSLICE ({file_s}:{ln}):\n");
                    let trunc = "\n...[truncated]\n";
                    let rem = max_bytes.saturating_sub(out.len() + header.len());
                    let cap = if concise {
                        rem.min(600usize.saturating_sub(header.len()))
                    } else {
                        rem
                    };
                    if cap > 80 {
                        out.push_str(&header);
                        if slice.len() <= cap {
                            out.push_str(&slice);
                        } else {
                            let body_cap = cap.saturating_sub(trunc.len());
                            let cut = truncate_at_line_boundary(&slice, body_cap);
                            out.push_str(cut);
                            out.push_str(trunc);
                        }
                        slice_emitted = true;
                    }
                }
            }
            // 2. Compact signatures prioritized by LOC target lines if budget remains
            if (!concise || !slice_emitted) && out.len() + 120 < max_bytes {
                if let Ok(raw_sig) = cmd_sig_opts(&file_p, true) {
                    let sig = reorder_sig_by_targets(&raw_sig, &target_lines);
                    let header = format!("\nSIG ({file_s}):\n");
                    let trunc = "\n...[truncated]\n";
                    let rem = max_bytes.saturating_sub(out.len() + header.len());
                    if rem > 80 && !sig.is_empty() {
                        out.push_str(&header);
                        if sig.len() <= rem {
                            out.push_str(&sig);
                        } else {
                            let body_cap = rem.saturating_sub(trunc.len());
                            let cut = truncate_at_line_boundary(&sig, body_cap);
                            out.push_str(cut);
                            out.push_str(trunc);
                        }
                    }
                }
            }
        }
    }
    Ok(out)
}

fn floor_char_boundary(s: &str, max_len: usize) -> usize {
    if max_len >= s.len() {
        return s.len();
    }
    let mut i = max_len;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn traceback_extracts_go_and_rust_frames() {
        let tb = "goroutine 1 [running]:\n\
                  pkg/server/handler.go:42 +0x1a\n\
                  /usr/local/go/src/runtime/panic.go:100\n\
                  thread 'main' panicked at ./src/engine/vm.rs:88:13:\n";
        let frames = extract_traceback_frames(tb);
        let paths: Vec<&str> = frames.iter().map(|(p, _)| p.as_str()).collect();
        assert!(paths.contains(&"pkg/server/handler.go"));
        assert!(paths.contains(&"src/engine/vm.rs"));
        assert!(!paths.iter().any(|p| p.contains("/go/src/")));
    }

    #[test]
    fn find_sig_impl_case_sensitive_and_large_note() {
        let tmp = std::env::temp_dir().join("zincos_gaps_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/player.rs"), "pub struct Player;\nimpl Player {\n    pub fn play(&self) {}\n}\n").unwrap();
        // cmd_find
        let f = cmd_find("player|missing", &tmp).unwrap();
        assert_eq!(f.hits, 1);
        assert!(f.out.contains("src/player.rs"));
        assert_eq!(cmd_find("zzz_nope", &tmp).unwrap().hits, 0);
        // cmd_sig impl grouping
        let s = cmd_sig(&tmp.join("src/player.rs")).unwrap();
        assert!(s.contains("impl Player") && s.contains("Player:: pub fn play"));
        // -s case-sensitive
        let g_ci = cmd_grep_opts("player", &tmp, &GrepOpts::default()).unwrap();
        assert_eq!(g_ci.hits, 2);
        let g_cs = cmd_grep_opts("player", &tmp, &GrepOpts { case_sensitive: true, ..Default::default() }).unwrap();
        assert_eq!(g_cs.hits, 0);
        // >1MB skipped footer note
        fs::write(tmp.join("src/big.json"), vec![b'a'; 1_100_000]).unwrap();
        let g_big = cmd_grep_opts("play", &tmp, &GrepOpts::default()).unwrap();
        assert!(g_big.out.contains("1 files >1MB skipped"), "got: {}", g_big.out);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sig_compact_and_folding_work() {
        assert_eq!(
            compact_sig_line("pub fn foo<'a, T>(x: &'a str) -> &'static str"),
            "pub fn foo<T>(x: &str) -> &str"
        );
        let tmp = std::env::temp_dir().join(format!("zincos_sig_fold_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let mut go = String::from("package p\ntype BigCfg struct {\n");
        for i in 0..18 {
            go.push_str(&format!("  F{i} string\n"));
        }
        go.push_str("}\n");
        fs::write(tmp.join("cfg.go"), go).unwrap();
        let s_go = cmd_sig_opts(&tmp.join("cfg.go"), false).unwrap();
        assert!(s_go.contains("[struct: 18 fields folded]"), "got: {s_go}");

        let ts = "export type Huge = 'a' | 'b' | 'c' | 'd' | 'e' | 'f' | 'g';\n";
        fs::write(tmp.join("u.ts"), ts).unwrap();
        let s_ts = cmd_sig_opts(&tmp.join("u.ts"), false).unwrap();
        assert!(s_ts.contains("| ... (+3 more)"), "got: {s_ts}");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cmd_brief_combines_loc_slice_and_sig_within_budget() {
        let tmp = std::env::temp_dir().join(format!("zincos_brief_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(
            tmp.join("src/auth.rs"),
            "pub fn verify_token(tok: &str) -> bool {\n    !tok.is_empty()\n}\npub fn revoke() {}\n",
        ).unwrap();
        let idx = tmp.join("idx");
        let inv = std::path::PathBuf::from(format!("{}.inv", idx.display()));
        crate::scan::scan_dir_with_inv(&tmp, Some(&inv)).save(&idx).unwrap();
        let out = cmd_brief("verify_token", &idx, &tmp, 3, 400).unwrap();
        assert!(out.contains("LOC:") && out.contains("src/auth.rs"), "got: {out}");
        assert!(out.contains("SLICE (") && out.contains("verify_token"), "got: {out}");
        assert!(out.len() <= 400 * 4 + 64, "exceeded budget: {}", out.len());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cmd_brief_auto_rebuilds_stale_git_idx() {
        let tmp = std::env::temp_dir().join(format!("zincos_brief_stale_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/old.rs"), "pub fn old_sym() {}\n").unwrap();
        let idx = tmp.join(".git/zincos/idx");
        let inv = std::path::PathBuf::from(format!("{}.inv", idx.display()));
        crate::scan::scan_dir_with_inv(&tmp, Some(&inv)).save(&idx).unwrap();
        // Add a brand new file after index build (stale index scenario)
        fs::write(
            tmp.join("src/fresh.rs"),
            "pub fn brand_new_cache_sym() -> usize { 42 }\n",
        ).unwrap();
        let out = cmd_brief("brand_new_cache_sym", &idx, &tmp, 3, 600).unwrap();
        assert!(out.contains("src/fresh.rs") && out.contains("brand_new_cache_sym"), "got: {out}");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cmd_loc_ram_coarse_vs_fine_format() {
        let tmp = std::env::temp_dir().join(format!("zincos_loc_ram_fmt_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(
            tmp.join("src/auth.rs"),
            "pub fn check_token(tok: &str) -> bool {\n    !tok.is_empty()\n}\n",
        ).unwrap();
        let idx = tmp.join("idx");
        let inv_path = std::path::PathBuf::from(format!("{}.inv", idx.display()));
        crate::scan::scan_dir_with_inv(&tmp, Some(&inv_path)).save(&idx).unwrap();

        let raw_idx = fs::read(&idx).unwrap();
        let raw_inv = fs::read(&inv_path).unwrap();
        let raw_ninv = fs::read(format!("{}.ninv", idx.display())).ok();
        let fg = crate::graph::OwnedFastLoc::from_bytes(&raw_idx).unwrap();
        let inv = crate::intel::FlatInv3::from_zinv3_bytes(&raw_inv).unwrap();
        let mut sc = RamScratch::new(fg.n_nodes(), fg.paths.len(), inv.n_files);

        let coarse_out = cmd_loc_ram("check_token", &fg, &inv, raw_ninv.as_deref(), None, &mut sc, 5, true, false).unwrap();
        assert!(coarse_out.contains("src/auth.rs"), "got: {coarse_out}");
        assert!(!coarse_out.contains("->"), "coarse should omit symbols: {coarse_out}");

        let fine_out = cmd_loc_ram("check_token", &fg, &inv, raw_ninv.as_deref(), None, &mut sc, 5, false, false).unwrap();
        assert!(fine_out.contains("src/auth.rs -> ") && fine_out.contains("check_token@1"), "got: {fine_out}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn has_test_intent_detects_test_queries_only() {
        for q in [
            "where are the kodi browse tests",
            "pytest fixture setup",
            "conftest mock server",
            "test_auth login",
            "handler_test.go",
            "UnitTest assert helper",
            "app.spec.ts",
        ] {
            assert!(has_test_intent(q), "expected test intent: {q}");
        }
        for q in [
            "verify_token",
            "attestation logic",
            "contest leaderboard",
            "inspect payload",
        ] {
            assert!(!has_test_intent(q), "unexpected test intent: {q}");
        }
    }

    #[test]
    fn cmd_brief_from_loc_formats_slice_and_sig() {
        let tmp = std::env::temp_dir().join(format!("zincos_brief_from_loc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(
            tmp.join("src/auth.rs"),
            "pub fn verify_token(tok: &str) -> bool {\n    !tok.is_empty()\n}\npub fn revoke() {}\n",
        ).unwrap();
        let loc_out = "src/auth.rs -> f:verify_token@1\n";
        let out = cmd_brief_from_loc("verify_token", loc_out, &tmp, 400).unwrap();
        assert!(out.starts_with("LOC:\nsrc/auth.rs -> f:verify_token@1\n"), "got: {out}");
        assert!(out.contains("SLICE (src/auth.rs:1):") && out.contains("verify_token"), "got: {out}");
        assert!(out.contains("SIG (src/auth.rs):"), "got: {out}");

        let zero = cmd_brief_from_loc("verify_token", "0hit\n", &tmp, 400).unwrap();
        assert_eq!(zero, "LOC:\n0hit\n");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cmd_brief_from_loc_opts_concise_trims_and_skips_sig() {
        let tmp = std::env::temp_dir().join(format!("zincos_brief_concise_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        let mut src = String::from("pub fn verify_token(tok: &str) -> bool {\n");
        for i in 0..40 {
            src.push_str(&format!("    let _step_{i} = tok.len() + {i};\n"));
        }
        src.push_str("    !tok.is_empty()\n}\npub fn revoke_all() {}\n");
        fs::write(tmp.join("src/auth.rs"), src).unwrap();

        let loc_out = "src/auth.rs -> f:verify_token@1\nsrc/other.rs -> f:helper@5\nsrc/third.rs -> f:extra@9\n";
        let full = cmd_brief_from_loc_opts("verify_token", loc_out, &tmp, 800, false).unwrap();
        let concise = cmd_brief_from_loc_opts("verify_token", loc_out, &tmp, 800, true).unwrap();

        assert!(concise.len() < full.len(), "concise ({}) should be shorter than full ({})", concise.len(), full.len());
        assert!(concise.starts_with("LOC:\nsrc/auth.rs -> f:verify_token@1\nsrc/other.rs -> f:helper@5\n"), "got: {concise}");
        assert!(!concise.contains("src/third.rs"), "expected at most 2 LOC lines: {concise}");
        assert!(concise.contains("SLICE (src/auth.rs:1):"), "missing SLICE: {concise}");
        assert!(!concise.contains("SIG (src/auth.rs):"), "expected SIG skipped when SLICE emitted: {concise}");
        let slice_idx = concise.find("\nSLICE (src/auth.rs:1):").unwrap();
        assert!(concise[slice_idx..].len() <= 600, "SLICE section exceeded 600 bytes: {}", concise[slice_idx..].len());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_intent_allows_test_files_in_loc() {
        let tmp = std::env::temp_dir().join(format!("zincos_test_intent_loc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("app/tests")).unwrap();
        fs::create_dir_all(tmp.join("vendor")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/prod.rs"), "pub fn prod_helper() {}\n").unwrap();
        fs::write(
            tmp.join("app/tests/kodi_browse.rs"),
            "pub fn test_kodi_browse_menu() {}\n",
        ).unwrap();
        fs::write(
            tmp.join("vendor/kodi_browse.rs"),
            "pub fn vendor_kodi_browse_menu() {}\n",
        ).unwrap();
        let idx = tmp.join("idx");
        let inv_path = std::path::PathBuf::from(format!("{}.inv", idx.display()));
        crate::scan::scan_dir_with_inv(&tmp, Some(&inv_path)).save(&idx).unwrap();

        let raw_idx = fs::read(&idx).unwrap();
        let raw_inv = fs::read(&inv_path).unwrap();
        let raw_ninv = fs::read(format!("{}.ninv", idx.display())).ok();

        let out_no_test = cmd_loc_mem("kodi_browse_menu", &raw_idx, Some(&raw_inv), raw_ninv.as_deref(), None, 5, false, &LocOpts::default()).unwrap();
        assert!(!out_no_test.contains("app/tests/kodi_browse.rs") && !out_no_test.contains("vendor/kodi_browse.rs"), "expected tests filtered without test intent: {out_no_test}");

        let out_with_test = cmd_loc_mem("test kodi_browse_menu", &raw_idx, Some(&raw_inv), raw_ninv.as_deref(), None, 5, false, &LocOpts::default()).unwrap();
        assert!(out_with_test.contains("app/tests/kodi_browse.rs"), "expected test file: {out_with_test}");
        assert!(!out_with_test.contains("vendor/kodi_browse.rs"), "vendor must remain filtered: {out_with_test}");

        let fg = crate::graph::OwnedFastLoc::from_bytes(&raw_idx).unwrap();
        let inv = crate::intel::FlatInv3::from_zinv3_bytes(&raw_inv).unwrap();
        let mut sc = RamScratch::new(fg.n_nodes(), fg.paths.len(), inv.n_files);
        let out_ram = cmd_loc_ram("test kodi_browse_menu", &fg, &inv, raw_ninv.as_deref(), None, &mut sc, 5, false, false).unwrap();
        assert!(out_ram.contains("app/tests/kodi_browse.rs"), "expected test file in ram: {out_ram}");
        assert!(!out_ram.contains("vendor/kodi_browse.rs"), "vendor must remain filtered in ram: {out_ram}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn exact_surfaces_symbol_in_test_and_peripheral_file() {
        let tmp = std::env::temp_dir().join(format!("zincos_exact_loc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::create_dir_all(tmp.join("tests")).unwrap();
        fs::create_dir_all(tmp.join("examples")).unwrap();
        fs::write(tmp.join("src/core.rs"), "pub fn core_entry() {}\n").unwrap();
        fs::write(
            tmp.join("tests/helper_suite.rs"),
            "pub fn obscure_exact_probe() {}\n",
        ).unwrap();
        fs::write(
            tmp.join("examples/demo_usage.rs"),
            "pub fn example_exact_runner() {}\n",
        ).unwrap();
        let idx = tmp.join("idx");
        let inv_path = std::path::PathBuf::from(format!("{}.inv", idx.display()));
        crate::scan::scan_dir_with_inv(&tmp, Some(&inv_path)).save(&idx).unwrap();

        let raw_idx = fs::read(&idx).unwrap();
        let raw_inv = fs::read(&inv_path).unwrap();
        let raw_ninv = fs::read(format!("{}.ninv", idx.display())).ok();

        let out_default = cmd_loc_mem(
            "obscure_exact_probe",
            &raw_idx,
            Some(&raw_inv),
            raw_ninv.as_deref(),
            None,
            5,
            false,
            &LocOpts::default(),
        ).unwrap();
        assert!(
            !out_default.contains("tests/helper_suite.rs"),
            "default opts must filter test file: {out_default}"
        );

        let exact_opts = LocOpts { exact: true, ..Default::default() };
        let out_exact_test = cmd_loc_mem(
            "OBSCURE_EXACT_PROBE",
            &raw_idx,
            Some(&raw_inv),
            raw_ninv.as_deref(),
            None,
            5,
            false,
            &exact_opts,
        ).unwrap();
        assert!(
            out_exact_test.contains("tests/helper_suite.rs") && out_exact_test.contains("obscure_exact_probe"),
            "exact opts must surface test file symbol: {out_exact_test}"
        );

        let out_exact_peripheral = cmd_loc_mem(
            "example_exact_runner",
            &raw_idx,
            Some(&raw_inv),
            raw_ninv.as_deref(),
            None,
            5,
            false,
            &exact_opts,
        ).unwrap();
        assert!(
            out_exact_peripheral.contains("examples/demo_usage.rs") && out_exact_peripheral.contains("example_exact_runner"),
            "exact opts must surface peripheral file symbol: {out_exact_peripheral}"
        );

        let out_exact_no_inv = cmd_loc_mem(
            "obscure_exact_probe",
            &raw_idx,
            None,
            raw_ninv.as_deref(),
            None,
            5,
            false,
            &exact_opts,
        ).unwrap();
        assert!(
            out_exact_no_inv.contains("tests/helper_suite.rs"),
            "exact opts without inv must surface test file symbol: {out_exact_no_inv}"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn brief_picks_highest_relevance_symbol_instead_of_first_line() {
        let syms = "f:malloc_trim@23, f:audio_snapshot@944, f:play@1000, f:set_audio_track@1075, f:decode_state@1237";
        let picked = pick_best_brief_sym(syms, "playback stream audio decode").unwrap();
        assert_ne!(picked.0, "malloc_trim", "must not pick unrelated line-1 symbol");
        assert!(matches!(picked.0, "audio_snapshot" | "set_audio_track" | "decode_state"), "got: {picked:?}");

        let c_syms = "f:bmp280_reset@17, f:bmp280_is_measuring@36, f:bmp280_read_raw@167, f:bmp280_read_data@185";
        let picked_c = pick_best_brief_sym(c_syms, "mpu6050 bmp280 i2c read calibration").unwrap();
        assert_eq!(picked_c.0, "bmp280_read_raw");
        assert_eq!(picked_c.1, 167);
    }

    #[test]
    fn sig_extracts_cpp_header_class_methods_and_out_of_line_defs() {
        let tmp = std::env::temp_dir().join(format!("zincos_sig_cpp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let hpp = tmp.join("DspEngine.hpp");
        let cpp = tmp.join("DspEngine.cpp");
        fs::write(
            &hpp,
            "class DspEngine\n{\npublic:\n    DspEngine();\n    ~DspEngine() = default;\n    float ProcessSample(float x);\nprivate:\n    float sr_;\n};\n",
        )
        .unwrap();
        fs::write(
            &cpp,
            "DspEngine::DspEngine() : sr_(48000.0f) {}\nfloat DspEngine::ProcessSample(float x) { return x; }\n",
        )
        .unwrap();

        let sig_h = cmd_sig_opts(&hpp, true).unwrap();
        assert!(sig_h.contains("L1:C: class DspEngine"), "got: {sig_h}");
        assert!(sig_h.contains("DspEngine:: DspEngine()"), "got: {sig_h}");
        assert!(sig_h.contains("DspEngine:: ~DspEngine()"), "got: {sig_h}");
        assert!(sig_h.contains("DspEngine:: float ProcessSample(float x)"), "got: {sig_h}");

        let sig_c = cmd_sig_opts(&cpp, true).unwrap();
        assert!(sig_c.contains("L1:f: DspEngine::DspEngine()"), "got: {sig_c}");
        assert!(sig_c.contains("L2:f: float DspEngine::ProcessSample(float x)"), "got: {sig_c}");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn r02_parse_target_spec_preserves_double_colon_and_escaped_colon() {
        let p1 = parse_target_spec("crates/player-engine/src/lib.rs:MpvPlayer::new", None).unwrap();
        assert_eq!(p1.path, "crates/player-engine/src/lib.rs");
        assert_eq!(
            p1.selector,
            TargetSelector::Symbol {
                qualified_symbol: "MpvPlayer::new".into(),
                kind: None,
                occurrence: None,
                line_hint: None,
            }
        );

        let p2 = parse_target_spec(
            "marketplace/src/safety.py:f:ClinicalSafetyGateService.allergen_synonyms@37#2",
            None,
        )
        .unwrap();
        assert_eq!(p2.path, "marketplace/src/safety.py");
        assert_eq!(
            p2.selector,
            TargetSelector::Symbol {
                qualified_symbol: "ClinicalSafetyGateService.allergen_synonyms".into(),
                kind: Some(Kind::Fn),
                occurrence: Some(2),
                line_hint: Some(37),
            }
        );

        let escaped = escape_target_spec("ns:v1/mod:part.rs", "Widget::new#1");
        let p3 = parse_target_spec(&escaped, None).unwrap();
        assert_eq!(p3.path, "ns:v1/mod:part.rs");
        assert_eq!(
            p3.selector,
            TargetSelector::Symbol {
                qualified_symbol: "Widget::new".into(),
                kind: None,
                occurrence: Some(1),
                line_hint: None,
            }
        );

        let p_range = parse_target_spec("src/a.rs:10-25", None).unwrap();
        assert_eq!(p_range.selector, TargetSelector::LineRange(10, 25));

        let p_line = parse_target_spec("src/a.rs:42", None).unwrap();
        assert_eq!(p_line.selector, TargetSelector::Line(42));

        assert!(parse_target_spec("src/a.rs:foo#0", None).is_err());
        assert!(parse_target_spec("src/a.rs:foo@0", None).is_err());
    }

    #[test]
    fn r02_r03_rust_qualified_lifetimes_and_ambiguous_homonyms() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("zincos_r02_rs_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let rs = tmp.join("player.rs");
        fs::write(
            &rs,
            "pub struct StartGuard<'a> { s: &'a str }\n\
             impl Drop for StartGuard<'_> {\n\
                 fn drop(&mut self) {\n\
                     let _ = self.s;\n\
                 }\n\
             }\n\
             pub struct Alpha;\n\
             impl Alpha {\n\
                 pub fn new() -> Self { Self }\n\
             }\n\
             pub struct MpvPlayer;\n\
             impl MpvPlayer {\n\
                 pub fn new() -> Self { Self }\n\
             }\n\
             impl Drop for MpvPlayer {\n\
                 fn drop(&mut self) {\n\
                     let _ = 1;\n\
                 }\n\
             }\n",
        )
        .unwrap();
        let idx = tmp.join("nope");

        // 1. Qualified Rust symbols resolve cleanly (including after lifetime `'_`)
        let mpv_new = cmd_extract(&format!("{}:MpvPlayer::new", rs.display()), &idx, false, None, None).unwrap();
        assert!(mpv_new.contains("#13-13 (MpvPlayer::new)"), "got:\n{mpv_new}");
        let sg_drop = cmd_extract(&format!("{}:StartGuard::drop", rs.display()), &idx, false, None, None).unwrap();
        assert!(sg_drop.contains("#3-5 (StartGuard::drop)"), "got:\n{sg_drop}");
        let mpv_drop = cmd_extract(&format!("{}:MpvPlayer::drop", rs.display()), &idx, false, None, None).unwrap();
        assert!(mpv_drop.contains("#16-18 (MpvPlayer::drop)"), "got:\n{mpv_drop}");

        // 2. Unqualified ambiguous `new` NEVER picks first silently; lists deterministic candidates
        let err_new = cmd_extract(&format!("{}:new", rs.display()), &idx, false, None, None).unwrap_err();
        assert!(err_new.contains("ambiguous symbol 'new'"), "got:\n{err_new}");
        assert!(err_new.contains("#1") && err_new.contains("Alpha::new"), "got:\n{err_new}");
        assert!(err_new.contains("#2") && err_new.contains("MpvPlayer::new"), "got:\n{err_new}");
        assert!(err_new.find("Alpha::new").unwrap() < err_new.find("MpvPlayer::new").unwrap());

        // 3. Ambiguous `drop` lists both StartGuard::drop and MpvPlayer::drop
        let err_drop = cmd_extract(&format!("{}:drop", rs.display()), &idx, false, None, None).unwrap_err();
        assert!(err_drop.contains("StartGuard::drop") && err_drop.contains("MpvPlayer::drop"), "got:\n{err_drop}");

        // 4. Disambiguation via #occurrence, @line, and :line
        let occ2 = cmd_extract(&format!("{}:new#2", rs.display()), &idx, false, None, None).unwrap();
        assert!(occ2.contains("#13-13 (MpvPlayer::new)"), "got:\n{occ2}");
        let at9 = cmd_extract(&format!("{}:new@9", rs.display()), &idx, false, None, None).unwrap();
        assert!(at9.contains("#9-9 (Alpha::new)"), "got:\n{at9}");
        let line13 = cmd_extract(&format!("{}:13", rs.display()), &idx, false, None, None).unwrap();
        assert!(line13.contains("pub fn new() -> Self"), "got:\n{line13}");

        // 5. Out-of-range occurrence reports candidates explicitly
        let err_oob = cmd_extract(&format!("{}:new#3", rs.display()), &idx, false, None, None).unwrap_err();
        assert!(err_oob.contains("occurrence #3 out of range"), "got:\n{err_oob}");

        // 6. cmd_anchor shares the same qualified & ambiguity semantics
        let anch_ok = crate::intel::cmd_anchor(&format!("{}:MpvPlayer::drop", rs.display())).unwrap();
        assert!(
            anch_ok.contains("impl Drop for MpvPlayer") && anch_ok.contains("[unique]"),
            "got:\n{anch_ok}"
        );
        let anch_amb = crate::intel::cmd_anchor(&format!("{}:drop", rs.display())).unwrap_err();
        assert!(anch_amb.contains("ambiguous symbol 'drop'"), "got:\n{anch_amb}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn r02_r03_python_qualified_property_setter_and_kind_disambiguation() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("zincos_r02_py_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let py = tmp.join("safety.py");
        fs::write(
            &py,
            concat!(
                "class ClinicalSafetyGateService:\n",
                "    @property\n",
                "    def allergen_synonyms(self):\n",
                "        return self._synonyms\n",
                "\n",
                "    @allergen_synonyms.setter\n",
                "    def allergen_synonyms(self, value):\n",
                "        self._synonyms = value\n",
                "\n",
                "    def audit(self, offer):\n",
                "        return offer\n",
                "\n",
                "class Other:\n",
                "    def audit(self):\n",
                "        return None\n",
            ),
        )
        .unwrap();
        let idx = tmp.join("nope");

        // 1. Unique qualified Python method resolves cleanly even when method name is duplicated across classes
        let audit_ok = cmd_extract(
            &format!("{}:ClinicalSafetyGateService.audit", py.display()),
            &idx,
            false,
            None,
            None,
        )
        .unwrap();
        assert!(audit_ok.contains("#10-11 (ClinicalSafetyGateService.audit)"), "got:\n{audit_ok}");

        // 2. Property + setter with same qualified name returns explicit ambiguity with decorator hints
        let err_prop = cmd_extract(
            &format!("{}:ClinicalSafetyGateService.allergen_synonyms", py.display()),
            &idx,
            false,
            None,
            None,
        )
        .unwrap_err();
        assert!(err_prop.contains("ambiguous symbol"), "got:\n{err_prop}");
        assert!(err_prop.contains("[@property]") && err_prop.contains("[@allergen_synonyms.setter]"), "got:\n{err_prop}");

        // 3. Disambiguate property vs setter via #1/#2 and @line
        let getter = cmd_extract(
            &format!("{}:ClinicalSafetyGateService.allergen_synonyms#1", py.display()),
            &idx,
            false,
            None,
            None,
        )
        .unwrap();
        assert!(getter.contains("return self._synonyms"), "got:\n{getter}");
        let setter = cmd_extract(
            &format!("{}:ClinicalSafetyGateService.allergen_synonyms@7", py.display()),
            &idx,
            false,
            None,
            None,
        )
        .unwrap();
        assert!(setter.contains("self._synonyms = value"), "got:\n{setter}");

        // 4. Kind disambiguation when same name exists with different kinds (e.g. Rust mod vs fn)
        let rs_kind = tmp.join("kinds.rs");
        fs::write(
            &rs_kind,
            "pub struct Token { id: u32 }\n\
             pub fn Token() -> u32 { 1 }\n",
        )
        .unwrap();
        let err_kind = cmd_extract(&format!("{}:Token", rs_kind.display()), &idx, false, None, None).unwrap_err();
        assert!(err_kind.contains("ambiguous symbol 'Token'"), "got:\n{err_kind}");
        let only_fn = cmd_extract(&format!("{}:f:Token", rs_kind.display()), &idx, false, None, None).unwrap();
        assert!(only_fn.contains("pub fn Token()"), "got:\n{only_fn}");
        let only_cls = cmd_extract(&format!("{}:c:Token", rs_kind.display()), &idx, false, None, None).unwrap();
        assert!(only_cls.contains("pub struct Token"), "got:\n{only_cls}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn r02_r03_homonymous_files_and_colon_literal_paths() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("zincos_r02_files_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("a")).unwrap();
        fs::create_dir_all(tmp.join("b")).unwrap();
        fs::write(tmp.join("a/utils.py"), "def helper():\n    return 'from_a'\n").unwrap();
        fs::write(tmp.join("b/utils.py"), "def helper():\n    return 'from_b'\n").unwrap();
        let idx = tmp.join("nope");

        // Homonymous files resolve strictly by explicit path; bare filename does not silently pick one
        let from_a = cmd_extract(&format!("{}:helper", tmp.join("a/utils.py").display()), &idx, false, None, None).unwrap();
        let from_b = cmd_extract(&format!("{}:helper", tmp.join("b/utils.py").display()), &idx, false, None, None).unwrap();
        assert!(from_a.contains("from_a") && !from_a.contains("from_b"));
        assert!(from_b.contains("from_b") && !from_b.contains("from_a"));
        assert!(cmd_extract(&format!("{}:helper", tmp.join("utils.py").display()), &idx, false, None, None).is_err());

        #[cfg(unix)]
        {
            fs::create_dir_all(tmp.join("ns:v1")).unwrap();
            let colon_file = tmp.join("ns:v1/mod:part.rs");
            fs::write(
                &colon_file,
                "pub struct Boxed;\nimpl Boxed {\n    pub fn run() -> u32 { 77 }\n}\n",
            )
            .unwrap();
            // Both escaped `\:` and filesystem-aware unescaped colon path resolve `Boxed::run`
            let esc = escape_target_spec(&colon_file.to_string_lossy(), "Boxed::run");
            let ex_esc = cmd_extract(&esc, &idx, false, None, None).unwrap();
            assert!(ex_esc.contains("77"), "got:\n{ex_esc}");

            let unesc = format!("{}:Boxed::run", colon_file.display());
            let ex_unesc = cmd_extract(&unesc, &idx, false, None, None).unwrap();
            assert!(ex_unesc.contains("77"), "got:\n{ex_unesc}");
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn r04_c_typedef_struct_prototypes_macros_and_index_ranges() {
        let p = Path::new("tests/fixtures/reliability/c_ranges.h");
        let raw = fs::read_to_string(p).unwrap();
        let lines: Vec<&str> = raw.lines().collect();
        let idx = Path::new("nope");

        // 1. Indexer (`scan_dir_with_inv`) records declaration_start (the `typedef` line), NOT the closing `}` line
        let tmp = std::env::temp_dir().join(format!("zincos_r04_idx_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(tmp.join("c_ranges.h"), &raw).unwrap();
        let g = crate::scan::scan_dir_with_inv(&tmp, None);
        let node_line = |name: &str| g.nodes.iter().find(|n| n.name == name).map(|n| n.line);
        assert_eq!(node_line("anon_struct_t"), Some(7));
        assert_eq!(node_line("named_struct_t"), Some(13));
        assert_eq!(node_line("status_enum_t"), Some(25));
        assert_eq!(node_line("allman_union_t"), Some(31));
        assert_eq!(node_line("simple_u32_t"), Some(39));
        assert_eq!(node_line("fp_cb_t"), Some(40));
        assert_eq!(node_line("proto_one"), Some(43));
        assert_eq!(node_line("proto_multi"), Some(48));

        // 2. cmd_sig reports declaration_start for typedefs
        let sig = cmd_sig_opts(p, false).unwrap();
        assert!(sig.contains("L7:t: typedef anon_struct_t"), "got:\n{sig}");
        assert!(sig.contains("L13:t: typedef named_struct_t"), "got:\n{sig}");
        assert!(sig.contains("L25:t: typedef status_enum_t"), "got:\n{sig}");
        assert!(sig.contains("L31:t: typedef allman_union_t"), "got:\n{sig}");

        // 3. SymbolSpan exact ranges (declaration_start, name_line, body_start/end, declaration_end)
        let s_anon = compute_symbol_span(&lines, Some(Lang::C), 7);
        assert_eq!((s_anon.declaration_start, s_anon.name_line, s_anon.body_start, s_anon.body_end, s_anon.declaration_end), (7, 10, Some(7), Some(10), 10));

        // Legacy closing-line pointer (L10) rewinds cleanly to L7..=L10
        let s_legacy = compute_symbol_span(&lines, Some(Lang::C), 10);
        assert_eq!((s_legacy.declaration_start, s_legacy.name_line, s_legacy.declaration_end), (7, 10, 10));

        // Nested braces + comment `}` inside named typedef struct
        let s_named = compute_symbol_span(&lines, Some(Lang::C), 13);
        assert_eq!((s_named.declaration_start, s_named.name_line, s_named.declaration_end), (13, 22, 22));

        // Allman brace + alias on line after `}`
        let s_allman = compute_symbol_span(&lines, Some(Lang::C), 31);
        assert_eq!((s_allman.declaration_start, s_allman.name_line, s_allman.body_start, s_allman.body_end, s_allman.declaration_end), (31, 36, Some(32), Some(35), 36));

        // Prototypes have NO body and NEVER pull neighbor comments/declarations
        let s_p1 = compute_symbol_span(&lines, Some(Lang::C), 43);
        assert_eq!((s_p1.declaration_start, s_p1.body_start, s_p1.body_end, s_p1.declaration_end), (43, None, None, 43));

        let s_pm = compute_symbol_span(&lines, Some(Lang::C), 48);
        assert_eq!((s_pm.declaration_start, s_pm.body_start, s_pm.body_end, s_pm.declaration_end), (48, None, None, 51));

        // Multiline macro stops right after last continuation
        let s_mac = compute_symbol_span(&lines, Some(Lang::C), 54);
        assert_eq!((s_mac.declaration_start, s_mac.body_start, s_mac.declaration_end), (54, None, 55));

        // Function with `}` inside string literal & comment closes at true `}`
        let s_fn = compute_symbol_span(&lines, Some(Lang::C), 58);
        assert_eq!((s_fn.declaration_start, s_fn.body_start, s_fn.body_end, s_fn.declaration_end), (58, Some(58), Some(62), 62));

        // 4. End-to-end cmd_extract checks
        let ex_anon = cmd_extract(&format!("{}:anon_struct_t", p.display()), idx, false, None, None).unwrap();
        assert!(ex_anon.contains("#7-10 (anon_struct_t)") && ex_anon.contains("dig_T1") && ex_anon.contains("} anon_struct_t;"), "got:\n{ex_anon}");

        let ex_p1 = cmd_extract(&format!("{}:proto_one", p.display()), idx, false, None, None).unwrap();
        assert!(ex_p1.contains("#43-43 (proto_one)") && !ex_p1.contains("Neighbor doc comment") && !ex_p1.contains("proto_multi"), "got:\n{ex_p1}");

        let ex_pm = cmd_extract(&format!("{}:proto_multi", p.display()), idx, false, None, None).unwrap();
        assert!(ex_pm.contains("#48-51 (proto_multi)") && !ex_pm.contains("MULTI_MACRO"), "got:\n{ex_pm}");

        let ex_fn = cmd_extract(&format!("{}:helper_fn", p.display()), idx, false, None, None).unwrap();
        assert!(ex_fn.contains("#58-62 (helper_fn)") && ex_fn.contains("return x + 1;"), "got:\n{ex_fn}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn r05_python_multiline_decorators_async_nested_oneline_and_truncation() {
        let p = Path::new("tests/fixtures/reliability/py_ranges.py");
        let raw = fs::read_to_string(p).unwrap();
        let lines: Vec<&str> = raw.lines().collect();
        let idx = Path::new("nope");

        // 1. Multiline def includes full signature + full body, excludes neighbor comment
        let s_ml = compute_symbol_span(&lines, Some(Lang::Py), 13);
        assert_eq!((s_ml.declaration_start, s_ml.name_line, s_ml.body_start, s_ml.body_end, s_ml.declaration_end), (13, 13, Some(19), Some(23), 23));
        let ex_ml = cmd_extract(&format!("{}:RangeService.set_db_allergen_synonyms", p.display()), idx, false, None, None).unwrap();
        assert!(ex_ml.contains("#13-23") && ex_ml.contains("self._synonyms.update(normalized)") && !ex_ml.contains("Neighbor comment"), "got:\n{ex_ml}");

        // 2. --slice on multiline def captures body assignments too
        let ex_sl = cmd_extract(&format!("{}:RangeService.set_db_allergen_synonyms", p.display()), idx, false, Some("synonyms"), None).unwrap();
        assert!(ex_sl.contains("normalized =") && ex_sl.contains("self._synonyms = normalized"), "got:\n{ex_sl}");

        // 3. Multiline decorator + async def + triple-quoted docstring with col-0 line
        let s_async = compute_symbol_span(&lines, Some(Lang::Py), 30);
        assert_eq!((s_async.declaration_start, s_async.name_line, s_async.body_start, s_async.body_end, s_async.declaration_end), (26, 30, Some(34), Some(38), 38));
        let ex_async = cmd_extract(&format!("{}:RangeService.fetch_remote", p.display()), idx, false, None, None).unwrap();
        assert!(ex_async.contains("#26-38") && ex_async.contains("@decorator_with_args(") && ex_async.contains("return data"), "got:\n{ex_async}");

        // 4. Property decorator included in declaration_start
        let s_prop = compute_symbol_span(&lines, Some(Lang::Py), 6);
        assert_eq!((s_prop.declaration_start, s_prop.name_line, s_prop.declaration_end), (5, 6, 7));

        // 5. Nested def included inside outer_fn; inner_fn extractable directly
        let s_outer = compute_symbol_span(&lines, Some(Lang::Py), 40);
        assert_eq!((s_outer.declaration_start, s_outer.declaration_end), (40, 44));
        let s_inner = compute_symbol_span(&lines, Some(Lang::Py), 41);
        assert_eq!((s_inner.declaration_start, s_inner.declaration_end), (41, 42));

        // 6. One-line def stops on same line without leaking neighbor comment or next def
        let s_one = compute_symbol_span(&lines, Some(Lang::Py), 47);
        assert_eq!((s_one.declaration_start, s_one.body_start, s_one.body_end, s_one.declaration_end), (47, Some(47), Some(47), 47));
        let ex_one = cmd_extract(&format!("{}:one_liner", p.display()), idx, false, None, None).unwrap();
        assert!(ex_one.contains("#47-47 (one_liner)") && !ex_one.contains("Neighbor comment") && !ex_one.contains("after_one_liner"), "got:\n{ex_one}");

        // 7. Explicit truncation marker when symbol exceeds MAX_EXTRACT_LINES (120L)
        let tmp = std::env::temp_dir().join(format!("zincos_r05_trunc_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let big_py = tmp.join("big.py");
        let mut src = String::from("def very_long(\n    x: int,\n) -> int:\n");
        for i in 0..140 {
            src.push_str(&format!("    x += {i}\n"));
        }
        src.push_str("    return x\n");
        fs::write(&big_py, &src).unwrap();
        let ex_big = cmd_extract(&format!("{}:very_long", big_py.display()), idx, false, None, None).unwrap();
        assert!(ex_big.contains("[truncated]"), "missing [truncated] tag:\n{ex_big}");
        assert!(ex_big.contains("...[truncated at 120L; full L1-L144]"), "missing explicit truncation footer:\n{ex_big}");
        let _ = fs::remove_dir_all(&tmp);
    }
}
