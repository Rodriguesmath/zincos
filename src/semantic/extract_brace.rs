use super::extract_rust::RawSymbol;
use super::identity::SemanticSymbolKind;
use super::lang_ir::{
    is_ident_start, make_mod_symbol, module_path_from_rel, scan_calls_and_refs, take_ident_prefix,
    GenericFileFacts, GenericLang, RawGenericCall, RawGenericImport, RawInherit, RawTypeBinding,
};

struct BraceScope {
    sym_local: usize,
    is_type: bool,
    open_depth: usize,
}

fn strip_slash_comments(line: &str, in_block: &mut bool, hash_comment: bool) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let ch = b[i];
        if *in_block {
            if ch == b'*' && b.get(i + 1) == Some(&b'/') {
                *in_block = false;
                i += 2;
                out.push_str("  ");
            } else {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        if let Some(q) = quote {
            if ch == b'\\' && i + 1 < b.len() {
                out.push_str("  ");
                i += 2;
                continue;
            }
            if ch == q {
                quote = None;
            }
            out.push(' ');
            i += 1;
            continue;
        }
        if ch == b'/' && b.get(i + 1) == Some(&b'/') {
            break;
        }
        if hash_comment && ch == b'#' {
            break;
        }
        if ch == b'/' && b.get(i + 1) == Some(&b'*') {
            *in_block = true;
            out.push_str("  ");
            i += 2;
            continue;
        }
        if matches!(ch, b'"' | b'\'' | b'`') {
            quote = Some(ch);
            out.push(' ');
            i += 1;
            continue;
        }
        let c = line[i..].chars().next().unwrap_or(' ');
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn strip_modifiers(mut s: &str) -> &str {
    const MODS: &[&str] = &[
        "export default ",
        "export ",
        "declare ",
        "public ",
        "private ",
        "protected ",
        "fileprivate ",
        "internal ",
        "open ",
        "static ",
        "final ",
        "abstract ",
        "sealed ",
        "partial ",
        "async ",
        "override ",
        "virtual ",
        "inline ",
        "constexpr ",
        "mutating ",
        "data ",
        "suspend ",
        "extern ",
    ];
    loop {
        let before = s;
        for m in MODS {
            if let Some(r) = s.strip_prefix(m) {
                s = r.trim_start();
            }
        }
        if s == before {
            break;
        }
    }
    s
}

fn extract_import(raw_line: &str, lang: GenericLang, line_no: u32) -> Option<RawGenericImport> {
    let t = raw_line.trim();
    match lang {
        GenericLang::TsJs => {
            if (t.starts_with("import ") || t.starts_with("export ")) && t.contains(" from ") {
                let end = t.rfind(['\'', '"'])?;
                let start = t[..end].rfind(['\'', '"'])?;
                let spec = t[start + 1..end].to_string();
                let mut names = Vec::new();
                if let Some(l) = t.find('{') {
                    if let Some(r) = t[l + 1..].find('}') {
                        for part in t[l + 1..l + 1 + r].split(',') {
                            let clean = part.trim().split(" as ").next().unwrap_or("").trim();
                            if let Some(id) = take_ident_prefix(clean) {
                                names.push(id.to_string());
                            }
                        }
                    }
                }
                return Some(RawGenericImport {
                    module_spec: spec,
                    imported_names: names,
                    line: line_no,
                });
            }
        }
        GenericLang::Go => {
            if let Some(pos) = t.rfind('"') {
                if let Some(start) = t[..pos].rfind('"') {
                    if t.starts_with("import ") || t.starts_with('"') || t.contains(" \"") {
                        return Some(RawGenericImport {
                            module_spec: t[start + 1..pos].to_string(),
                            imported_names: Vec::new(),
                            line: line_no,
                        });
                    }
                }
            }
        }
        GenericLang::Java | GenericLang::Kotlin | GenericLang::Swift => {
            if let Some(r) = t.strip_prefix("import ") {
                let r = r
                    .strip_prefix("static ")
                    .unwrap_or(r)
                    .trim_end_matches(';')
                    .trim();
                let spec = r.replace('.', "/");
                let names = r
                    .rsplit('.')
                    .next()
                    .and_then(take_ident_prefix)
                    .map(|s| vec![s.to_string()])
                    .unwrap_or_default();
                return Some(RawGenericImport {
                    module_spec: spec,
                    imported_names: names,
                    line: line_no,
                });
            }
        }
        GenericLang::CSharp => {
            if let Some(r) = t.strip_prefix("using ") {
                let r = r
                    .strip_prefix("static ")
                    .unwrap_or(r)
                    .trim_end_matches(';')
                    .trim();
                return Some(RawGenericImport {
                    module_spec: r.replace('.', "/"),
                    imported_names: Vec::new(),
                    line: line_no,
                });
            }
        }
        GenericLang::Php => {
            if let Some(r) = t.strip_prefix("use ") {
                let r = r.trim_end_matches(';').trim();
                let clean = r.split(" as ").next().unwrap_or(r).trim();
                let names = clean
                    .rsplit('\\')
                    .next()
                    .and_then(take_ident_prefix)
                    .map(|s| vec![s.to_string()])
                    .unwrap_or_default();
                return Some(RawGenericImport {
                    module_spec: clean.replace('\\', "/"),
                    imported_names: names,
                    line: line_no,
                });
            }
        }
        GenericLang::Cpp => {
            if let Some(r) = t.strip_prefix("#include") {
                let r = r.trim();
                if let Some(inner) = r.strip_prefix('"').and_then(|s| s.split('"').next()) {
                    return Some(RawGenericImport {
                        module_spec: inner.to_string(),
                        imported_names: Vec::new(),
                        line: line_no,
                    });
                }
            }
        }
        _ => {}
    }
    None
}

fn parse_inherit_list(
    raw: &str,
    child_local: usize,
    is_iface: bool,
    line: u32,
    out: &mut Vec<RawInherit>,
) {
    for part in raw.split(',') {
        let mut p = part.trim();
        for kw in ["public ", "protected ", "private ", "virtual "] {
            p = p.strip_prefix(kw).unwrap_or(p).trim();
        }
        if let Some(id) = take_ident_prefix(p) {
            if !matches!(id, "object" | "Object" | "Any" | "where") {
                out.push(RawInherit {
                    child_local,
                    parent_name: id.to_string(),
                    is_interface: is_iface,
                    line,
                });
            }
        }
    }
}

fn extract_inherits(
    t: &str,
    lang: GenericLang,
    child_local: usize,
    line: u32,
    out: &mut Vec<RawInherit>,
) {
    let header = t.split('{').next().unwrap_or(t);
    match lang {
        GenericLang::TsJs | GenericLang::Java | GenericLang::Php => {
            if let Some(pos) = header.find(" extends ") {
                let after = &header[pos + 9..];
                let end = after.find(" implements ").unwrap_or(after.len());
                parse_inherit_list(&after[..end], child_local, false, line, out);
            }
            if let Some(pos) = header.find(" implements ") {
                parse_inherit_list(&header[pos + 12..], child_local, true, line, out);
            }
        }
        GenericLang::CSharp | GenericLang::Kotlin | GenericLang::Swift | GenericLang::Cpp => {
            if let Some((_, rhs)) = header.split_once(':') {
                let rhs = rhs.split(" where ").next().unwrap_or(rhs);
                parse_inherit_list(rhs, child_local, false, line, out);
            }
        }
        _ => {}
    }
}

fn extract_type_binding(clean: &str, owner_local: usize, line: u32, out: &mut Vec<RawTypeBinding>) {
    let t = clean.trim();
    // Go struct literal: `s := &Srv{}` or `s := Srv{}`
    if let Some((lhs, rhs)) = t.split_once(":=") {
        let r = rhs
            .trim_start()
            .trim_start_matches('&')
            .trim_start_matches('*');
        if let Some(ty) = take_ident_prefix(r) {
            let after_ty = r[ty.len()..].trim_start();
            if after_ty.starts_with('{')
                && ty.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
            {
                if let Some(var) = lhs.split_whitespace().last().and_then(take_ident_prefix) {
                    out.push(RawTypeBinding {
                        owner_local,
                        var_name: var.to_string(),
                        type_name: ty.to_string(),
                        line,
                    });
                }
            }
        }
    }
    // `new TypeName(...)` assignment: `x = new Foo(...)` / `const x = new Foo(...)`
    if let Some((lhs, rhs)) = t.split_once('=') {
        if let Some(after_new) = rhs.trim_start().strip_prefix("new ") {
            if let Some(ty) = take_ident_prefix(after_new) {
                if let Some(var) = lhs
                    .split_whitespace()
                    .last()
                    .map(|s| s.trim_start_matches("this.").trim_start_matches("$this->"))
                    .and_then(take_ident_prefix)
                {
                    out.push(RawTypeBinding {
                        owner_local,
                        var_name: var.to_string(),
                        type_name: ty.to_string(),
                        line,
                    });
                }
            }
        }
    }
    // `name: Type` annotation (TS/Kotlin/Swift)
    if let Some((lhs, rhs)) = t.split_once(':') {
        let var = lhs
            .trim()
            .strip_prefix("const ")
            .or_else(|| lhs.trim().strip_prefix("let "))
            .or_else(|| lhs.trim().strip_prefix("var "))
            .or_else(|| lhs.trim().strip_prefix("val "))
            .unwrap_or(lhs.trim());
        let var = var.trim_start_matches("this.");
        if let Some(vname) = take_ident_prefix(var) {
            if vname == var {
                let r = rhs.trim().trim_start_matches('*').trim_start_matches('&');
                if let Some(ty) = take_ident_prefix(r) {
                    if ty.bytes().next().is_some_and(|b| b.is_ascii_uppercase()) {
                        out.push(RawTypeBinding {
                            owner_local,
                            var_name: vname.to_string(),
                            type_name: ty.to_string(),
                            line,
                        });
                    }
                }
            }
        }
    }
}

pub fn extract_brace_file(rel_path: &str, content: &str, lang: GenericLang) -> GenericFileFacts {
    let mod_path = module_path_from_rel(rel_path);
    let mut symbols: Vec<RawSymbol> = vec![make_mod_symbol(rel_path)];
    let mut imports: Vec<RawGenericImport> = Vec::new();
    let mut inherits: Vec<RawInherit> = Vec::new();
    let mut type_bindings: Vec<RawTypeBinding> = Vec::new();
    let mut calls: Vec<RawGenericCall> = Vec::new();

    let mut stack: Vec<BraceScope> = Vec::new();
    let mut brace_depth: usize = 0;
    let mut in_block = false;
    let hash_comment = lang == GenericLang::Php;
    let self_kw = if lang == GenericLang::Swift {
        "self"
    } else {
        "this"
    };

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        if let Some(imp) = extract_import(raw_line, lang, line_no) {
            imports.push(imp);
            continue;
        }
        let clean = strip_slash_comments(raw_line, &mut in_block, hash_comment);
        let t = clean.trim();
        if t.is_empty() {
            continue;
        }

        let owner_scope = stack.last();
        let owner_local = owner_scope.map(|s| s.sym_local).unwrap_or(0);
        let in_type = owner_scope.is_some_and(|s| s.is_type);
        let s = strip_modifiers(t);

        let mut pushed_scope: Option<(usize, bool)> = None;
        if let Some((kind, name, is_type)) = match_decl(s, lang, in_type) {
            let mut eff_owner = owner_local;
            // Attach Go receiver methods `func (r *T) M()` and C++ out-of-line `T::M()` to `T` when in same file.
            if lang == GenericLang::Go && s.starts_with("func (") {
                if let Some(close) = s.find(')') {
                    let rtype = s[6..close]
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .trim_start_matches('*');
                    if let Some(rt) = take_ident_prefix(rtype) {
                        if let Some(tid) = symbols.iter().position(|sym| {
                            sym.name == rt && sym.kind == SemanticSymbolKind::Struct
                        }) {
                            eff_owner = tid;
                        }
                    }
                }
            } else if lang == GenericLang::Cpp && !in_type {
                if let Some(before) = s.split('(').next() {
                    if let Some((cls_part, _)) = before.trim_end().rsplit_once("::") {
                        if let Some(cls) = cls_part
                            .split_whitespace()
                            .last()
                            .and_then(take_ident_prefix)
                        {
                            if let Some(tid) = symbols.iter().position(|sym| {
                                sym.name == cls && sym.kind == SemanticSymbolKind::Struct
                            }) {
                                eff_owner = tid;
                            }
                        }
                    }
                }
            }
            let local_idx = symbols.len();
            symbols.push(RawSymbol {
                module_path: mod_path.clone(),
                owner_local: Some(eff_owner),
                name,
                kind,
                declaration_start: line_no,
                flags: 0,
            });
            if is_type {
                extract_inherits(s, lang, local_idx, line_no, &mut inherits);
            }
            if t.contains('{') {
                pushed_scope = Some((local_idx, is_type));
            }
            if kind == SemanticSymbolKind::ImplMethod || kind == SemanticSymbolKind::Function {
                if let Some(paren) = s.find('(') {
                    if let Some(end_p) = s[paren + 1..].find(')') {
                        for param in s[paren + 1..paren + 1 + end_p].split(',') {
                            extract_type_binding(param, local_idx, line_no, &mut type_bindings);
                        }
                    }
                }
            }
        } else {
            extract_type_binding(s, owner_local, line_no, &mut type_bindings);
            scan_calls_and_refs(t, owner_local, line_no, self_kw, &mut calls);
        }

        // Handle Go receiver method: `func (r *Server) Handle(...)`
        if lang == GenericLang::Go && s.starts_with("func (") {
            if let Some(close) = s.find(')') {
                let recv = s[6..close].trim();
                let mut parts = recv.split_whitespace();
                let rname = parts.next().unwrap_or("");
                let rtype = parts.next().unwrap_or("").trim_start_matches('*');
                if let (Some(rn), Some(rt)) = (take_ident_prefix(rname), take_ident_prefix(rtype)) {
                    if let Some((sym_l, _)) = pushed_scope {
                        type_bindings.push(RawTypeBinding {
                            owner_local: sym_l,
                            var_name: rn.to_string(),
                            type_name: rt.to_string(),
                            line: line_no,
                        });
                    }
                }
            }
        }

        let opens = t.bytes().filter(|&b| b == b'{').count();
        let closes = t.bytes().filter(|&b| b == b'}').count();
        let depth_before = brace_depth;
        brace_depth = brace_depth.saturating_add(opens);
        if let Some((sym_local, is_type)) = pushed_scope {
            stack.push(BraceScope {
                sym_local,
                is_type,
                open_depth: depth_before,
            });
        }
        brace_depth = brace_depth.saturating_sub(closes);
        while let Some(top) = stack.last() {
            if brace_depth <= top.open_depth {
                stack.pop();
            } else {
                break;
            }
        }
    }

    GenericFileFacts {
        lang,
        symbols,
        imports,
        inherits,
        type_bindings,
        calls,
    }
}

fn match_decl(
    s: &str,
    lang: GenericLang,
    in_type: bool,
) -> Option<(SemanticSymbolKind, String, bool)> {
    // Type declarations across brace languages
    let type_kws: &[(&str, SemanticSymbolKind)] = match lang {
        GenericLang::TsJs => &[
            ("class ", SemanticSymbolKind::Struct),
            ("interface ", SemanticSymbolKind::Trait),
            ("enum ", SemanticSymbolKind::Enum),
            ("type ", SemanticSymbolKind::TypeAlias),
        ],
        GenericLang::Go => &[("type ", SemanticSymbolKind::Struct)],
        GenericLang::Java | GenericLang::CSharp => &[
            ("class ", SemanticSymbolKind::Struct),
            ("record ", SemanticSymbolKind::Struct),
            ("struct ", SemanticSymbolKind::Struct),
            ("interface ", SemanticSymbolKind::Trait),
            ("enum ", SemanticSymbolKind::Enum),
        ],
        GenericLang::Kotlin => &[
            ("class ", SemanticSymbolKind::Struct),
            ("object ", SemanticSymbolKind::Struct),
            ("interface ", SemanticSymbolKind::Trait),
            ("typealias ", SemanticSymbolKind::TypeAlias),
        ],
        GenericLang::Php => &[
            ("class ", SemanticSymbolKind::Struct),
            ("interface ", SemanticSymbolKind::Trait),
            ("trait ", SemanticSymbolKind::Trait),
            ("enum ", SemanticSymbolKind::Enum),
        ],
        GenericLang::Swift => &[
            ("class ", SemanticSymbolKind::Struct),
            ("struct ", SemanticSymbolKind::Struct),
            ("actor ", SemanticSymbolKind::Struct),
            ("protocol ", SemanticSymbolKind::Trait),
            ("enum ", SemanticSymbolKind::Enum),
            ("typealias ", SemanticSymbolKind::TypeAlias),
        ],
        GenericLang::Cpp => &[
            ("class ", SemanticSymbolKind::Struct),
            ("struct ", SemanticSymbolKind::Struct),
            ("enum ", SemanticSymbolKind::Enum),
        ],
        _ => &[],
    };
    for &(kw, kind) in type_kws {
        if let Some(rest) = s.strip_prefix(kw) {
            let name = take_ident_prefix(rest)?.to_string();
            let eff_kind = if lang == GenericLang::Go && rest.contains(" interface") {
                SemanticSymbolKind::Trait
            } else {
                kind
            };
            let is_type = matches!(
                eff_kind,
                SemanticSymbolKind::Struct | SemanticSymbolKind::Trait | SemanticSymbolKind::Enum
            );
            return Some((eff_kind, name, is_type));
        }
    }

    // Function / method declarations
    let fn_kind = if in_type {
        SemanticSymbolKind::ImplMethod
    } else {
        SemanticSymbolKind::Function
    };
    match lang {
        GenericLang::TsJs => {
            if let Some(r) = s
                .strip_prefix("function ")
                .or_else(|| s.strip_prefix("function* "))
            {
                return Some((fn_kind, take_ident_prefix(r)?.to_string(), false));
            }
            if let Some(r) = s.strip_prefix("const ") {
                if s.contains("=>") {
                    return Some((fn_kind, take_ident_prefix(r)?.to_string(), false));
                }
            }
            if in_type && s.contains('(') && s.contains('{') && !s.contains('=') {
                if let Some(name) = take_ident_prefix(s) {
                    if !matches!(name, "if" | "for" | "while" | "switch" | "catch" | "return") {
                        return Some((SemanticSymbolKind::ImplMethod, name.to_string(), false));
                    }
                }
            }
        }
        GenericLang::Go => {
            if let Some(r) = s.strip_prefix("func ") {
                let (k, tail) = if r.starts_with('(') {
                    (
                        SemanticSymbolKind::ImplMethod,
                        r.split_once(')')?.1.trim_start(),
                    )
                } else {
                    (SemanticSymbolKind::Function, r)
                };
                return Some((k, take_ident_prefix(tail)?.to_string(), false));
            }
        }
        GenericLang::Kotlin => {
            if let Some(r) = s.strip_prefix("fun ") {
                let r = r
                    .strip_prefix('<')
                    .and_then(|x| x.split_once('>').map(|(_, rest)| rest.trim_start()))
                    .unwrap_or(r);
                return Some((fn_kind, take_ident_prefix(r)?.to_string(), false));
            }
        }
        GenericLang::Php => {
            if let Some(r) = s.strip_prefix("function ") {
                return Some((
                    fn_kind,
                    take_ident_prefix(r.trim_start_matches('&'))?.to_string(),
                    false,
                ));
            }
        }
        GenericLang::Swift => {
            if let Some(r) = s.strip_prefix("func ") {
                return Some((fn_kind, take_ident_prefix(r)?.to_string(), false));
            }
        }
        GenericLang::Java | GenericLang::CSharp | GenericLang::Cpp
            if s.contains('(')
                && !s.contains('=')
                && !s.starts_with("if ")
                && !s.starts_with("for ")
                && !s.starts_with("while ")
                && !s.starts_with("switch ")
                && !s.starts_with("return ")
                && !s.starts_with("new ") =>
        {
            let before = s.split('(').next()?.trim_end();
            if before.contains(' ') || before.contains("::") {
                let name = before.split_whitespace().last()?;
                let clean_name = name.rsplit("::").next().unwrap_or(name);
                if !clean_name.is_empty() && is_ident_start(clean_name.as_bytes()[0]) {
                    return Some((fn_kind, clean_name.to_string(), false));
                }
            }
        }
        _ => {}
    }
    None
}
