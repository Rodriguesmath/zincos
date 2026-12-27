use crate::semantic::extract_rust::RawSymbol;
use crate::semantic::identity::{SemanticSymbolKind, SYM_FLAG_DECL_ONLY};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CFnSignature {
    pub ret_type: String,
    pub params: Vec<String>,
    pub is_variadic: bool,
}

impl CFnSignature {
    pub fn canonical_string(&self) -> String {
        let mut s = String::new();
        s.push_str(&self.ret_type);
        s.push_str("(*)(");
        for (i, p) in self.params.iter().enumerate() {
            if i > 0 {
                s.push(',');
            }
            s.push_str(p);
        }
        if self.is_variadic {
            if !self.params.is_empty() {
                s.push(',');
            }
            s.push_str("...");
        }
        s.push(')');
        s
    }
}

pub fn signatures_compatible(a: &CFnSignature, b: &CFnSignature) -> bool {
    if a.ret_type.is_empty()
        || b.ret_type.is_empty()
        || a.ret_type.contains("<unresolved>")
        || b.ret_type.contains("<unresolved>")
    {
        return false;
    }
    if a.params
        .iter()
        .any(|p| p.is_empty() || p.contains("<unresolved>"))
        || b.params
            .iter()
            .any(|p| p.is_empty() || p.contains("<unresolved>"))
    {
        return false;
    }
    a.is_variadic == b.is_variadic && a.ret_type == b.ret_type && a.params == b.params
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CFieldMeta {
    pub field_sym_local: usize,
    pub owner_sym_local: usize,
    pub field_name: String,
    pub type_text: String,
    pub is_fn_ptr: bool,
    pub fn_sig: Option<CFnSignature>,
    pub unresolved_type: Option<String>,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CFnPtrTypedefMeta {
    pub sym_local: usize,
    pub name: String,
    pub sig: CFnSignature,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CGlobalFnPtrMeta {
    pub sym_local: usize,
    pub name: String,
    pub type_text: String,
    pub sig: Option<CFnSignature>,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CFunctionMeta {
    pub sym_local: usize,
    pub name: String,
    pub sig: CFnSignature,
    pub is_decl_only: bool,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CIncludeMeta {
    pub raw_path: String,
    pub is_system: bool,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CCallbackAssign {
    pub caller_sym_local: usize,
    pub target_var_type: Option<String>,
    pub field_name: Option<String>,
    pub lhs_var: String,
    pub rhs_fn_name: String,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CCallbackRegCall {
    pub caller_sym_local: usize,
    pub callee_name: String,
    pub arg_index: usize,
    pub arg_fn_name: String,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CIndirectCall {
    pub caller_sym_local: usize,
    pub target_var_type: Option<String>,
    pub field_name: Option<String>,
    pub lhs_var: String,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawCFile {
    pub symbols: Vec<RawSymbol>,
    pub includes: Vec<CIncludeMeta>,
    pub fn_ptr_typedefs: Vec<CFnPtrTypedefMeta>,
    pub fields: Vec<CFieldMeta>,
    pub global_fn_ptrs: Vec<CGlobalFnPtrMeta>,
    pub functions: Vec<CFunctionMeta>,
    pub callback_assigns: Vec<CCallbackAssign>,
    pub callback_regs: Vec<CCallbackRegCall>,
    pub indirect_calls: Vec<CIndirectCall>,
    pub global_struct_vars: Vec<(String, String)>,
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_c_primitive(name: &str) -> bool {
    matches!(
        name,
        "void"
            | "char"
            | "short"
            | "int"
            | "long"
            | "float"
            | "double"
            | "signed"
            | "unsigned"
            | "bool"
            | "_Bool"
            | "size_t"
            | "ssize_t"
            | "ptrdiff_t"
            | "intptr_t"
            | "uintptr_t"
            | "wchar_t"
            | "char8_t"
            | "char16_t"
            | "char32_t"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
            | "int_least8_t"
            | "int_least16_t"
            | "int_least32_t"
            | "int_least64_t"
            | "uint_least8_t"
            | "uint_least16_t"
            | "uint_least32_t"
            | "uint_least64_t"
            | "int_fast8_t"
            | "int_fast16_t"
            | "int_fast32_t"
            | "int_fast64_t"
            | "uint_fast8_t"
            | "uint_fast16_t"
            | "uint_fast32_t"
            | "uint_fast64_t"
            | "intmax_t"
            | "uintmax_t"
            | "va_list"
            | "FILE"
    )
}

fn is_noise_qualifier(name: &str) -> bool {
    matches!(
        name,
        "__IO"
            | "__I"
            | "__O"
            | "__STATIC_INLINE"
            | "__INLINE"
            | "__FORCEINLINE"
            | "__weak"
            | "__packed"
            | "__WEAK"
            | "__PACKED"
            | "extern"
            | "static"
            | "inline"
            | "register"
            | "restrict"
            | "__restrict"
            | "__restrict__"
            | "volatile"
            | "auto"
    )
}

fn is_c_keyword(name: &str) -> bool {
    matches!(
        name,
        "if" | "else"
            | "for"
            | "while"
            | "do"
            | "switch"
            | "case"
            | "default"
            | "break"
            | "continue"
            | "return"
            | "goto"
            | "sizeof"
            | "typedef"
            | "struct"
            | "union"
            | "enum"
            | "const"
            | "volatile"
            | "static"
            | "extern"
            | "inline"
            | "register"
            | "restrict"
            | "auto"
    )
}

fn normalize_c_module_path(rel_path: &str) -> String {
    let norm = rel_path.replace('\\', "/");
    if let Some(stem) = norm.strip_suffix(".c") {
        stem.to_string()
    } else if let Some(stem) = norm.strip_suffix(".h") {
        stem.to_string()
    } else {
        norm
    }
}

fn module_name_from_path(module_path: &str) -> String {
    module_path
        .rsplit('/')
        .next()
        .unwrap_or(module_path)
        .to_string()
}

fn parse_include_directive(directive: &str, line: u32) -> Option<CIncludeMeta> {
    let trimmed = directive.trim_start();
    let after_hash = trimmed.strip_prefix('#')?.trim_start();
    let rest = after_hash.strip_prefix("include")?.trim_start();
    if let Some(after_lt) = rest.strip_prefix('<') {
        let end = after_lt.find('>')?;
        let raw_path = after_lt[..end].trim().replace('\\', "/");
        if raw_path.is_empty() {
            return None;
        }
        return Some(CIncludeMeta {
            raw_path,
            is_system: true,
            line,
        });
    }
    if let Some(after_q) = rest.strip_prefix('"') {
        let end = after_q.find('"')?;
        let raw_path = after_q[..end].trim().replace('\\', "/");
        if raw_path.is_empty() {
            return None;
        }
        return Some(CIncludeMeta {
            raw_path,
            is_system: false,
            line,
        });
    }
    None
}

/// Strip comments, string/char literals, and preprocessor directives while preserving line numbers.
/// Captures `#include` directives into `includes`.
fn preprocess_source(content: &str) -> (String, Vec<CIncludeMeta>) {
    let bytes = content.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut includes = Vec::new();
    let mut i = 0;
    let mut line: u32 = 1;
    let mut at_line_start = true;

    while i < n {
        let b = bytes[i];
        if b == b'\n' {
            out.push('\n');
            line += 1;
            at_line_start = true;
            i += 1;
            continue;
        }
        if b == b'\r' {
            i += 1;
            continue;
        }
        // Line comment
        if b == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            i += 2;
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            out.push(' ');
            continue;
        }
        // Block comment
        if b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            i += 2;
            out.push(' ');
            while i < n {
                if bytes[i] == b'\n' {
                    out.push('\n');
                    line += 1;
                    at_line_start = true;
                    i += 1;
                } else if bytes[i] == b'*' && i + 1 < n && bytes[i + 1] == b'/' {
                    i += 2;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        // Preprocessor directive at logical line start
        if at_line_start && b == b'#' {
            let start_line = line;
            let start_idx = i;
            let mut end_idx = i;
            while i < n {
                if bytes[i] == b'\\' {
                    if i + 1 < n && bytes[i + 1] == b'\n' {
                        out.push('\n');
                        line += 1;
                        i += 2;
                        continue;
                    }
                    if i + 2 < n && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                        out.push('\n');
                        line += 1;
                        i += 3;
                        continue;
                    }
                }
                if bytes[i] == b'\n' {
                    end_idx = i;
                    break;
                }
                i += 1;
                end_idx = i;
            }
            let directive = &content[start_idx..end_idx];
            if let Some(inc) = parse_include_directive(directive, start_line) {
                includes.push(inc);
            }
            out.push(' ');
            at_line_start = false;
            continue;
        }
        // String or char literal
        if b == b'"' || b == b'\'' {
            let quote = b;
            out.push(' ');
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    if bytes[i + 1] == b'\n' {
                        out.push('\n');
                        line += 1;
                    }
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                    line += 1;
                    i += 1;
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            at_line_start = false;
            continue;
        }

        if b != b' ' && b != b'\t' {
            at_line_start = false;
        }
        // Preserve ASCII directly, replace non-ASCII with space (valid UTF-8)
        if b.is_ascii() {
            out.push(b as char);
            i += 1;
        } else {
            let ch = content[i..].chars().next().unwrap_or(' ');
            out.push(' ');
            i += ch.len_utf8();
        }
    }

    (out, includes)
}

#[derive(Clone, Debug)]
struct Tok {
    text: String,
    line: u32,
}

fn tokenize(cleaned: &str) -> Vec<Tok> {
    let bytes = cleaned.as_bytes();
    let n = bytes.len();
    let mut toks = Vec::new();
    let mut i = 0;
    let mut line: u32 = 1;

    while i < n {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            let tok_line = line;
            i += 1;
            while i < n && is_ident_char(bytes[i]) {
                i += 1;
            }
            let word = &cleaned[start..i];
            // Skip __attribute__((...)) and __declspec(...)
            if word == "__attribute__" || word == "__attribute" || word == "__declspec" {
                let mut j = i;
                while j < n && (bytes[j] == b' ' || bytes[j] == b'\t' || bytes[j] == b'\n') {
                    if bytes[j] == b'\n' {
                        line += 1;
                    }
                    j += 1;
                }
                if j < n && bytes[j] == b'(' {
                    let mut depth = 0i32;
                    while j < n {
                        if bytes[j] == b'\n' {
                            line += 1;
                        } else if bytes[j] == b'(' {
                            depth += 1;
                        } else if bytes[j] == b')' {
                            depth -= 1;
                            if depth == 0 {
                                j += 1;
                                break;
                            }
                        }
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                continue;
            }
            if is_noise_qualifier(word) {
                continue;
            }
            toks.push(Tok {
                text: word.to_string(),
                line: tok_line,
            });
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            let tok_line = line;
            i += 1;
            while i < n
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
            {
                i += 1;
            }
            toks.push(Tok {
                text: cleaned[start..i].to_string(),
                line: tok_line,
            });
            continue;
        }
        // Ellipsis "..."
        if b == b'.' && i + 2 < n && bytes[i + 1] == b'.' && bytes[i + 2] == b'.' {
            toks.push(Tok {
                text: "...".to_string(),
                line,
            });
            i += 3;
            continue;
        }
        toks.push(Tok {
            text: (b as char).to_string(),
            line,
        });
        i += 1;
    }

    toks
}

fn find_matching(toks: &[Tok], open_idx: usize, open_ch: &str, close_ch: &str) -> Option<usize> {
    let mut depth = 0i32;
    for (idx, tok) in toks.iter().enumerate().skip(open_idx) {
        if tok.text == open_ch {
            depth += 1;
        } else if tok.text == close_ch {
            depth -= 1;
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

fn format_type_tokens(toks: &[Tok]) -> String {
    let mut out = String::new();
    for tok in toks {
        let t = tok.text.as_str();
        if t == "*" {
            out.push('*');
        } else if t == "," || t == ")" || t == "]" || t == "(" || t == "[" {
            out.push_str(t);
        } else {
            if !out.is_empty() && !out.ends_with('(') && !out.ends_with('[') {
                out.push(' ');
            }
            out.push_str(t);
        }
    }
    out
}

fn split_top_level_commas(toks: &[Tok]) -> Vec<&[Tok]> {
    let mut parts = Vec::new();
    let mut depth_paren = 0i32;
    let mut depth_bracket = 0i32;
    let mut depth_brace = 0i32;
    let mut start = 0usize;
    for (i, tok) in toks.iter().enumerate() {
        match tok.text.as_str() {
            "(" => depth_paren += 1,
            ")" => depth_paren -= 1,
            "[" => depth_bracket += 1,
            "]" => depth_bracket -= 1,
            "{" => depth_brace += 1,
            "}" => depth_brace -= 1,
            "," if depth_paren == 0 && depth_bracket == 0 && depth_brace == 0 => {
                if i > start {
                    parts.push(&toks[start..i]);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    if start < toks.len() {
        parts.push(&toks[start..]);
    }
    parts
}

fn parse_fn_ptr_in_tokens(toks: &[Tok]) -> Option<(String, String, CFnSignature)> {
    // Pattern: <ret...> ( * [const] <name> ) ( <params...> )
    let paren_open = toks.iter().position(|t| t.text == "(")?;
    if paren_open == 0 {
        return None;
    }
    let paren_close = find_matching(toks, paren_open, "(", ")")?;
    let inner = &toks[paren_open + 1..paren_close];
    if inner.is_empty() || inner[0].text != "*" {
        return None;
    }
    // Allow optional `const` or extra `*` inside `(* ... name)`
    let mut name_idx = inner.len() - 1;
    let last = &inner[name_idx];
    if !is_ident_start(last.text.as_bytes().first().copied().unwrap_or(0)) {
        return None;
    }
    let name = last.text.clone();
    // Ensure everything before `name` inside `inner` is `*` or `const`
    for t in &inner[..name_idx] {
        if t.text != "*" && t.text != "const" {
            return None;
        }
    }
    let _ = name_idx;

    let after_name = paren_close + 1;
    if after_name >= toks.len() || toks[after_name].text != "(" {
        return None;
    }
    let params_close = find_matching(toks, after_name, "(", ")")?;
    let ret_type = format_type_tokens(&toks[..paren_open]);
    if ret_type.is_empty() {
        return None;
    }
    let (params, is_variadic) = parse_param_list(&toks[after_name + 1..params_close]);
    let sig = CFnSignature {
        ret_type,
        params,
        is_variadic,
    };
    name_idx = after_name;
    let _ = name_idx;
    Some((name, sig.canonical_string(), sig))
}

fn parse_single_param(toks: &[Tok]) -> Option<String> {
    if toks.is_empty() {
        return None;
    }
    // Inline function pointer parameter: `int (*cb)(int)`
    if let Some((_name, canon, _sig)) = parse_fn_ptr_in_tokens(toks) {
        return Some(canon);
    }
    // Strip trailing array brackets `[...]` (count as pointer decay `*` for param comparison)
    let mut end = toks.len();
    let mut array_decay = false;
    while end > 0 && toks[end - 1].text == "]" {
        if let Some(open) = toks[..end].iter().rposition(|t| t.text == "[") {
            end = open;
            array_decay = true;
        } else {
            break;
        }
    }
    let slice = &toks[..end];
    if slice.is_empty() {
        return Some("<unresolved>".to_string());
    }
    // Determine if the last token is a parameter identifier or part of the type
    let last_text = slice[slice.len() - 1].text.as_str();
    let last_is_ident = is_ident_start(last_text.as_bytes().first().copied().unwrap_or(0));
    let type_slice = if last_is_ident
        && slice.len() > 1
        && !is_c_primitive(last_text)
        && !is_c_keyword(last_text)
    {
        // Check if previous token is `struct`, `enum`, or `union`: then last token IS the type name!
        let prev = slice[slice.len() - 2].text.as_str();
        let prefix_has_type = slice[..slice.len() - 1].iter().any(|t| {
            !matches!(
                t.text.as_str(),
                "const" | "volatile" | "restrict" | "register" | "struct" | "enum" | "union"
            )
        });
        if prev == "struct" || prev == "enum" || prev == "union" || !prefix_has_type {
            slice
        } else {
            &slice[..slice.len() - 1]
        }
    } else if last_is_ident && slice.len() > 1 && is_c_primitive(last_text) {
        // e.g. `int int` shouldn't happen; treat `unsigned int` as type, `int x` already handled
        slice
    } else {
        slice
    };
    let mut ty = format_type_tokens(type_slice);
    if array_decay {
        ty.push('*');
    }
    if ty.is_empty() {
        return Some("<unresolved>".to_string());
    }
    Some(ty)
}

fn parse_param_list(toks: &[Tok]) -> (Vec<String>, bool) {
    if toks.is_empty() {
        return (Vec::new(), false);
    }
    if toks.len() == 1 && toks[0].text == "void" {
        return (Vec::new(), false);
    }
    let mut params = Vec::new();
    let mut is_variadic = false;
    for part in split_top_level_commas(toks) {
        if part.len() == 1 && part[0].text == "..." {
            is_variadic = true;
            continue;
        }
        if let Some(p) = parse_single_param(part) {
            params.push(p);
        }
    }
    (params, is_variadic)
}

/// Returns the non-primitive base type name if it needs resolution (not a standard C primitive).
pub fn base_type_if_unknown(normalized_type: &str) -> Option<String> {
    let mut base = None;
    for word in normalized_type.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
        if word.is_empty() {
            continue;
        }
        if matches!(
            word,
            "const" | "volatile" | "struct" | "enum" | "union" | "signed" | "unsigned"
        ) {
            continue;
        }
        if is_c_primitive(word) {
            return None;
        }
        base = Some(word.to_string());
    }
    base
}

fn parse_struct_fields(
    toks: &[Tok],
    owner_local: usize,
    module_path: &str,
    symbols: &mut Vec<RawSymbol>,
    fields: &mut Vec<CFieldMeta>,
) {
    let mut i = 0usize;
    let n = toks.len();
    while i < n {
        // Find end of field declaration `;` at brace depth 0
        let mut depth_brace = 0i32;
        let mut depth_paren = 0i32;
        let mut j = i;
        while j < n {
            match toks[j].text.as_str() {
                "{" => depth_brace += 1,
                "}" => depth_brace -= 1,
                "(" => depth_paren += 1,
                ")" => depth_paren -= 1,
                ";" if depth_brace == 0 && depth_paren == 0 => break,
                _ => {}
            }
            j += 1;
        }
        let decl = &toks[i..j];
        i = if j < n { j + 1 } else { n };
        if decl.is_empty() {
            continue;
        }
        let field_line = decl[0].line.max(1);

        // Inline function pointer field: `<ret> (*field_name)(<params>);`
        if let Some((fname, _canon, sig)) = parse_fn_ptr_in_tokens(decl) {
            let sym_local = symbols.len();
            symbols.push(RawSymbol {
                module_path: module_path.to_string(),
                owner_local: Some(owner_local),
                name: fname.clone(),
                kind: SemanticSymbolKind::Field,
                declaration_start: field_line,
                flags: 0,
            });
            fields.push(CFieldMeta {
                field_sym_local: sym_local,
                owner_sym_local: owner_local,
                field_name: fname,
                type_text: sig.canonical_string(),
                is_fn_ptr: true,
                fn_sig: Some(sig),
                unresolved_type: None,
                line: field_line,
            });
            continue;
        }

        // Anonymous nested struct/union: `struct { ... } name;`
        if let Some(brace_open) = decl.iter().position(|t| t.text == "{") {
            if let Some(brace_close) = find_matching(decl, brace_open, "{", "}") {
                let after = &decl[brace_close + 1..];
                if let Some(first_name) = after.first() {
                    if is_ident_start(first_name.text.as_bytes().first().copied().unwrap_or(0)) {
                        let fname = first_name.text.clone();
                        let sym_local = symbols.len();
                        symbols.push(RawSymbol {
                            module_path: module_path.to_string(),
                            owner_local: Some(owner_local),
                            name: fname.clone(),
                            kind: SemanticSymbolKind::Field,
                            declaration_start: first_name.line.max(1),
                            flags: 0,
                        });
                        fields.push(CFieldMeta {
                            field_sym_local: sym_local,
                            owner_sym_local: owner_local,
                            field_name: fname,
                            type_text: decl[0].text.clone(),
                            is_fn_ptr: false,
                            fn_sig: None,
                            unresolved_type: None,
                            line: first_name.line.max(1),
                        });
                    }
                }
                continue;
            }
        }

        // Normal or typedef'd field (supports comma-separated declarators like `int a, b;`)
        let parts = split_top_level_commas(decl);
        let Some(first_part) = parts.first() else {
            continue;
        };
        if first_part.len() < 2 {
            continue;
        }

        // Strip trailing bitfield `: N` and array `[...]` from first part
        let mut end = first_part.len();
        if end >= 2 && first_part[end - 2].text == ":" {
            end -= 2;
        }
        while end > 0 && first_part[end - 1].text == "]" {
            if let Some(open) = first_part[..end].iter().rposition(|t| t.text == "[") {
                end = open;
            } else {
                break;
            }
        }
        if end < 2 {
            continue;
        }
        let name_tok = &first_part[end - 1];
        if !is_ident_start(name_tok.text.as_bytes().first().copied().unwrap_or(0))
            || is_c_keyword(&name_tok.text)
        {
            continue;
        }
        let type_toks = &first_part[..end - 1];
        let type_text = format_type_tokens(type_toks);
        let unresolved_type = base_type_if_unknown(&type_text);

        // Emit first field
        let sym_local = symbols.len();
        symbols.push(RawSymbol {
            module_path: module_path.to_string(),
            owner_local: Some(owner_local),
            name: name_tok.text.clone(),
            kind: SemanticSymbolKind::Field,
            declaration_start: name_tok.line.max(1),
            flags: 0,
        });
        fields.push(CFieldMeta {
            field_sym_local: sym_local,
            owner_sym_local: owner_local,
            field_name: name_tok.text.clone(),
            type_text: type_text.clone(),
            is_fn_ptr: false,
            fn_sig: None,
            unresolved_type: unresolved_type.clone(),
            line: name_tok.line.max(1),
        });

        // Emit any additional comma-separated field names sharing the base type
        let base_type_no_ptr = type_text.trim_end_matches('*').trim().to_string();
        let base_unresolved = base_type_if_unknown(&base_type_no_ptr);
        for extra in &parts[1..] {
            let mut e_end = extra.len();
            if e_end >= 2 && extra[e_end - 2].text == ":" {
                e_end -= 2;
            }
            while e_end > 0 && extra[e_end - 1].text == "]" {
                if let Some(open) = extra[..e_end].iter().rposition(|t| t.text == "[") {
                    e_end = open;
                } else {
                    break;
                }
            }
            if e_end == 0 {
                continue;
            }
            let e_name_tok = &extra[e_end - 1];
            if !is_ident_start(e_name_tok.text.as_bytes().first().copied().unwrap_or(0))
                || is_c_keyword(&e_name_tok.text)
            {
                continue;
            }
            let ptrs = extra[..e_end - 1].iter().filter(|t| t.text == "*").count();
            let mut extra_ty = base_type_no_ptr.clone();
            for _ in 0..ptrs {
                extra_ty.push('*');
            }
            let sym_local = symbols.len();
            symbols.push(RawSymbol {
                module_path: module_path.to_string(),
                owner_local: Some(owner_local),
                name: e_name_tok.text.clone(),
                kind: SemanticSymbolKind::Field,
                declaration_start: e_name_tok.line.max(1),
                flags: 0,
            });
            fields.push(CFieldMeta {
                field_sym_local: sym_local,
                owner_sym_local: owner_local,
                field_name: e_name_tok.text.clone(),
                type_text: extra_ty,
                is_fn_ptr: false,
                fn_sig: None,
                unresolved_type: base_unresolved.clone(),
                line: e_name_tok.line.max(1),
            });
        }
    }
}

fn is_plain_ident(s: &str) -> bool {
    !s.is_empty() && is_ident_start(s.as_bytes()[0]) && !is_c_keyword(s)
}

fn is_non_null_ident(s: &str) -> bool {
    is_plain_ident(s) && s != "NULL" && s != "nullptr"
}

fn extract_var_type_from_decl(toks: &[Tok]) -> Option<(String, String)> {
    if toks.is_empty() || toks.iter().any(|t| t.text == "(") {
        return None;
    }
    let mut end = toks.len();
    while end > 0 && toks[end - 1].text == "]" {
        if let Some(open) = toks[..end].iter().rposition(|t| t.text == "[") {
            end = open;
        } else {
            break;
        }
    }
    if end < 2 {
        return None;
    }
    let var_name = toks[end - 1].text.as_str();
    if !is_plain_ident(var_name) || is_c_primitive(var_name) {
        return None;
    }
    let prefix = &toks[..end - 1];
    let mut p_end = prefix.len();
    while p_end > 0
        && matches!(
            prefix[p_end - 1].text.as_str(),
            "*" | "const" | "volatile" | "restrict"
        )
    {
        p_end -= 1;
    }
    if p_end == 0 {
        return None;
    }
    let ty_tok = prefix[p_end - 1].text.as_str();
    if !is_plain_ident(ty_tok) || is_c_primitive(ty_tok) {
        return None;
    }
    Some((var_name.to_string(), ty_tok.to_string()))
}

fn lookup_var_type(var_types: &[(String, String)], var_name: &str) -> Option<String> {
    var_types
        .iter()
        .rev()
        .find(|(v, _)| v == var_name)
        .map(|(_, ty)| ty.clone())
}

fn scan_c_fn_body(
    caller_sym_local: usize,
    params_toks: &[Tok],
    body_toks: &[Tok],
    global_struct_vars: &[(String, String)],
    callback_assigns: &mut Vec<CCallbackAssign>,
    callback_regs: &mut Vec<CCallbackRegCall>,
    indirect_calls: &mut Vec<CIndirectCall>,
) {
    let mut var_types: Vec<(String, String)> = global_struct_vars.to_vec();
    for part in split_top_level_commas(params_toks) {
        if let Some(binding) = extract_var_type_from_decl(part) {
            var_types.push(binding);
        }
    }

    let n = body_toks.len();
    let mut at_stmt_start = true;
    let mut k = 0usize;

    while k < n {
        let cur = body_toks[k].text.as_str();
        if cur == ";" || cur == "{" || cur == "}" {
            at_stmt_start = true;
            k += 1;
            continue;
        }

        // Capture simple local struct variable declarations at statement start
        if at_stmt_start {
            let mut d = k;
            while d < n
                && matches!(
                    body_toks[d].text.as_str(),
                    "const" | "volatile" | "static" | "register" | "auto" | "struct"
                )
            {
                d += 1;
            }
            if d + 1 < n {
                let ty_s = body_toks[d].text.as_str();
                if is_plain_ident(ty_s) && !is_c_primitive(ty_s) {
                    let mut v = d + 1;
                    while v < n && body_toks[v].text == "*" {
                        v += 1;
                    }
                    if v < n {
                        let var_s = body_toks[v].text.as_str();
                        let after = body_toks.get(v + 1).map(|t| t.text.as_str());
                        if is_plain_ident(var_s)
                            && !is_c_primitive(var_s)
                            && matches!(after, Some(";") | Some("="))
                        {
                            var_types.push((var_s.to_string(), ty_s.to_string()));
                        }
                    }
                }
            }
            at_stmt_start = false;
        }

        if !is_plain_ident(cur) {
            k += 1;
            continue;
        }

        let prev_is_member = (k > 0 && body_toks[k - 1].text == ".")
            || (k >= 2 && body_toks[k - 2].text == "-" && body_toks[k - 1].text == ">");

        // Pattern A: `lhs->field` or `lhs.field`
        let op_len = if k + 2 < n && body_toks[k + 1].text == "-" && body_toks[k + 2].text == ">" {
            2
        } else if k + 1 < n && body_toks[k + 1].text == "." {
            1
        } else {
            0
        };

        if op_len > 0 && !prev_is_member {
            let field_idx = k + 1 + op_len;
            if field_idx < n && is_plain_ident(&body_toks[field_idx].text) {
                let lhs_var = body_toks[k].text.clone();
                let field_name = body_toks[field_idx].text.clone();
                let line = body_toks[k].line.max(1);
                let after_idx = field_idx + 1;
                if after_idx < n {
                    let after_tok = body_toks[after_idx].text.as_str();
                    if after_tok == "(" {
                        let target_var_type = lookup_var_type(&var_types, &lhs_var);
                        indirect_calls.push(CIndirectCall {
                            caller_sym_local,
                            target_var_type,
                            field_name: Some(field_name),
                            lhs_var,
                            line,
                        });
                        k = after_idx + 1;
                        continue;
                    }
                    if after_tok == "="
                        && body_toks.get(after_idx + 1).is_some_and(|t| t.text != "=")
                    {
                        let mut rhs_idx = after_idx + 1;
                        if rhs_idx < n && body_toks[rhs_idx].text == "&" {
                            rhs_idx += 1;
                        }
                        if rhs_idx < n && is_non_null_ident(&body_toks[rhs_idx].text) {
                            let trailing = body_toks.get(rhs_idx + 1).map(|t| t.text.as_str());
                            if matches!(trailing, Some(";") | Some(",")) {
                                let target_var_type = lookup_var_type(&var_types, &lhs_var);
                                callback_assigns.push(CCallbackAssign {
                                    caller_sym_local,
                                    target_var_type,
                                    field_name: Some(field_name),
                                    lhs_var,
                                    rhs_fn_name: body_toks[rhs_idx].text.clone(),
                                    line,
                                });
                            }
                        }
                        k = after_idx + 1;
                        continue;
                    }
                }
            }
            k += 1;
            continue;
        }

        // Pattern B: direct variable/global assignment `lhs = [&]rhs_fn;`
        if !prev_is_member
            && k + 1 < n
            && body_toks[k + 1].text == "="
            && body_toks.get(k + 2).is_some_and(|t| t.text != "=")
        {
            let mut rhs_idx = k + 2;
            if rhs_idx < n && body_toks[rhs_idx].text == "&" {
                rhs_idx += 1;
            }
            if rhs_idx < n && is_non_null_ident(&body_toks[rhs_idx].text) {
                let trailing = body_toks.get(rhs_idx + 1).map(|t| t.text.as_str());
                if matches!(trailing, Some(";")) {
                    callback_assigns.push(CCallbackAssign {
                        caller_sym_local,
                        target_var_type: None,
                        field_name: None,
                        lhs_var: body_toks[k].text.clone(),
                        rhs_fn_name: body_toks[rhs_idx].text.clone(),
                        line: body_toks[k].line.max(1),
                    });
                }
            }
            k += 2;
            continue;
        }

        // Pattern C: function call `ident(args...)` — candidate indirect call AND registration args
        if !prev_is_member && k + 1 < n && body_toks[k + 1].text == "(" {
            let line = body_toks[k].line.max(1);
            let callee_name = body_toks[k].text.clone();
            if let Some(paren_close) = find_matching(body_toks, k + 1, "(", ")") {
                indirect_calls.push(CIndirectCall {
                    caller_sym_local,
                    target_var_type: None,
                    field_name: None,
                    lhs_var: callee_name.clone(),
                    line,
                });
                let args_slice = &body_toks[k + 2..paren_close];
                for (arg_index, arg_toks) in
                    split_top_level_commas(args_slice).into_iter().enumerate()
                {
                    if arg_toks.len() == 1 && is_non_null_ident(&arg_toks[0].text) {
                        callback_regs.push(CCallbackRegCall {
                            caller_sym_local,
                            callee_name: callee_name.clone(),
                            arg_index,
                            arg_fn_name: arg_toks[0].text.clone(),
                            line,
                        });
                    } else if arg_toks.len() == 2
                        && arg_toks[0].text == "&"
                        && is_non_null_ident(&arg_toks[1].text)
                    {
                        callback_regs.push(CCallbackRegCall {
                            caller_sym_local,
                            callee_name: callee_name.clone(),
                            arg_index,
                            arg_fn_name: arg_toks[1].text.clone(),
                            line,
                        });
                    }
                }
            }
            k += 2;
            continue;
        }

        k += 1;
    }
}

pub fn extract_c_file(rel_path: &str, content: &str) -> RawCFile {
    let module_path = normalize_c_module_path(rel_path);
    let mod_name = module_name_from_path(&module_path);

    let (cleaned, includes) = preprocess_source(content);
    let toks = tokenize(&cleaned);

    let mut symbols = Vec::new();
    let mut fn_ptr_typedefs = Vec::new();
    let mut fields = Vec::new();
    let mut global_fn_ptrs = Vec::new();
    let mut functions = Vec::new();
    let mut callback_assigns = Vec::new();
    let mut callback_regs = Vec::new();
    let mut indirect_calls = Vec::new();
    let mut global_struct_vars: Vec<(String, String)> = Vec::new();

    // Emit root Module symbol
    let module_local = 0usize;
    symbols.push(RawSymbol {
        module_path: module_path.clone(),
        owner_local: None,
        name: mod_name,
        kind: SemanticSymbolKind::Module,
        declaration_start: 1,
        flags: 0,
    });

    let n = toks.len();
    let mut i = 0usize;
    while i < n {
        if toks[i].text == ";" || toks[i].text == "{" || toks[i].text == "}" {
            i += 1;
            continue;
        }
        // Case 1: typedef ...
        if toks[i].text == "typedef" {
            let td_line = toks[i].line.max(1);
            // Find terminating `;` at brace depth 0
            let mut depth_brace = 0i32;
            let mut depth_paren = 0i32;
            let mut j = i + 1;
            while j < n {
                match toks[j].text.as_str() {
                    "{" => depth_brace += 1,
                    "}" => depth_brace -= 1,
                    "(" => depth_paren += 1,
                    ")" => depth_paren -= 1,
                    ";" if depth_brace == 0 && depth_paren == 0 => break,
                    _ => {}
                }
                j += 1;
            }
            let body = &toks[i + 1..j];
            i = if j < n { j + 1 } else { n };
            if body.is_empty() {
                continue;
            }

            // typedef struct [Tag] { ... } alias_t;
            if body[0].text == "struct" {
                if let Some(brace_open) = body.iter().position(|t| t.text == "{") {
                    if let Some(brace_close) = find_matching(body, brace_open, "{", "}") {
                        let after = &body[brace_close + 1..];
                        let alias_name = after
                            .first()
                            .filter(|t| {
                                is_ident_start(t.text.as_bytes().first().copied().unwrap_or(0))
                            })
                            .map(|t| t.text.clone())
                            .or_else(|| {
                                if brace_open > 1 {
                                    Some(body[1].text.clone())
                                } else {
                                    None
                                }
                            });
                        if let Some(name) = alias_name {
                            let sym_local = symbols.len();
                            symbols.push(RawSymbol {
                                module_path: module_path.clone(),
                                owner_local: Some(module_local),
                                name,
                                kind: SemanticSymbolKind::Struct,
                                declaration_start: td_line,
                                flags: 0,
                            });
                            parse_struct_fields(
                                &body[brace_open + 1..brace_close],
                                sym_local,
                                &module_path,
                                &mut symbols,
                                &mut fields,
                            );
                        }
                        continue;
                    }
                }
                // typedef struct Tag alias_t;
                if let Some(last) = body.last() {
                    if is_ident_start(last.text.as_bytes().first().copied().unwrap_or(0)) {
                        symbols.push(RawSymbol {
                            module_path: module_path.clone(),
                            owner_local: Some(module_local),
                            name: last.text.clone(),
                            kind: SemanticSymbolKind::TypeAlias,
                            declaration_start: td_line,
                            flags: 0,
                        });
                    }
                }
                continue;
            }

            // typedef enum [Tag] { ... } enum_t;
            if body[0].text == "enum" {
                if let Some(brace_open) = body.iter().position(|t| t.text == "{") {
                    if let Some(brace_close) = find_matching(body, brace_open, "{", "}") {
                        let after = &body[brace_close + 1..];
                        let alias_name = after
                            .first()
                            .filter(|t| {
                                is_ident_start(t.text.as_bytes().first().copied().unwrap_or(0))
                            })
                            .map(|t| t.text.clone());
                        if let Some(name) = alias_name {
                            symbols.push(RawSymbol {
                                module_path: module_path.clone(),
                                owner_local: Some(module_local),
                                name,
                                kind: SemanticSymbolKind::Enum,
                                declaration_start: td_line,
                                flags: 0,
                            });
                        }
                        continue;
                    }
                }
                if let Some(last) = body.last() {
                    if is_ident_start(last.text.as_bytes().first().copied().unwrap_or(0)) {
                        symbols.push(RawSymbol {
                            module_path: module_path.clone(),
                            owner_local: Some(module_local),
                            name: last.text.clone(),
                            kind: SemanticSymbolKind::TypeAlias,
                            declaration_start: td_line,
                            flags: 0,
                        });
                    }
                }
                continue;
            }

            // typedef <ret> (*alias_t)(<params>);
            if let Some((alias_name, _canon, sig)) = parse_fn_ptr_in_tokens(body) {
                let sym_local = symbols.len();
                symbols.push(RawSymbol {
                    module_path: module_path.clone(),
                    owner_local: Some(module_local),
                    name: alias_name.clone(),
                    kind: SemanticSymbolKind::TypeAlias,
                    declaration_start: td_line,
                    flags: 0,
                });
                fn_ptr_typedefs.push(CFnPtrTypedefMeta {
                    sym_local,
                    name: alias_name,
                    sig,
                    line: td_line,
                });
                continue;
            }

            // Simple typedef alias: `typedef <base_type> alias_t;`
            if let Some(last) = body.last() {
                if body.len() >= 2
                    && is_ident_start(last.text.as_bytes().first().copied().unwrap_or(0))
                    && !is_c_keyword(&last.text)
                {
                    symbols.push(RawSymbol {
                        module_path: module_path.clone(),
                        owner_local: Some(module_local),
                        name: last.text.clone(),
                        kind: SemanticSymbolKind::TypeAlias,
                        declaration_start: td_line,
                        flags: 0,
                    });
                }
            }
            continue;
        }

        // Case 2: struct Foo; or struct Foo { ... };
        if toks[i].text == "struct" && i + 1 < n {
            let st_line = toks[i].line.max(1);
            let name_tok = &toks[i + 1];
            if is_ident_start(name_tok.text.as_bytes().first().copied().unwrap_or(0)) {
                if i + 2 < n && toks[i + 2].text == ";" {
                    symbols.push(RawSymbol {
                        module_path: module_path.clone(),
                        owner_local: Some(module_local),
                        name: name_tok.text.clone(),
                        kind: SemanticSymbolKind::Struct,
                        declaration_start: st_line,
                        flags: SYM_FLAG_DECL_ONLY,
                    });
                    i += 3;
                    continue;
                }
                if i + 2 < n && toks[i + 2].text == "{" {
                    if let Some(brace_close) = find_matching(&toks, i + 2, "{", "}") {
                        let sym_local = symbols.len();
                        symbols.push(RawSymbol {
                            module_path: module_path.clone(),
                            owner_local: Some(module_local),
                            name: name_tok.text.clone(),
                            kind: SemanticSymbolKind::Struct,
                            declaration_start: st_line,
                            flags: 0,
                        });
                        parse_struct_fields(
                            &toks[i + 3..brace_close],
                            sym_local,
                            &module_path,
                            &mut symbols,
                            &mut fields,
                        );
                        i = brace_close + 1;
                        if i < n && toks[i].text == ";" {
                            i += 1;
                        }
                        continue;
                    }
                }
            }
        }

        // Case 3: enum Foo { ... };
        if toks[i].text == "enum" && i + 1 < n {
            let en_line = toks[i].line.max(1);
            let name_tok = &toks[i + 1];
            if is_ident_start(name_tok.text.as_bytes().first().copied().unwrap_or(0))
                && i + 2 < n
                && toks[i + 2].text == "{"
            {
                if let Some(brace_close) = find_matching(&toks, i + 2, "{", "}") {
                    symbols.push(RawSymbol {
                        module_path: module_path.clone(),
                        owner_local: Some(module_local),
                        name: name_tok.text.clone(),
                        kind: SemanticSymbolKind::Enum,
                        declaration_start: en_line,
                        flags: 0,
                    });
                    i = brace_close + 1;
                    if i < n && toks[i].text == ";" {
                        i += 1;
                    }
                    continue;
                }
            }
        }

        // Case 4: Top-level declaration or function definition ending at `;` or `{ ... }`
        let stmt_start = i;
        let stmt_line = toks[i].line.max(1);
        let mut depth_paren = 0i32;
        let mut j = i;
        let mut found_brace = None;
        while j < n {
            match toks[j].text.as_str() {
                "(" => depth_paren += 1,
                ")" => depth_paren -= 1,
                ";" if depth_paren == 0 => break,
                "{" if depth_paren == 0 => {
                    found_brace = Some(j);
                    break;
                }
                _ => {}
            }
            j += 1;
        }
        let header = &toks[stmt_start..j];
        if let Some(brace_open) = found_brace {
            if header.is_empty() {
                // Skip bare linkage/scope braces such as `extern "C" { ... }` after preprocessing.
                i = brace_open + 1;
                continue;
            }
            if let Some(brace_close) = find_matching(&toks, brace_open, "{", "}") {
                // Function definition: `<ret> fn_name(<params>) { ... }`
                if let Some(paren_open) = header.iter().position(|t| t.text == "(") {
                    if let Some(paren_close) = find_matching(header, paren_open, "(", ")") {
                        if paren_open >= 2 && paren_close == header.len() - 1 {
                            let fn_name_tok = &header[paren_open - 1];
                            if is_ident_start(
                                fn_name_tok.text.as_bytes().first().copied().unwrap_or(0),
                            ) && !is_c_keyword(&fn_name_tok.text)
                            {
                                let ret_type = format_type_tokens(&header[..paren_open - 1]);
                                let (params, is_variadic) =
                                    parse_param_list(&header[paren_open + 1..paren_close]);
                                let sym_local = symbols.len();
                                symbols.push(RawSymbol {
                                    module_path: module_path.clone(),
                                    owner_local: Some(module_local),
                                    name: fn_name_tok.text.clone(),
                                    kind: SemanticSymbolKind::Function,
                                    declaration_start: fn_name_tok.line.max(1),
                                    flags: 0,
                                });
                                functions.push(CFunctionMeta {
                                    sym_local,
                                    name: fn_name_tok.text.clone(),
                                    sig: CFnSignature {
                                        ret_type,
                                        params,
                                        is_variadic,
                                    },
                                    is_decl_only: false,
                                    line: fn_name_tok.line.max(1),
                                });
                                scan_c_fn_body(
                                    sym_local,
                                    &header[paren_open + 1..paren_close],
                                    &toks[brace_open + 1..brace_close],
                                    &global_struct_vars,
                                    &mut callback_assigns,
                                    &mut callback_regs,
                                    &mut indirect_calls,
                                );
                            }
                        }
                    }
                }
                i = brace_close + 1;
                continue;
            }
            i = j + 1;
            continue;
        }

        // Semicolon-terminated top-level item
        i = if j < n { j + 1 } else { n };
        if header.is_empty() {
            continue;
        }

        // Global function pointer variable: `<ret> (*g_cb)(<params>) [= ...];`
        let eq_pos = header.iter().position(|t| t.text == "=");
        let decl_part = match eq_pos {
            Some(pos) => &header[..pos],
            None => header,
        };
        if let Some((var_name, canon, sig)) = parse_fn_ptr_in_tokens(decl_part) {
            let sym_local = symbols.len();
            symbols.push(RawSymbol {
                module_path: module_path.clone(),
                owner_local: Some(module_local),
                name: var_name.clone(),
                kind: SemanticSymbolKind::Static,
                declaration_start: stmt_line,
                flags: 0,
            });
            global_fn_ptrs.push(CGlobalFnPtrMeta {
                sym_local,
                name: var_name,
                type_text: canon,
                sig: Some(sig),
                line: stmt_line,
            });
            continue;
        }

        // Function prototype: `<ret> fn_name(<params>);`
        if eq_pos.is_none() {
            if let Some(paren_open) = decl_part.iter().position(|t| t.text == "(") {
                if let Some(paren_close) = find_matching(decl_part, paren_open, "(", ")") {
                    if paren_open >= 2 && paren_close == decl_part.len() - 1 {
                        let fn_name_tok = &decl_part[paren_open - 1];
                        if is_ident_start(fn_name_tok.text.as_bytes().first().copied().unwrap_or(0))
                            && !is_c_keyword(&fn_name_tok.text)
                        {
                            let ret_type = format_type_tokens(&decl_part[..paren_open - 1]);
                            let (params, is_variadic) =
                                parse_param_list(&decl_part[paren_open + 1..paren_close]);
                            let sym_local = symbols.len();
                            symbols.push(RawSymbol {
                                module_path: module_path.clone(),
                                owner_local: Some(module_local),
                                name: fn_name_tok.text.clone(),
                                kind: SemanticSymbolKind::Function,
                                declaration_start: fn_name_tok.line.max(1),
                                flags: SYM_FLAG_DECL_ONLY,
                            });
                            functions.push(CFunctionMeta {
                                sym_local,
                                name: fn_name_tok.text.clone(),
                                sig: CFnSignature {
                                    ret_type,
                                    params,
                                    is_variadic,
                                },
                                is_decl_only: true,
                                line: fn_name_tok.line.max(1),
                            });
                            continue;
                        }
                    }
                }
            }
        }

        // File-scope struct variable declaration: `static bmp280_t dev;` / `mpu6050_t mpu = ...;`
        if let Some(binding) = extract_var_type_from_decl(decl_part) {
            global_struct_vars.push(binding);
        }
    }

    RawCFile {
        symbols,
        includes,
        fn_ptr_typedefs,
        fields,
        global_fn_ptrs,
        functions,
        callback_assigns,
        callback_regs,
        indirect_calls,
        global_struct_vars,
    }
}
