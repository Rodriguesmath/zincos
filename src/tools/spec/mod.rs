mod spans;
mod symbols;

#[allow(unused_imports)]
pub(crate) use spans::{compute_symbol_span, SymbolSpan};
#[allow(unused_imports)]
pub(crate) use symbols::{collect_file_symbols, resolve_file_symbol};

use crate::graph::Kind;
use std::path::Path;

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

pub(super) fn kind_label(kind: Kind) -> &'static str {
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
            let a = a_s
                .parse::<usize>()
                .map_err(|_| "bad start line".to_string())?;
            let b = b_s
                .parse::<usize>()
                .map_err(|_| "bad end line".to_string())?;
            return Ok(TargetSelector::LineRange(a, b));
        }
    }
    if sel.bytes().all(|b| b.is_ascii_digit()) {
        let ln = sel
            .parse::<usize>()
            .map_err(|_| "bad line number".to_string())?;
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
        // A directory is not a malformed selector: it is a wrapper of files, and the tool that
        // answers about a directory is `m`. A usage line leaves the caller to guess that.
        let as_path = base_dir
            .map(|b| b.join(spec))
            .unwrap_or_else(|| std::path::PathBuf::from(spec));
        if as_path.is_dir() {
            return Err(format!(
                "is a directory, not a spec; `zincos m {spec}` maps it, `zincos sig <file>` lists one file"
            ));
        }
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
            let exists = p.is_file() || base_dir.is_some_and(|b| b.join(p).is_file());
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
