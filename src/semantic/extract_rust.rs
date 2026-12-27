use super::identity::{
    SemanticSymbolKind, SYM_FLAG_DECL_ONLY, SYM_FLAG_HAS_DEFAULT_BODY, SYM_FLAG_IS_IMPL,
    SYM_FLAG_IS_TRAIT_IMPL,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawSymbol {
    pub module_path: String,
    pub owner_local: Option<usize>,
    pub name: String,
    pub kind: SemanticSymbolKind,
    pub declaration_start: u32,
    pub flags: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawUseImport {
    pub module_path: String,
    pub raw_path: String,
    pub local_alias: String,
    pub is_glob: bool,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawImplHeader {
    pub impl_sym_local: usize,
    pub module_path: String,
    pub is_trait_impl: bool,
    pub target_path: String,
    pub target_is_generic_param: bool,
    pub target_is_non_nominal: bool,
    pub trait_path: Option<String>,
    pub has_generic_bounds: bool,
    pub line: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RawCallKind {
    MethodCall,
    UfcsType,
    UfcsTrait,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawCallSite {
    pub caller_sym_local: usize,
    pub module_path: String,
    pub kind: RawCallKind,
    pub receiver_expr: String,
    pub receiver_type_path: Option<String>,
    pub receiver_is_dyn: bool,
    pub receiver_is_generic: bool,
    pub trait_path: Option<String>,
    pub method_name: String,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawRustFile {
    pub symbols: Vec<RawSymbol>,
    pub imports: Vec<RawUseImport>,
    pub impl_headers: Vec<RawImplHeader>,
    pub call_sites: Vec<RawCallSite>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TokKind {
    Ident(String),
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    LAngle,
    RAngle,
    Arrow,
    Semi,
    Colon,
    ColonColon,
    Comma,
    Dot,
    Amp,
    Star,
    Bang,
    Eq,
    Hash,
    Other(char),
}

#[derive(Clone, Debug)]
struct Tok {
    kind: TokKind,
    line: u32,
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn skip_normal_string(bytes: &[u8], i: &mut usize, line: &mut u32) {
    // Assumes bytes[*i] == b'"'
    *i += 1;
    while *i < bytes.len() {
        let b = bytes[*i];
        if b == b'\n' {
            *line += 1;
            *i += 1;
        } else if b == b'\\' {
            *i += 1;
            if *i < bytes.len() {
                if bytes[*i] == b'\n' {
                    *line += 1;
                }
                *i += 1;
            }
        } else if b == b'"' {
            *i += 1;
            return;
        } else {
            *i += 1;
        }
    }
}

fn try_skip_raw_string(bytes: &[u8], i: &mut usize, line: &mut u32) -> bool {
    let start = *i;
    let mut j = start;
    if bytes.get(j) == Some(&b'b') {
        j += 1;
    }
    if bytes.get(j) != Some(&b'r') {
        return false;
    }
    j += 1;
    let mut hashes = 0usize;
    while bytes.get(j) == Some(&b'#') {
        hashes += 1;
        j += 1;
    }
    if bytes.get(j) != Some(&b'"') {
        return false;
    }
    j += 1;
    while j < bytes.len() {
        let b = bytes[j];
        if b == b'\n' {
            *line += 1;
            j += 1;
        } else if b == b'"' {
            let mut k = j + 1;
            let mut matched = 0usize;
            while matched < hashes && bytes.get(k) == Some(&b'#') {
                matched += 1;
                k += 1;
            }
            if matched == hashes {
                *i = k;
                return true;
            }
            j += 1;
        } else {
            j += 1;
        }
    }
    *i = j;
    true
}

fn try_skip_char_literal(bytes: &[u8], i: &mut usize, line: &mut u32) -> bool {
    // Assumes bytes[*i] == b'\''
    let start = *i;
    let len = bytes.len();
    if start + 1 >= len {
        return false;
    }
    let next = bytes[start + 1];
    if next == b'\\' {
        // Escaped char literal: '\n', '\x7f', '\u{...}', '\''
        let mut j = start + 3;
        while j < len && j <= start + 12 {
            let b = bytes[j];
            if b == b'\'' {
                *i = j + 1;
                return true;
            }
            if b == b'\n' {
                return false;
            }
            j += 1;
        }
        return false;
    }
    // Single ASCII char literal: 'x'
    if start + 2 < len && bytes[start + 2] == b'\'' && next != b'\n' {
        *i = start + 3;
        return true;
    }
    // Multi-byte UTF-8 char literal: 'é'
    if next >= 0x80 {
        let mut j = start + 1;
        while j < len && (bytes[j] & 0xC0) == 0x80 {
            j += 1;
        }
        if j == start + 1 {
            j += 1;
            while j < len && (bytes[j] & 0xC0) == 0x80 {
                j += 1;
            }
        }
        if bytes.get(j) == Some(&b'\'') {
            *i = j + 1;
            return true;
        }
    }
    // Otherwise it's a Rust lifetime (e.g. `'a`, `'static`, `'_`). Advance past lifetime ident.
    if is_ident_start(next) {
        let mut j = start + 2;
        while j < len && is_ident_cont(bytes[j]) {
            j += 1;
        }
        *i = j;
        let _ = line;
        return true;
    }
    false
}

fn tokenize(content: &str) -> Vec<Tok> {
    let bytes = content.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    let mut line = 1u32;

    while i < len {
        let b = bytes[i];
        match b {
            b'\n' => {
                line += 1;
                i += 1;
            }
            b' ' | b'\t' | b'\r' => {
                i += 1;
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                let mut depth = 1usize;
                while i < len && depth > 0 {
                    if bytes[i] == b'\n' {
                        line += 1;
                        i += 1;
                    } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'"' => skip_normal_string(bytes, &mut i, &mut line),
            b'b' if bytes.get(i + 1) == Some(&b'"') => {
                i += 1;
                skip_normal_string(bytes, &mut i, &mut line);
            }
            b'b' if bytes.get(i + 1) == Some(&b'\'') => {
                i += 1;
                if !try_skip_char_literal(bytes, &mut i, &mut line) {
                    tokens.push(Tok {
                        kind: TokKind::Ident("b".to_string()),
                        line,
                    });
                }
            }
            b'b' | b'r' if try_skip_raw_string(bytes, &mut i, &mut line) => {}
            b'\'' => {
                if !try_skip_char_literal(bytes, &mut i, &mut line) {
                    i += 1;
                }
            }
            b'{' => {
                tokens.push(Tok {
                    kind: TokKind::LBrace,
                    line,
                });
                i += 1;
            }
            b'}' => {
                tokens.push(Tok {
                    kind: TokKind::RBrace,
                    line,
                });
                i += 1;
            }
            b'(' => {
                tokens.push(Tok {
                    kind: TokKind::LParen,
                    line,
                });
                i += 1;
            }
            b')' => {
                tokens.push(Tok {
                    kind: TokKind::RParen,
                    line,
                });
                i += 1;
            }
            b'[' => {
                tokens.push(Tok {
                    kind: TokKind::LBracket,
                    line,
                });
                i += 1;
            }
            b']' => {
                tokens.push(Tok {
                    kind: TokKind::RBracket,
                    line,
                });
                i += 1;
            }
            b'<' => {
                tokens.push(Tok {
                    kind: TokKind::LAngle,
                    line,
                });
                i += 1;
            }
            b'-' if bytes.get(i + 1) == Some(&b'>') => {
                tokens.push(Tok {
                    kind: TokKind::Arrow,
                    line,
                });
                i += 2;
            }
            b'>' => {
                tokens.push(Tok {
                    kind: TokKind::RAngle,
                    line,
                });
                i += 1;
            }
            b';' => {
                tokens.push(Tok {
                    kind: TokKind::Semi,
                    line,
                });
                i += 1;
            }
            b':' if bytes.get(i + 1) == Some(&b':') => {
                tokens.push(Tok {
                    kind: TokKind::ColonColon,
                    line,
                });
                i += 2;
            }
            b':' => {
                tokens.push(Tok {
                    kind: TokKind::Colon,
                    line,
                });
                i += 1;
            }
            b',' => {
                tokens.push(Tok {
                    kind: TokKind::Comma,
                    line,
                });
                i += 1;
            }
            b'.' => {
                tokens.push(Tok {
                    kind: TokKind::Dot,
                    line,
                });
                i += 1;
            }
            b'&' => {
                tokens.push(Tok {
                    kind: TokKind::Amp,
                    line,
                });
                i += 1;
            }
            b'*' => {
                tokens.push(Tok {
                    kind: TokKind::Star,
                    line,
                });
                i += 1;
            }
            b'!' => {
                tokens.push(Tok {
                    kind: TokKind::Bang,
                    line,
                });
                i += 1;
            }
            b'=' => {
                tokens.push(Tok {
                    kind: TokKind::Eq,
                    line,
                });
                i += 1;
            }
            b'#' => {
                tokens.push(Tok {
                    kind: TokKind::Hash,
                    line,
                });
                i += 1;
            }
            _ if is_ident_start(b) => {
                // Support raw identifiers `r#fn`
                if b == b'r' && bytes.get(i + 1) == Some(&b'#') {
                    if let Some(&after) = bytes.get(i + 2) {
                        if is_ident_start(after) {
                            let s = i + 2;
                            let mut j = s + 1;
                            while j < len && is_ident_cont(bytes[j]) {
                                j += 1;
                            }
                            let name = String::from_utf8_lossy(&bytes[s..j]).into_owned();
                            tokens.push(Tok {
                                kind: TokKind::Ident(name),
                                line,
                            });
                            i = j;
                            continue;
                        }
                    }
                }
                let s = i;
                i += 1;
                while i < len && is_ident_cont(bytes[i]) {
                    i += 1;
                }
                let name = String::from_utf8_lossy(&bytes[s..i]).into_owned();
                tokens.push(Tok {
                    kind: TokKind::Ident(name),
                    line,
                });
            }
            _ => {
                // Advance one UTF-8 character safely
                let ch = content[i..].chars().next().unwrap_or(' ');
                tokens.push(Tok {
                    kind: TokKind::Other(ch),
                    line,
                });
                i += ch.len_utf8();
            }
        }
    }
    tokens
}

pub fn base_module_path(rel_path: &str) -> String {
    let norm = rel_path.replace('\\', "/");
    let stripped = norm.strip_prefix("./").unwrap_or(&norm);
    if stripped == "src/lib.rs" || stripped == "src/main.rs" {
        return "crate".to_string();
    }
    if let Some(rest) = stripped.strip_prefix("src/") {
        let without_rs = rest.strip_suffix(".rs").unwrap_or(rest);
        let mut segs: Vec<&str> = without_rs.split('/').filter(|s| !s.is_empty()).collect();
        if segs.last() == Some(&"mod") {
            segs.pop();
        }
        if segs.is_empty() {
            return "crate".to_string();
        }
        return format!("crate::{}", segs.join("::"));
    }
    // Workspace sub-crate layout: e.g. `crates/app-core/src/lib.rs` or `app/src/player.rs`
    if let Some(pos) = stripped.find("/src/") {
        let prefix = &stripped[..pos];
        let rest = &stripped[pos + "/src/".len()..];
        let prefix_segs: Vec<&str> = prefix.split('/').filter(|s| !s.is_empty()).collect();
        let crate_root = if prefix_segs.is_empty() {
            "crate".to_string()
        } else {
            format!("{}::crate", prefix_segs.join("::"))
        };
        if rest == "lib.rs" || rest == "main.rs" {
            return crate_root;
        }
        let without_rs = rest.strip_suffix(".rs").unwrap_or(rest);
        let mut segs: Vec<&str> = without_rs.split('/').filter(|s| !s.is_empty()).collect();
        if segs.last() == Some(&"mod") {
            segs.pop();
        }
        if segs.is_empty() {
            return crate_root;
        }
        return format!("{crate_root}::{}", segs.join("::"));
    }
    let without_rs = stripped.strip_suffix(".rs").unwrap_or(stripped);
    let mut segs: Vec<&str> = without_rs.split('/').filter(|s| !s.is_empty()).collect();
    if segs.last() == Some(&"mod") {
        segs.pop();
    }
    if segs.is_empty() {
        "crate".to_string()
    } else {
        segs.join("::")
    }
}

fn skip_balanced(tokens: &[Tok], i: &mut usize, open: &TokKind, close: &TokKind) {
    if tokens.get(*i).map(|t| &t.kind) != Some(open) {
        return;
    }
    let mut depth = 0usize;
    while *i < tokens.len() {
        let k = &tokens[*i].kind;
        if k == open {
            depth += 1;
        } else if k == close {
            depth = depth.saturating_sub(1);
            *i += 1;
            if depth == 0 {
                return;
            }
            continue;
        }
        *i += 1;
    }
}

#[allow(dead_code)]
fn skip_balanced_angles(tokens: &[Tok], i: &mut usize) {
    if tokens.get(*i).map(|t| &t.kind) != Some(&TokKind::LAngle) {
        return;
    }
    let mut depth = 0usize;
    while *i < tokens.len() {
        match tokens[*i].kind {
            TokKind::LAngle => depth += 1,
            TokKind::RAngle => {
                depth = depth.saturating_sub(1);
                *i += 1;
                if depth == 0 {
                    return;
                }
                continue;
            }
            TokKind::LBrace | TokKind::Semi => return,
            _ => {}
        }
        *i += 1;
    }
}

fn parse_impl_generic_params(tokens: &[Tok], i: &mut usize) -> (Vec<String>, bool) {
    let mut params = Vec::new();
    let mut has_bounds = false;
    if tokens.get(*i).map(|t| &t.kind) != Some(&TokKind::LAngle) {
        return (params, has_bounds);
    }
    let mut depth = 0usize;
    let mut expect_param = false;
    let mut after_const = false;
    while *i < tokens.len() {
        match &tokens[*i].kind {
            TokKind::LAngle => {
                depth += 1;
                if depth == 1 {
                    expect_param = true;
                    after_const = false;
                }
            }
            TokKind::RAngle => {
                depth = depth.saturating_sub(1);
                *i += 1;
                if depth == 0 {
                    return (params, has_bounds);
                }
                continue;
            }
            TokKind::Comma if depth == 1 => {
                expect_param = true;
                after_const = false;
            }
            TokKind::Colon if depth == 1 => {
                has_bounds = true;
                expect_param = false;
            }
            TokKind::Ident(s) if depth == 1 && expect_param => {
                if s == "const" {
                    after_const = true;
                } else if after_const {
                    // const generic param name (not a type param)
                    expect_param = false;
                    after_const = false;
                } else {
                    params.push(s.clone());
                    expect_param = false;
                }
            }
            TokKind::LBrace | TokKind::Semi => return (params, has_bounds),
            _ => {}
        }
        *i += 1;
    }
    (params, has_bounds)
}

fn is_primitive_type(name: &str) -> bool {
    matches!(
        name,
        "u8" | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "f32"
            | "f64"
            | "bool"
            | "char"
            | "str"
    )
}

fn extract_type_path(tokens: &[Tok]) -> (String, bool) {
    let Some(first) = tokens.first() else {
        return (String::new(), true);
    };
    let non_nominal_head = matches!(
        &first.kind,
        TokKind::Amp
            | TokKind::Star
            | TokKind::Other('&')
            | TokKind::Other('*')
            | TokKind::Other('!')
            | TokKind::LParen
            | TokKind::LBracket
    ) || matches!(
        &first.kind,
        TokKind::Ident(s) if s == "fn" || s == "dyn" || s == "impl"
    );
    if non_nominal_head {
        return (String::new(), true);
    }

    let mut angle = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut segs: Vec<&str> = Vec::new();
    let mut saw_leading_cc = false;
    let mut expect_seg = true;

    for tok in tokens {
        match &tok.kind {
            TokKind::LAngle => {
                angle += 1;
                expect_seg = false;
            }
            TokKind::RAngle => {
                angle = angle.saturating_sub(1);
            }
            TokKind::LParen => paren += 1,
            TokKind::RParen => paren = paren.saturating_sub(1),
            TokKind::LBracket => bracket += 1,
            TokKind::RBracket => bracket = bracket.saturating_sub(1),
            TokKind::ColonColon if angle == 0 && paren == 0 && bracket == 0 => {
                if segs.is_empty() {
                    saw_leading_cc = true;
                }
                expect_seg = true;
            }
            TokKind::Ident(s) if angle == 0 && paren == 0 && bracket == 0 => {
                if expect_seg {
                    segs.push(s.as_str());
                    expect_seg = false;
                } else {
                    // e.g. `const` or modifier before path; ignore trailing words
                    break;
                }
            }
            _ if angle == 0 && paren == 0 && bracket == 0 => {
                let _ = saw_leading_cc;
                break;
            }
            _ => {}
        }
    }

    if segs.is_empty() {
        return (String::new(), true);
    }
    if saw_leading_cc {
        return (format!("::{}", segs.join("::")), false);
    }
    if segs.len() == 1 && is_primitive_type(segs[0]) {
        return (segs[0].to_string(), true);
    }
    (segs.join("::"), false)
}

fn parse_use_tree(
    tokens: &[Tok],
    i: &mut usize,
    prefix: &[String],
    module_path: &str,
    line: u32,
    out: &mut Vec<RawUseImport>,
) {
    let mut segs: Vec<String> = Vec::new();

    // Skip optional leading `::`
    if tokens.get(*i).map(|t| &t.kind) == Some(&TokKind::ColonColon) {
        *i += 1;
    }

    while *i < tokens.len() {
        match &tokens[*i].kind {
            TokKind::Ident(s) => {
                if s == "as" && !segs.is_empty() {
                    *i += 1;
                    if let Some(TokKind::Ident(alias)) = tokens.get(*i).map(|t| &t.kind) {
                        let alias = alias.clone();
                        *i += 1;
                        if alias == "_" {
                            return;
                        }
                        let mut full = prefix.to_vec();
                        full.extend(segs);
                        if full.last().map(String::as_str) == Some("self") && full.len() >= 2 {
                            full.pop();
                        }
                        if !full.is_empty() {
                            out.push(RawUseImport {
                                module_path: module_path.to_string(),
                                raw_path: full.join("::"),
                                local_alias: alias,
                                is_glob: false,
                                line,
                            });
                        }
                    }
                    return;
                }
                segs.push(s.clone());
                *i += 1;
            }
            TokKind::ColonColon => {
                *i += 1;
            }
            TokKind::LBrace => {
                *i += 1;
                let mut new_prefix = prefix.to_vec();
                new_prefix.extend(segs);
                while *i < tokens.len() {
                    match tokens[*i].kind {
                        TokKind::RBrace => {
                            *i += 1;
                            return;
                        }
                        TokKind::Comma => {
                            *i += 1;
                        }
                        _ => {
                            parse_use_tree(tokens, i, &new_prefix, module_path, line, out);
                        }
                    }
                }
                return;
            }
            TokKind::Star | TokKind::Other('*') => {
                *i += 1;
                let mut full = prefix.to_vec();
                full.extend(segs);
                if !full.is_empty() {
                    out.push(RawUseImport {
                        module_path: module_path.to_string(),
                        raw_path: full.join("::"),
                        local_alias: "*".to_string(),
                        is_glob: true,
                        line,
                    });
                }
                return;
            }
            TokKind::Comma | TokKind::RBrace | TokKind::Semi => {
                break;
            }
            _ => {
                *i += 1;
            }
        }
    }

    if segs.is_empty() {
        return;
    }
    let mut full = prefix.to_vec();
    full.extend(segs);
    if full.last().map(String::as_str) == Some("self") {
        full.pop();
    }
    if full.is_empty() {
        return;
    }
    let local_alias = full.last().cloned().unwrap_or_default();
    out.push(RawUseImport {
        module_path: module_path.to_string(),
        raw_path: full.join("::"),
        local_alias,
        is_glob: false,
        line,
    });
}

fn normalize_type_name(tokens: &[Tok]) -> String {
    let mut angle = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut last_ident: Option<&str> = None;
    for tok in tokens {
        match &tok.kind {
            TokKind::LAngle => angle += 1,
            TokKind::RAngle => angle = angle.saturating_sub(1),
            TokKind::LParen => paren += 1,
            TokKind::RParen => paren = paren.saturating_sub(1),
            TokKind::LBracket => bracket += 1,
            TokKind::RBracket => bracket = bracket.saturating_sub(1),
            TokKind::Ident(s) if angle == 0 && paren == 0 && bracket == 0 => {
                last_ident = Some(s.as_str());
            }
            _ => {}
        }
    }
    last_ident.unwrap_or("_").to_string()
}

fn advance_to_item_end(tokens: &[Tok], i: &mut usize) -> bool {
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut angle = 0usize;
    while *i < tokens.len() {
        match tokens[*i].kind {
            TokKind::LParen => paren += 1,
            TokKind::RParen => paren = paren.saturating_sub(1),
            TokKind::LBracket => bracket += 1,
            TokKind::RBracket => bracket = bracket.saturating_sub(1),
            TokKind::LAngle => angle += 1,
            TokKind::RAngle => angle = angle.saturating_sub(1),
            TokKind::Semi if paren == 0 && bracket == 0 && angle == 0 => {
                *i += 1;
                return false;
            }
            TokKind::LBrace if paren == 0 && bracket == 0 && angle == 0 => {
                *i += 1;
                return true;
            }
            TokKind::RBrace if paren == 0 && bracket == 0 && angle == 0 => {
                return false;
            }
            _ => {}
        }
        *i += 1;
    }
    false
}

#[derive(Clone, Debug)]
struct BindingInfo {
    type_path: Option<String>,
    is_dyn: bool,
    is_generic: bool,
    trait_path: Option<String>,
}

fn is_auto_marker_trait(path: &str) -> bool {
    matches!(
        path,
        "Send" | "Sync" | "Sized" | "Unpin" | "Copy" | "Clone" | "Debug" | "Default"
    )
}

fn is_smart_pointer_wrapper(name: &str) -> bool {
    matches!(
        name,
        "Box"
            | "Arc"
            | "Rc"
            | "std::boxed::Box"
            | "std::sync::Arc"
            | "std::rc::Rc"
            | "alloc::boxed::Box"
            | "alloc::sync::Arc"
            | "alloc::rc::Rc"
            | "core::pin::Pin"
            | "Pin"
    )
}

fn extract_trait_bound_path(tokens: &[Tok]) -> Option<String> {
    let mut fallback: Option<String> = None;
    let mut angle = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut start = 0usize;
    let mut parts: Vec<&[Tok]> = Vec::new();
    for (idx, tok) in tokens.iter().enumerate() {
        match &tok.kind {
            TokKind::LAngle => angle += 1,
            TokKind::RAngle => angle = angle.saturating_sub(1),
            TokKind::LParen => paren += 1,
            TokKind::RParen => paren = paren.saturating_sub(1),
            TokKind::LBracket => bracket += 1,
            TokKind::RBracket => bracket = bracket.saturating_sub(1),
            TokKind::Other('+') if angle == 0 && paren == 0 && bracket == 0 => {
                if start < idx {
                    parts.push(&tokens[start..idx]);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < tokens.len() {
        parts.push(&tokens[start..]);
    }
    for part in parts {
        let mut p = part;
        if matches!(p.first().map(|t| &t.kind), Some(TokKind::Other('?'))) {
            continue;
        }
        if matches!(p.first().map(|t| &t.kind), Some(TokKind::Ident(s)) if s == "for") {
            let mut j = 1;
            if p.get(j).map(|t| &t.kind) == Some(&TokKind::LAngle) {
                skip_balanced(p, &mut j, &TokKind::LAngle, &TokKind::RAngle);
            }
            p = &p[j..];
        }
        if matches!(p.first().map(|t| &t.kind), Some(TokKind::Ident(s)) if s == "dyn" || s == "impl")
        {
            p = &p[1..];
        }
        let (path, is_non_nominal) = extract_type_path(p);
        if is_non_nominal || path.is_empty() {
            continue;
        }
        if is_auto_marker_trait(&path) {
            if fallback.is_none() {
                fallback = Some(path);
            }
            continue;
        }
        return Some(path);
    }
    fallback
}

fn find_inner_angles(tokens: &[Tok], open_idx: usize) -> Option<&[Tok]> {
    if tokens.get(open_idx).map(|t| &t.kind) != Some(&TokKind::LAngle) {
        return None;
    }
    let mut depth = 0usize;
    for (idx, tok) in tokens.iter().enumerate().skip(open_idx) {
        match tok.kind {
            TokKind::LAngle => depth += 1,
            TokKind::RAngle => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&tokens[open_idx + 1..idx]);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_type_annotation(
    tokens: &[Tok],
    generic_bounds: &[(String, String)],
    self_type: Option<&str>,
) -> Option<BindingInfo> {
    let mut idx = 0usize;
    while idx < tokens.len() {
        match &tokens[idx].kind {
            TokKind::Amp | TokKind::Star => idx += 1,
            TokKind::Ident(s) if s == "mut" || s == "const" => idx += 1,
            _ => break,
        }
    }
    let slice = &tokens[idx..];
    let first = slice.first()?;

    if let TokKind::Ident(kw) = &first.kind {
        if kw == "dyn" {
            let trait_path = extract_trait_bound_path(&slice[1..])?;
            return Some(BindingInfo {
                type_path: None,
                is_dyn: true,
                is_generic: false,
                trait_path: Some(trait_path),
            });
        }
        if kw == "impl" {
            let trait_path = extract_trait_bound_path(&slice[1..])?;
            return Some(BindingInfo {
                type_path: None,
                is_dyn: false,
                is_generic: true,
                trait_path: Some(trait_path),
            });
        }
    }

    let (raw_path, is_non_nominal) = extract_type_path(slice);
    if is_non_nominal || raw_path.is_empty() {
        return None;
    }

    // Check smart pointer wrappers (`Box<dyn Trait>`, `Arc<dyn Trait>`, `Rc<dyn Trait>`, `Box<Self>`)
    if is_smart_pointer_wrapper(&raw_path) {
        if let Some(angle_pos) = slice.iter().position(|t| t.kind == TokKind::LAngle) {
            if let Some(inner) = find_inner_angles(slice, angle_pos) {
                return parse_type_annotation(inner, generic_bounds, self_type);
            }
        }
        return None;
    }

    if raw_path == "Self" {
        return self_type.map(|tp| BindingInfo {
            type_path: Some(tp.to_string()),
            is_dyn: false,
            is_generic: false,
            trait_path: None,
        });
    }

    if !raw_path.contains("::") {
        if let Some((_, bound)) = generic_bounds.iter().find(|(gp, _)| gp == &raw_path) {
            return Some(BindingInfo {
                type_path: None,
                is_dyn: false,
                is_generic: true,
                trait_path: Some(bound.clone()),
            });
        }
    }

    Some(BindingInfo {
        type_path: Some(raw_path),
        is_dyn: false,
        is_generic: false,
        trait_path: None,
    })
}

fn parse_bound_clauses(tokens: &[Tok], out: &mut Vec<(String, String)>) {
    let mut angle = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut start = 0usize;
    let mut clauses: Vec<&[Tok]> = Vec::new();
    for (idx, tok) in tokens.iter().enumerate() {
        match tok.kind {
            TokKind::LAngle => angle += 1,
            TokKind::RAngle => angle = angle.saturating_sub(1),
            TokKind::LParen => paren += 1,
            TokKind::RParen => paren = paren.saturating_sub(1),
            TokKind::LBracket => bracket += 1,
            TokKind::RBracket => bracket = bracket.saturating_sub(1),
            TokKind::Comma if angle == 0 && paren == 0 && bracket == 0 => {
                if start < idx {
                    clauses.push(&tokens[start..idx]);
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < tokens.len() {
        clauses.push(&tokens[start..]);
    }
    for clause in clauses {
        let Some(TokKind::Ident(param_name)) = clause.first().map(|t| &t.kind) else {
            continue;
        };
        if param_name == "const" || param_name == "Self" {
            continue;
        }
        let Some(colon_pos) = clause.iter().position(|t| t.kind == TokKind::Colon) else {
            continue;
        };
        if colon_pos != 1 {
            continue;
        }
        if let Some(bound_path) = extract_trait_bound_path(&clause[colon_pos + 1..]) {
            out.push((param_name.clone(), bound_path));
        }
    }
}

fn parse_fn_sig_bindings(
    sig_tokens: &[Tok],
    self_type: Option<&str>,
) -> std::collections::HashMap<String, BindingInfo> {
    let mut generic_bounds: Vec<(String, String)> = Vec::new();
    let mut idx = 0usize;
    if sig_tokens.get(idx).map(|t| &t.kind) == Some(&TokKind::LAngle) {
        if let Some(inner) = find_inner_angles(sig_tokens, idx) {
            parse_bound_clauses(inner, &mut generic_bounds);
            idx += inner.len() + 2;
        }
    }

    let mut params_slice: &[Tok] = &[];
    if sig_tokens.get(idx).map(|t| &t.kind) == Some(&TokKind::LParen) {
        let p_start = idx + 1;
        let mut depth = 0usize;
        let mut p_end = p_start;
        while idx < sig_tokens.len() {
            match sig_tokens[idx].kind {
                TokKind::LParen => depth += 1,
                TokKind::RParen => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        p_end = idx;
                        idx += 1;
                        break;
                    }
                }
                _ => {}
            }
            idx += 1;
        }
        params_slice = &sig_tokens[p_start..p_end];
    }

    // Parse optional `where` clause after parameter list
    let mut angle = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    while idx < sig_tokens.len() {
        match &sig_tokens[idx].kind {
            TokKind::LAngle => angle += 1,
            TokKind::RAngle => angle = angle.saturating_sub(1),
            TokKind::LParen => paren += 1,
            TokKind::RParen => paren = paren.saturating_sub(1),
            TokKind::LBracket => bracket += 1,
            TokKind::RBracket => bracket = bracket.saturating_sub(1),
            TokKind::Ident(s) if s == "where" && angle == 0 && paren == 0 && bracket == 0 => {
                parse_bound_clauses(&sig_tokens[idx + 1..], &mut generic_bounds);
                break;
            }
            _ => {}
        }
        idx += 1;
    }

    let mut bindings = std::collections::HashMap::new();
    if let Some(tp) = self_type {
        bindings.insert(
            "self".to_string(),
            BindingInfo {
                type_path: Some(tp.to_string()),
                is_dyn: false,
                is_generic: false,
                trait_path: None,
            },
        );
    }

    // Split parameter list on top-level commas
    let mut a = 0usize;
    let mut p = 0usize;
    let mut br = 0usize;
    let mut start = 0usize;
    let mut params: Vec<&[Tok]> = Vec::new();
    for (pi, tok) in params_slice.iter().enumerate() {
        match tok.kind {
            TokKind::LAngle => a += 1,
            TokKind::RAngle => a = a.saturating_sub(1),
            TokKind::LParen => p += 1,
            TokKind::RParen => p = p.saturating_sub(1),
            TokKind::LBracket => br += 1,
            TokKind::RBracket => br = br.saturating_sub(1),
            TokKind::Comma if a == 0 && p == 0 && br == 0 => {
                if start < pi {
                    params.push(&params_slice[start..pi]);
                }
                start = pi + 1;
            }
            _ => {}
        }
    }
    if start < params_slice.len() {
        params.push(&params_slice[start..]);
    }

    for param in params {
        let mut pi = 0usize;
        while pi < param.len() {
            match &param[pi].kind {
                TokKind::Amp => pi += 1,
                TokKind::Ident(s) if s == "mut" => pi += 1,
                _ => break,
            }
        }
        let Some(TokKind::Ident(pname)) = param.get(pi).map(|t| &t.kind) else {
            continue;
        };
        if pname == "self" {
            if param.get(pi + 1).map(|t| &t.kind) == Some(&TokKind::Colon) {
                if let Some(info) =
                    parse_type_annotation(&param[pi + 2..], &generic_bounds, self_type)
                {
                    bindings.insert("self".to_string(), info);
                }
            }
            continue;
        }
        if param.get(pi + 1).map(|t| &t.kind) == Some(&TokKind::Colon) {
            if let Some(info) = parse_type_annotation(&param[pi + 2..], &generic_bounds, self_type)
            {
                bindings.insert(pname.clone(), info);
            }
        }
    }

    bindings
}

fn is_call_after(tokens: &[Tok], idx: usize) -> bool {
    match tokens.get(idx).map(|t| &t.kind) {
        Some(TokKind::LParen) => true,
        Some(TokKind::ColonColon) => {
            if tokens.get(idx + 1).map(|t| &t.kind) == Some(&TokKind::LAngle) {
                let mut k = idx + 1;
                let mut depth = 0usize;
                while k < tokens.len() {
                    match tokens[k].kind {
                        TokKind::LAngle => depth += 1,
                        TokKind::RAngle => {
                            depth = depth.saturating_sub(1);
                            k += 1;
                            if depth == 0 {
                                return tokens.get(k).map(|t| &t.kind) == Some(&TokKind::LParen);
                            }
                            continue;
                        }
                        TokKind::Semi | TokKind::LBrace => return false,
                        _ => {}
                    }
                    k += 1;
                }
            }
            false
        }
        _ => false,
    }
}

fn is_nominal_type_segs(segs: &[&str], _saw_leading_cc: bool) -> bool {
    let Some(last) = segs.last() else {
        return false;
    };
    if *last == "Self" {
        return true;
    }
    last.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_uppercase())
}

fn resolve_self_in_type_path(path: String, self_type: Option<&str>) -> String {
    if path == "Self" {
        if let Some(tp) = self_type {
            return tp.to_string();
        }
    }
    path
}

fn try_extract_let_ctor_type(rhs: &[Tok], self_type: Option<&str>) -> Option<String> {
    let mut k = 0usize;
    let mut saw_leading_cc = false;
    if rhs.get(k).map(|t| &t.kind) == Some(&TokKind::ColonColon) {
        saw_leading_cc = true;
        k += 1;
    }
    let mut segs: Vec<&str> = Vec::new();
    while k < rhs.len() {
        match &rhs[k].kind {
            TokKind::Ident(s) => {
                segs.push(s.as_str());
                k += 1;
                if rhs.get(k).map(|t| &t.kind) == Some(&TokKind::ColonColon) {
                    if rhs.get(k + 1).map(|t| &t.kind) == Some(&TokKind::LAngle) {
                        break;
                    }
                    if matches!(rhs.get(k + 1).map(|t| &t.kind), Some(TokKind::Ident(_))) {
                        k += 1;
                        continue;
                    }
                }
                break;
            }
            _ => break,
        }
    }
    if segs.len() < 2 || !is_call_after(rhs, k) {
        return None;
    }
    let type_segs = &segs[..segs.len() - 1];
    if !is_nominal_type_segs(type_segs, saw_leading_cc) {
        return None;
    }
    let raw = if saw_leading_cc {
        format!("::{}", type_segs.join("::"))
    } else {
        type_segs.join("::")
    };
    Some(resolve_self_in_type_path(raw, self_type))
}

fn extract_fn_body_calls(
    sig_tokens: &[Tok],
    body_tokens: &[Tok],
    caller_sym_local: usize,
    module_path: &str,
    self_type: Option<&str>,
    out: &mut Vec<RawCallSite>,
) {
    let mut bindings = parse_fn_sig_bindings(sig_tokens, self_type);
    let generic_bounds: Vec<(String, String)> = Vec::new();

    let mut j = 0usize;
    while j < body_tokens.len() {
        // Skip nested `fn` bodies inside `FnBody` (consistent with Phase 1).
        if matches!(&body_tokens[j].kind, TokKind::Ident(s) if s == "fn") {
            let prev = j
                .checked_sub(1)
                .and_then(|p| body_tokens.get(p))
                .map(|t| &t.kind);
            if !matches!(prev, Some(TokKind::Dot | TokKind::ColonColon)) {
                j += 1;
                if matches!(body_tokens.get(j).map(|t| &t.kind), Some(TokKind::Ident(_))) {
                    j += 1;
                    if advance_to_item_end(body_tokens, &mut j) {
                        let mut depth = 1usize;
                        while j < body_tokens.len() && depth > 0 {
                            match body_tokens[j].kind {
                                TokKind::LBrace => depth += 1,
                                TokKind::RBrace => depth -= 1,
                                _ => {}
                            }
                            j += 1;
                        }
                    }
                    continue;
                }
            }
        }

        // Local `let` bindings
        if matches!(&body_tokens[j].kind, TokKind::Ident(s) if s == "let") {
            let mut k = j + 1;
            if matches!(body_tokens.get(k).map(|t| &t.kind), Some(TokKind::Ident(s)) if s == "mut")
            {
                k += 1;
            }
            if let Some(TokKind::Ident(var_name)) = body_tokens.get(k).map(|t| &t.kind) {
                let var_name = var_name.clone();
                if var_name != "_" {
                    k += 1;
                    if body_tokens.get(k).map(|t| &t.kind) == Some(&TokKind::Colon) {
                        let t_start = k + 1;
                        let mut t_end = t_start;
                        let (mut a, mut p, mut br) = (0usize, 0usize, 0usize);
                        while t_end < body_tokens.len() {
                            match body_tokens[t_end].kind {
                                TokKind::LAngle => a += 1,
                                TokKind::RAngle => a = a.saturating_sub(1),
                                TokKind::LParen => p += 1,
                                TokKind::RParen => p = p.saturating_sub(1),
                                TokKind::LBracket => br += 1,
                                TokKind::RBracket => br = br.saturating_sub(1),
                                TokKind::Eq | TokKind::Semi if a == 0 && p == 0 && br == 0 => break,
                                _ => {}
                            }
                            t_end += 1;
                        }
                        if let Some(info) = parse_type_annotation(
                            &body_tokens[t_start..t_end],
                            &generic_bounds,
                            self_type,
                        ) {
                            bindings.insert(var_name, info);
                        }
                        j += 1;
                        continue;
                    } else if body_tokens.get(k).map(|t| &t.kind) == Some(&TokKind::Eq) {
                        let rhs_start = k + 1;
                        let mut rhs_end = rhs_start;
                        let (mut a, mut p, mut br, mut bc) = (0usize, 0usize, 0usize, 0usize);
                        while rhs_end < body_tokens.len() {
                            match body_tokens[rhs_end].kind {
                                TokKind::LAngle => a += 1,
                                TokKind::RAngle => a = a.saturating_sub(1),
                                TokKind::LParen => p += 1,
                                TokKind::RParen => p = p.saturating_sub(1),
                                TokKind::LBracket => br += 1,
                                TokKind::RBracket => br = br.saturating_sub(1),
                                TokKind::LBrace => bc += 1,
                                TokKind::RBrace => bc = bc.saturating_sub(1),
                                TokKind::Semi if a == 0 && p == 0 && br == 0 && bc == 0 => break,
                                _ => {}
                            }
                            rhs_end += 1;
                        }
                        let rhs = &body_tokens[rhs_start..rhs_end];
                        if rhs.len() == 1
                            && matches!(&rhs[0].kind, TokKind::Ident(s) if s == "self")
                        {
                            if let Some(self_info) = bindings.get("self").cloned() {
                                bindings.insert(var_name, self_info);
                            }
                        } else if let Some(ctor_type) = try_extract_let_ctor_type(rhs, self_type) {
                            bindings.insert(
                                var_name,
                                BindingInfo {
                                    type_path: Some(ctor_type),
                                    is_dyn: false,
                                    is_generic: false,
                                    trait_path: None,
                                },
                            );
                        } else {
                            bindings.remove(&var_name);
                        }
                        j += 1;
                        continue;
                    }
                }
            }
        }

        // 1. `<Type as Trait>::method(`
        if body_tokens[j].kind == TokKind::LAngle {
            let mut depth = 0usize;
            let mut close_pos = None;
            let mut as_pos = None;
            let mut k = j;
            while k < body_tokens.len() {
                match &body_tokens[k].kind {
                    TokKind::LAngle => depth += 1,
                    TokKind::RAngle => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            close_pos = Some(k);
                            break;
                        }
                    }
                    TokKind::Ident(s) if s == "as" && depth == 1 && as_pos.is_none() => {
                        as_pos = Some(k);
                    }
                    TokKind::Semi | TokKind::LBrace | TokKind::RBrace => break,
                    _ => {}
                }
                k += 1;
            }
            if let (Some(ap), Some(cp)) = (as_pos, close_pos) {
                if body_tokens.get(cp + 1).map(|t| &t.kind) == Some(&TokKind::ColonColon) {
                    if let Some(TokKind::Ident(method_name)) =
                        body_tokens.get(cp + 2).map(|t| &t.kind)
                    {
                        if is_call_after(body_tokens, cp + 3) {
                            let (mut type_path, type_non_nom) =
                                extract_type_path(&body_tokens[j + 1..ap]);
                            let (trait_path, trait_non_nom) =
                                extract_type_path(&body_tokens[ap + 1..cp]);
                            if !type_non_nom
                                && !trait_non_nom
                                && !type_path.is_empty()
                                && !trait_path.is_empty()
                            {
                                type_path = resolve_self_in_type_path(type_path, self_type);
                                out.push(RawCallSite {
                                    caller_sym_local,
                                    module_path: module_path.to_string(),
                                    kind: RawCallKind::UfcsTrait,
                                    receiver_expr: format!("<{type_path} as {trait_path}>"),
                                    receiver_type_path: Some(type_path),
                                    receiver_is_dyn: false,
                                    receiver_is_generic: false,
                                    trait_path: Some(trait_path),
                                    method_name: method_name.clone(),
                                    line: body_tokens[cp + 2].line,
                                });
                            }
                            j = cp + 3;
                            continue;
                        }
                    }
                }
            }
        }

        // 2. `ident.method(`
        if let TokKind::Ident(recv) = &body_tokens[j].kind {
            let prev = j
                .checked_sub(1)
                .and_then(|p| body_tokens.get(p))
                .map(|t| &t.kind);
            if !matches!(prev, Some(TokKind::Dot | TokKind::ColonColon))
                && body_tokens.get(j + 1).map(|t| &t.kind) == Some(&TokKind::Dot)
            {
                if let Some(TokKind::Ident(method_name)) = body_tokens.get(j + 2).map(|t| &t.kind) {
                    if is_call_after(body_tokens, j + 3) {
                        let line = body_tokens[j + 2].line;
                        if let Some(info) = bindings.get(recv) {
                            out.push(RawCallSite {
                                caller_sym_local,
                                module_path: module_path.to_string(),
                                kind: RawCallKind::MethodCall,
                                receiver_expr: recv.clone(),
                                receiver_type_path: info.type_path.clone(),
                                receiver_is_dyn: info.is_dyn,
                                receiver_is_generic: info.is_generic,
                                trait_path: info.trait_path.clone(),
                                method_name: method_name.clone(),
                                line,
                            });
                        } else {
                            out.push(RawCallSite {
                                caller_sym_local,
                                module_path: module_path.to_string(),
                                kind: RawCallKind::MethodCall,
                                receiver_expr: recv.clone(),
                                receiver_type_path: None,
                                receiver_is_dyn: false,
                                receiver_is_generic: false,
                                trait_path: None,
                                method_name: method_name.clone(),
                                line,
                            });
                        }
                        j += 3;
                        continue;
                    }
                }
            }
        }

        // 3. `[::]Type::method(`
        let starts_path = matches!(
            &body_tokens[j].kind,
            TokKind::Ident(_) | TokKind::ColonColon
        );
        if starts_path {
            let prev = j
                .checked_sub(1)
                .and_then(|p| body_tokens.get(p))
                .map(|t| &t.kind);
            if !matches!(
                prev,
                Some(TokKind::Ident(_) | TokKind::ColonColon | TokKind::Dot | TokKind::RAngle)
            ) {
                let mut k = j;
                let mut saw_leading_cc = false;
                if body_tokens.get(k).map(|t| &t.kind) == Some(&TokKind::ColonColon) {
                    saw_leading_cc = true;
                    k += 1;
                }
                let mut segs: Vec<&str> = Vec::new();
                while k < body_tokens.len() {
                    match &body_tokens[k].kind {
                        TokKind::Ident(s) => {
                            segs.push(s.as_str());
                            k += 1;
                            if body_tokens.get(k).map(|t| &t.kind) == Some(&TokKind::ColonColon) {
                                if body_tokens.get(k + 1).map(|t| &t.kind) == Some(&TokKind::LAngle)
                                {
                                    break;
                                }
                                if matches!(
                                    body_tokens.get(k + 1).map(|t| &t.kind),
                                    Some(TokKind::Ident(_))
                                ) {
                                    k += 1;
                                    continue;
                                }
                            }
                            break;
                        }
                        _ => break,
                    }
                }
                if segs.len() >= 2 && is_call_after(body_tokens, k) {
                    let method_name = segs[segs.len() - 1];
                    let type_segs = &segs[..segs.len() - 1];
                    if is_nominal_type_segs(type_segs, saw_leading_cc) {
                        let raw_type = if saw_leading_cc {
                            format!("::{}", type_segs.join("::"))
                        } else {
                            type_segs.join("::")
                        };
                        let type_path = resolve_self_in_type_path(raw_type, self_type);
                        out.push(RawCallSite {
                            caller_sym_local,
                            module_path: module_path.to_string(),
                            kind: RawCallKind::UfcsType,
                            receiver_expr: type_path.clone(),
                            receiver_type_path: Some(type_path),
                            receiver_is_dyn: false,
                            receiver_is_generic: false,
                            trait_path: None,
                            method_name: method_name.to_string(),
                            line: body_tokens[k.saturating_sub(1)].line,
                        });
                        j = k;
                        continue;
                    }
                }
            }
        }

        j += 1;
    }
}

#[derive(Clone, Debug)]
enum ScopeKind {
    Module {
        module_path: String,
        owner_local: usize,
    },
    Trait {
        owner_local: usize,
    },
    Impl {
        owner_local: usize,
        target_path: Option<String>,
    },
    TraitImpl {
        owner_local: usize,
        target_path: Option<String>,
    },
    TypeBlock,
    FnBody,
    OtherBlock,
}

fn current_module_info(scopes: &[ScopeKind]) -> (String, Option<usize>) {
    for s in scopes.iter().rev() {
        if let ScopeKind::Module {
            module_path,
            owner_local,
        } = s
        {
            return (module_path.clone(), Some(*owner_local));
        }
    }
    ("crate".to_string(), None)
}

pub fn extract_rust_symbols(rel_path: &str, content: &str) -> Vec<RawSymbol> {
    extract_rust_file(rel_path, content).symbols
}

pub fn extract_rust_file(rel_path: &str, content: &str) -> RawRustFile {
    let tokens = tokenize(content);
    let base_mod = base_module_path(rel_path);
    let root_name = base_mod.rsplit("::").next().unwrap_or("crate").to_string();

    let mut out = Vec::new();
    let mut imports = Vec::new();
    let mut impl_headers = Vec::new();
    let mut call_sites = Vec::new();
    out.push(RawSymbol {
        module_path: base_mod.clone(),
        owner_local: None,
        name: root_name,
        kind: SemanticSymbolKind::Module,
        declaration_start: 1,
        flags: 0,
    });

    let mut scopes: Vec<ScopeKind> = vec![ScopeKind::Module {
        module_path: base_mod,
        owner_local: 0,
    }];

    let mut i = 0usize;
    while i < tokens.len() {
        // Inside FnBody or TypeBlock or OtherBlock: only track braces.
        let in_skip_scope = matches!(
            scopes.last(),
            Some(ScopeKind::FnBody | ScopeKind::TypeBlock | ScopeKind::OtherBlock)
        );
        if in_skip_scope {
            match tokens[i].kind {
                TokKind::LBrace => {
                    scopes.push(ScopeKind::OtherBlock);
                    i += 1;
                }
                TokKind::RBrace => {
                    if scopes.len() > 1 {
                        scopes.pop();
                    }
                    i += 1;
                }
                _ => {
                    i += 1;
                }
            }
            continue;
        }

        // Skip attributes: `#[...]` and `#![...]`
        if tokens[i].kind == TokKind::Hash {
            i += 1;
            if tokens.get(i).map(|t| &t.kind) == Some(&TokKind::Bang) {
                i += 1;
            }
            skip_balanced(&tokens, &mut i, &TokKind::LBracket, &TokKind::RBracket);
            continue;
        }

        match &tokens[i].kind {
            TokKind::LBrace => {
                scopes.push(ScopeKind::OtherBlock);
                i += 1;
                continue;
            }
            TokKind::RBrace => {
                if scopes.len() > 1 {
                    scopes.pop();
                }
                i += 1;
                continue;
            }
            TokKind::Semi => {
                i += 1;
                continue;
            }
            _ => {}
        }

        // Skip declaration modifiers: pub(...), async, unsafe, default, extern, const (before fn/unsafe)
        let mut modified = false;
        while let Some(TokKind::Ident(kw)) = tokens.get(i).map(|t| &t.kind) {
            match kw.as_str() {
                "pub" => {
                    i += 1;
                    if tokens.get(i).map(|t| &t.kind) == Some(&TokKind::LParen) {
                        skip_balanced(&tokens, &mut i, &TokKind::LParen, &TokKind::RParen);
                    }
                    modified = true;
                }
                "async" | "unsafe" | "default" => {
                    i += 1;
                    modified = true;
                }
                "extern" => {
                    i += 1;
                    // If `extern crate ...;`, skip to `;`
                    if matches!(
                        tokens.get(i).map(|t| &t.kind),
                        Some(TokKind::Ident(s)) if s == "crate"
                    ) {
                        let _ = advance_to_item_end(&tokens, &mut i);
                        modified = true;
                        break;
                    }
                    modified = true;
                }
                "const" => {
                    let next_is_fn_or_unsafe = matches!(
                        tokens.get(i + 1).map(|t| &t.kind),
                        Some(TokKind::Ident(s)) if s == "fn" || s == "unsafe"
                    );
                    if next_is_fn_or_unsafe {
                        i += 1;
                        modified = true;
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }
        let _ = modified;

        let Some(tok) = tokens.get(i) else {
            break;
        };
        let TokKind::Ident(kw) = &tok.kind else {
            if tok.kind == TokKind::LBrace {
                scopes.push(ScopeKind::OtherBlock);
            } else if tok.kind == TokKind::RBrace && scopes.len() > 1 {
                scopes.pop();
            }
            i += 1;
            continue;
        };
        let kw_line = tok.line;
        let kw = kw.clone();

        let (cur_mod, cur_mod_owner) = current_module_info(&scopes);
        let top_scope = scopes.last().cloned();

        match kw.as_str() {
            "use" => {
                i += 1;
                let use_start = i;
                let mut brace_depth = 0usize;
                while i < tokens.len() {
                    match tokens[i].kind {
                        TokKind::LBrace => {
                            brace_depth += 1;
                            i += 1;
                        }
                        TokKind::RBrace => {
                            if brace_depth == 0 {
                                break;
                            }
                            brace_depth -= 1;
                            i += 1;
                        }
                        TokKind::Semi if brace_depth == 0 => {
                            i += 1;
                            break;
                        }
                        _ => {
                            i += 1;
                        }
                    }
                }
                let mut ui = use_start;
                let use_end = i.min(tokens.len());
                if ui < use_end {
                    parse_use_tree(
                        &tokens[..use_end],
                        &mut ui,
                        &[],
                        &cur_mod,
                        kw_line,
                        &mut imports,
                    );
                }
            }
            "mod" => {
                i += 1;
                let Some(TokKind::Ident(name)) = tokens.get(i).map(|t| &t.kind) else {
                    continue;
                };
                let name = name.clone();
                i += 1;
                let has_body = advance_to_item_end(&tokens, &mut i);
                let idx = out.len();
                let flags = if has_body { 0 } else { SYM_FLAG_DECL_ONLY };
                out.push(RawSymbol {
                    module_path: cur_mod.clone(),
                    owner_local: cur_mod_owner,
                    name: name.clone(),
                    kind: SemanticSymbolKind::Module,
                    declaration_start: kw_line,
                    flags,
                });
                if has_body {
                    let child_mod = format!("{cur_mod}::{name}");
                    scopes.push(ScopeKind::Module {
                        module_path: child_mod,
                        owner_local: idx,
                    });
                }
            }
            "struct" | "enum" => {
                if !matches!(top_scope, Some(ScopeKind::Module { .. })) {
                    i += 1;
                    continue;
                }
                i += 1;
                let Some(TokKind::Ident(name)) = tokens.get(i).map(|t| &t.kind) else {
                    continue;
                };
                let name = name.clone();
                i += 1;
                let kind = if kw == "struct" {
                    SemanticSymbolKind::Struct
                } else {
                    SemanticSymbolKind::Enum
                };
                let has_body = advance_to_item_end(&tokens, &mut i);
                out.push(RawSymbol {
                    module_path: cur_mod,
                    owner_local: cur_mod_owner,
                    name,
                    kind,
                    declaration_start: kw_line,
                    flags: 0,
                });
                if has_body {
                    scopes.push(ScopeKind::TypeBlock);
                }
            }
            "trait" => {
                if !matches!(top_scope, Some(ScopeKind::Module { .. })) {
                    i += 1;
                    continue;
                }
                i += 1;
                let Some(TokKind::Ident(name)) = tokens.get(i).map(|t| &t.kind) else {
                    continue;
                };
                let name = name.clone();
                i += 1;
                let has_body = advance_to_item_end(&tokens, &mut i);
                let idx = out.len();
                out.push(RawSymbol {
                    module_path: cur_mod,
                    owner_local: cur_mod_owner,
                    name,
                    kind: SemanticSymbolKind::Trait,
                    declaration_start: kw_line,
                    flags: if has_body { 0 } else { SYM_FLAG_DECL_ONLY },
                });
                if has_body {
                    scopes.push(ScopeKind::Trait { owner_local: idx });
                }
            }
            "type" => {
                i += 1;
                let Some(TokKind::Ident(name)) = tokens.get(i).map(|t| &t.kind) else {
                    continue;
                };
                let name = name.clone();
                i += 1;
                let _ = advance_to_item_end(&tokens, &mut i);
                let owner = match &top_scope {
                    Some(ScopeKind::Trait { owner_local })
                    | Some(ScopeKind::Impl { owner_local, .. })
                    | Some(ScopeKind::TraitImpl { owner_local, .. }) => Some(*owner_local),
                    _ => cur_mod_owner,
                };
                out.push(RawSymbol {
                    module_path: cur_mod,
                    owner_local: owner,
                    name,
                    kind: SemanticSymbolKind::TypeAlias,
                    declaration_start: kw_line,
                    flags: 0,
                });
            }
            "const" => {
                i += 1;
                let Some(TokKind::Ident(name)) = tokens.get(i).map(|t| &t.kind) else {
                    continue;
                };
                if name == "_" {
                    let has_body = advance_to_item_end(&tokens, &mut i);
                    if has_body {
                        scopes.push(ScopeKind::OtherBlock);
                    }
                    continue;
                }
                let name = name.clone();
                i += 1;
                let has_body = advance_to_item_end(&tokens, &mut i);
                let owner = match &top_scope {
                    Some(ScopeKind::Trait { owner_local })
                    | Some(ScopeKind::Impl { owner_local, .. })
                    | Some(ScopeKind::TraitImpl { owner_local, .. }) => Some(*owner_local),
                    _ => cur_mod_owner,
                };
                out.push(RawSymbol {
                    module_path: cur_mod,
                    owner_local: owner,
                    name,
                    kind: SemanticSymbolKind::Const,
                    declaration_start: kw_line,
                    flags: 0,
                });
                if has_body {
                    scopes.push(ScopeKind::OtherBlock);
                }
            }
            "static" => {
                i += 1;
                if matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Ident(s)) if s == "mut") {
                    i += 1;
                }
                let Some(TokKind::Ident(name)) = tokens.get(i).map(|t| &t.kind) else {
                    continue;
                };
                let name = name.clone();
                i += 1;
                let has_body = advance_to_item_end(&tokens, &mut i);
                out.push(RawSymbol {
                    module_path: cur_mod,
                    owner_local: cur_mod_owner,
                    name,
                    kind: SemanticSymbolKind::Static,
                    declaration_start: kw_line,
                    flags: 0,
                });
                if has_body {
                    scopes.push(ScopeKind::OtherBlock);
                }
            }
            "macro_rules" => {
                i += 1;
                if tokens.get(i).map(|t| &t.kind) != Some(&TokKind::Bang) {
                    continue;
                }
                i += 1;
                let Some(TokKind::Ident(name)) = tokens.get(i).map(|t| &t.kind) else {
                    continue;
                };
                let name = name.clone();
                i += 1;
                out.push(RawSymbol {
                    module_path: cur_mod,
                    owner_local: cur_mod_owner,
                    name,
                    kind: SemanticSymbolKind::Macro,
                    declaration_start: kw_line,
                    flags: 0,
                });
                match tokens.get(i).map(|t| &t.kind) {
                    Some(TokKind::LBrace) => {
                        skip_balanced(&tokens, &mut i, &TokKind::LBrace, &TokKind::RBrace);
                    }
                    Some(TokKind::LParen) => {
                        skip_balanced(&tokens, &mut i, &TokKind::LParen, &TokKind::RParen);
                        if tokens.get(i).map(|t| &t.kind) == Some(&TokKind::Semi) {
                            i += 1;
                        }
                    }
                    Some(TokKind::LBracket) => {
                        skip_balanced(&tokens, &mut i, &TokKind::LBracket, &TokKind::RBracket);
                        if tokens.get(i).map(|t| &t.kind) == Some(&TokKind::Semi) {
                            i += 1;
                        }
                    }
                    _ => {
                        let _ = advance_to_item_end(&tokens, &mut i);
                    }
                }
            }
            "impl" => {
                if !matches!(top_scope, Some(ScopeKind::Module { .. })) {
                    i += 1;
                    continue;
                }
                i += 1;
                // Skip optional `const` or parse generic params `impl<T: ...>`
                if matches!(tokens.get(i).map(|t| &t.kind), Some(TokKind::Ident(s)) if s == "const")
                {
                    i += 1;
                }
                let (generic_params, mut has_generic_bounds) =
                    if tokens.get(i).map(|t| &t.kind) == Some(&TokKind::LAngle) {
                        parse_impl_generic_params(&tokens, &mut i)
                    } else {
                        (Vec::new(), false)
                    };
                // Collect header tokens until top-level `{` or `where`
                let header_start = i;
                let mut header_end = i;
                let mut saw_where = false;
                let mut angle = 0usize;
                let mut paren = 0usize;
                let mut bracket = 0usize;
                let mut has_body = false;
                while i < tokens.len() {
                    match &tokens[i].kind {
                        TokKind::LAngle => angle += 1,
                        TokKind::RAngle => angle = angle.saturating_sub(1),
                        TokKind::LParen => paren += 1,
                        TokKind::RParen => paren = paren.saturating_sub(1),
                        TokKind::LBracket => bracket += 1,
                        TokKind::RBracket => bracket = bracket.saturating_sub(1),
                        TokKind::Ident(s)
                            if s == "where" && angle == 0 && paren == 0 && bracket == 0 =>
                        {
                            if !saw_where {
                                header_end = i;
                                saw_where = true;
                                has_generic_bounds = true;
                            }
                        }
                        TokKind::LBrace if angle == 0 && paren == 0 && bracket == 0 => {
                            if !saw_where {
                                header_end = i;
                            }
                            i += 1;
                            has_body = true;
                            break;
                        }
                        TokKind::Semi if angle == 0 && paren == 0 && bracket == 0 => {
                            if !saw_where {
                                header_end = i;
                            }
                            i += 1;
                            break;
                        }
                        _ => {}
                    }
                    i += 1;
                }
                let header = &tokens[header_start..header_end];
                // Find top-level `for` inside header
                let mut for_pos = None;
                let (mut a, mut p, mut br) = (0usize, 0usize, 0usize);
                for (hi, ht) in header.iter().enumerate() {
                    match &ht.kind {
                        TokKind::LAngle => a += 1,
                        TokKind::RAngle => a = a.saturating_sub(1),
                        TokKind::LParen => p += 1,
                        TokKind::RParen => p = p.saturating_sub(1),
                        TokKind::LBracket => br += 1,
                        TokKind::RBracket => br = br.saturating_sub(1),
                        TokKind::Ident(s) if s == "for" && a == 0 && p == 0 && br == 0 => {
                            for_pos = Some(hi);
                            break;
                        }
                        _ => {}
                    }
                }
                let idx = out.len();
                if let Some(fp) = for_pos {
                    let raw_trait_slice = &header[..fp];
                    let is_negative_impl =
                        raw_trait_slice.first().map(|t| &t.kind) == Some(&TokKind::Bang);
                    let trait_slice = if is_negative_impl {
                        &raw_trait_slice[1..]
                    } else {
                        raw_trait_slice
                    };
                    let self_slice = &header[fp + 1..];
                    let trait_name = normalize_type_name(trait_slice);
                    let self_name = normalize_type_name(self_slice);
                    let (mut trait_path, _) = extract_type_path(trait_slice);
                    if is_negative_impl && !trait_path.is_empty() {
                        trait_path = format!("!{trait_path}");
                    }
                    let (target_path, target_is_non_nominal) = extract_type_path(self_slice);
                    let target_is_generic_param = !target_is_non_nominal
                        && !target_path.contains("::")
                        && generic_params.iter().any(|gp| gp == &target_path);

                    let self_target_opt = (!target_is_non_nominal
                        && !target_is_generic_param
                        && !target_path.is_empty())
                    .then(|| target_path.clone());
                    impl_headers.push(RawImplHeader {
                        impl_sym_local: idx,
                        module_path: cur_mod.clone(),
                        is_trait_impl: true,
                        target_path,
                        target_is_generic_param,
                        target_is_non_nominal,
                        trait_path: if trait_path.is_empty() {
                            None
                        } else {
                            Some(trait_path)
                        },
                        has_generic_bounds,
                        line: kw_line,
                    });
                    out.push(RawSymbol {
                        module_path: cur_mod,
                        owner_local: cur_mod_owner,
                        name: format!("<{self_name} as {trait_name}>"),
                        kind: SemanticSymbolKind::TraitImpl,
                        declaration_start: kw_line,
                        flags: SYM_FLAG_IS_TRAIT_IMPL,
                    });
                    if has_body {
                        scopes.push(ScopeKind::TraitImpl {
                            owner_local: idx,
                            target_path: self_target_opt,
                        });
                    }
                } else {
                    let self_name = normalize_type_name(header);
                    let (target_path, target_is_non_nominal) = extract_type_path(header);
                    let target_is_generic_param = !target_is_non_nominal
                        && !target_path.contains("::")
                        && generic_params.iter().any(|gp| gp == &target_path);

                    let self_target_opt = (!target_is_non_nominal
                        && !target_is_generic_param
                        && !target_path.is_empty())
                    .then(|| target_path.clone());
                    impl_headers.push(RawImplHeader {
                        impl_sym_local: idx,
                        module_path: cur_mod.clone(),
                        is_trait_impl: false,
                        target_path,
                        target_is_generic_param,
                        target_is_non_nominal,
                        trait_path: None,
                        has_generic_bounds,
                        line: kw_line,
                    });
                    out.push(RawSymbol {
                        module_path: cur_mod,
                        owner_local: cur_mod_owner,
                        name: self_name,
                        kind: SemanticSymbolKind::Impl,
                        declaration_start: kw_line,
                        flags: SYM_FLAG_IS_IMPL,
                    });
                    if has_body {
                        scopes.push(ScopeKind::Impl {
                            owner_local: idx,
                            target_path: self_target_opt,
                        });
                    }
                }
            }
            "fn" => {
                i += 1;
                let Some(TokKind::Ident(name)) = tokens.get(i).map(|t| &t.kind) else {
                    continue;
                };
                let name = name.clone();
                i += 1;
                let sig_start = i;
                let has_body = advance_to_item_end(&tokens, &mut i);
                let sig_end = if has_body {
                    i.saturating_sub(1)
                } else {
                    i.min(tokens.len())
                };
                let (kind, owner, flags) = match &top_scope {
                    Some(ScopeKind::Trait { owner_local }) => (
                        SemanticSymbolKind::TraitMethod,
                        Some(*owner_local),
                        if has_body {
                            SYM_FLAG_HAS_DEFAULT_BODY
                        } else {
                            SYM_FLAG_DECL_ONLY
                        },
                    ),
                    Some(ScopeKind::Impl { owner_local, .. }) => (
                        SemanticSymbolKind::ImplMethod,
                        Some(*owner_local),
                        SYM_FLAG_IS_IMPL,
                    ),
                    Some(ScopeKind::TraitImpl { owner_local, .. }) => (
                        SemanticSymbolKind::TraitImplMethod,
                        Some(*owner_local),
                        SYM_FLAG_IS_TRAIT_IMPL,
                    ),
                    _ => (
                        SemanticSymbolKind::Function,
                        cur_mod_owner,
                        if has_body { 0 } else { SYM_FLAG_DECL_ONLY },
                    ),
                };
                let self_type = match &top_scope {
                    Some(ScopeKind::Impl { target_path, .. })
                    | Some(ScopeKind::TraitImpl { target_path, .. }) => target_path.as_deref(),
                    _ => None,
                };
                let fn_sym_local = out.len();
                out.push(RawSymbol {
                    module_path: cur_mod.clone(),
                    owner_local: owner,
                    name,
                    kind,
                    declaration_start: kw_line,
                    flags,
                });
                if has_body {
                    let body_start = i;
                    let mut depth = 1usize;
                    while i < tokens.len() && depth > 0 {
                        match tokens[i].kind {
                            TokKind::LBrace => depth += 1,
                            TokKind::RBrace => depth -= 1,
                            _ => {}
                        }
                        i += 1;
                    }
                    let body_end = if depth == 0 {
                        i.saturating_sub(1)
                    } else {
                        i.min(tokens.len())
                    };
                    extract_fn_body_calls(
                        &tokens[sig_start..sig_end],
                        &tokens[body_start..body_end],
                        fn_sym_local,
                        &cur_mod,
                        self_type,
                        &mut call_sites,
                    );
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    RawRustFile {
        symbols: out,
        imports,
        impl_headers,
        call_sites,
    }
}
