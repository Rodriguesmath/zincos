use super::extract_rust::RawSymbol;
use super::identity::SemanticSymbolKind;
use super::lang_ir::{
    make_mod_symbol, module_path_from_rel, scan_calls_and_refs, take_ident_prefix,
    GenericFileFacts, GenericLang, RawGenericCall, RawGenericImport, RawInherit, RawTypeBinding,
};

struct IndentScope {
    sym_local: usize,
    indent: usize,
    is_type: bool,
}

fn strip_hash_comment(line: &str, triple_quote: &mut Option<u8>) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < b.len() {
        let ch = b[i];
        if let Some(tq) = *triple_quote {
            if ch == tq && b.get(i + 1) == Some(&tq) && b.get(i + 2) == Some(&tq) {
                *triple_quote = None;
                out.push_str("   ");
                i += 3;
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
        if ch == b'#' {
            break;
        }
        if ch == b'"' || ch == b'\'' {
            if b.get(i + 1) == Some(&ch) && b.get(i + 2) == Some(&ch) {
                *triple_quote = Some(ch);
                out.push_str("   ");
                i += 3;
                continue;
            }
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

fn leading_indent(line: &str) -> usize {
    line.bytes()
        .take_while(|&b| b == b' ' || b == b'\t')
        .map(|b| if b == b'\t' { 4 } else { 1 })
        .sum()
}

pub fn extract_indent_file(rel_path: &str, content: &str, lang: GenericLang) -> GenericFileFacts {
    match lang {
        GenericLang::Ruby => extract_ruby(rel_path, content),
        _ => extract_python(rel_path, content),
    }
}

fn extract_python(rel_path: &str, content: &str) -> GenericFileFacts {
    let mod_path = module_path_from_rel(rel_path);
    let mut symbols: Vec<RawSymbol> = vec![make_mod_symbol(rel_path)];
    let mut imports: Vec<RawGenericImport> = Vec::new();
    let mut inherits: Vec<RawInherit> = Vec::new();
    let mut type_bindings: Vec<RawTypeBinding> = Vec::new();
    let mut calls: Vec<RawGenericCall> = Vec::new();

    let mut stack: Vec<IndentScope> = Vec::new();
    let mut triple_quote: Option<u8> = None;
    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let clean = strip_hash_comment(raw_line, &mut triple_quote);
        let t = clean.trim();
        if t.is_empty() || t.starts_with('@') {
            continue;
        }
        let indent = leading_indent(&clean);

        while let Some(top) = stack.last() {
            if indent <= top.indent {
                stack.pop();
            } else {
                break;
            }
        }

        // Imports
        if let Some(rest) = t.strip_prefix("from ") {
            if let Some((mod_part, imp_part)) = rest.split_once(" import ") {
                let spec = mod_part.trim().replace('.', "/");
                let names = imp_part
                    .trim_matches(['(', ')'])
                    .split(',')
                    .filter_map(|p| {
                        let name = p.trim().split(" as ").next().unwrap_or("").trim();
                        take_ident_prefix(name).map(str::to_string)
                    })
                    .collect();
                imports.push(RawGenericImport {
                    module_spec: spec,
                    imported_names: names,
                    line: line_no,
                });
                continue;
            }
        } else if let Some(rest) = t.strip_prefix("import ") {
            for part in rest.split(',') {
                let mod_name = part.trim().split(" as ").next().unwrap_or("").trim();
                if !mod_name.is_empty() {
                    imports.push(RawGenericImport {
                        module_spec: mod_name.replace('.', "/"),
                        imported_names: Vec::new(),
                        line: line_no,
                    });
                }
            }
            continue;
        }

        let owner_local = stack.last().map(|s| s.sym_local).unwrap_or(0);
        let in_type = stack.last().is_some_and(|s| s.is_type);

        if let Some(rest) = t.strip_prefix("class ") {
            if let Some(name) = take_ident_prefix(rest) {
                let local_idx = symbols.len();
                symbols.push(RawSymbol {
                    module_path: mod_path.clone(),
                    owner_local: Some(owner_local),
                    name: name.to_string(),
                    kind: SemanticSymbolKind::Struct,
                    declaration_start: line_no,
                    flags: 0,
                });
                if let Some(lp) = rest.find('(') {
                    if let Some(rp) = rest[lp + 1..].find(')') {
                        for base in rest[lp + 1..lp + 1 + rp].split(',') {
                            if let Some(bn) = take_ident_prefix(base.trim()) {
                                if !matches!(bn, "object" | "ABC" | "Protocol" | "Generic") {
                                    inherits.push(RawInherit {
                                        child_local: local_idx,
                                        parent_name: bn.to_string(),
                                        is_interface: false,
                                        line: line_no,
                                    });
                                }
                            }
                        }
                    }
                }
                stack.push(IndentScope {
                    sym_local: local_idx,
                    indent,
                    is_type: true,
                });
                continue;
            }
        }

        if let Some(rest) = t
            .strip_prefix("async def ")
            .or_else(|| t.strip_prefix("def "))
        {
            if let Some(name) = take_ident_prefix(rest) {
                let local_idx = symbols.len();
                let kind = if in_type {
                    SemanticSymbolKind::ImplMethod
                } else {
                    SemanticSymbolKind::Function
                };
                symbols.push(RawSymbol {
                    module_path: mod_path.clone(),
                    owner_local: Some(owner_local),
                    name: name.to_string(),
                    kind,
                    declaration_start: line_no,
                    flags: 0,
                });
                if let Some(lp) = rest.find('(') {
                    if let Some(rp) = rest[lp + 1..].find(')') {
                        for param in rest[lp + 1..lp + 1 + rp].split(',') {
                            extract_py_type_binding(param, local_idx, line_no, &mut type_bindings);
                        }
                    }
                }
                stack.push(IndentScope {
                    sym_local: local_idx,
                    indent,
                    is_type: false,
                });
                continue;
            }
        }

        extract_py_type_binding(t, owner_local, line_no, &mut type_bindings);
        if let Some((lhs, rhs)) = t.split_once('=') {
            if !rhs.starts_with('=') {
                let rhs_t = rhs.trim();
                if let Some(cls) = take_ident_prefix(rhs_t) {
                    if rhs_t[cls.len()..].trim_start().starts_with('(')
                        && cls.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
                    {
                        let var = lhs.trim().strip_prefix("self.").unwrap_or(lhs.trim());
                        if let Some(vn) = take_ident_prefix(var) {
                            type_bindings.push(RawTypeBinding {
                                owner_local,
                                var_name: vn.to_string(),
                                type_name: cls.to_string(),
                                line: line_no,
                            });
                        }
                    }
                }
            }
        }
        scan_calls_and_refs(t, owner_local, line_no, "self", &mut calls);
    }

    GenericFileFacts {
        lang: GenericLang::Py,
        symbols,
        imports,
        inherits,
        type_bindings,
        calls,
    }
}

fn extract_py_type_binding(s: &str, owner_local: usize, line: u32, out: &mut Vec<RawTypeBinding>) {
    let t = s.trim();
    let Some((lhs, rhs)) = t.split_once(':') else {
        return;
    };
    let var = lhs.trim().strip_prefix("self.").unwrap_or(lhs.trim());
    let Some(vn) = take_ident_prefix(var) else {
        return;
    };
    if vn != var {
        return;
    }
    let rhs_t = rhs.split('=').next().unwrap_or("").trim();
    if let Some(ty) = take_ident_prefix(rhs_t) {
        if ty.bytes().next().is_some_and(|b| b.is_ascii_uppercase()) {
            out.push(RawTypeBinding {
                owner_local,
                var_name: vn.to_string(),
                type_name: ty.to_string(),
                line,
            });
        }
    }
}

fn extract_ruby(rel_path: &str, content: &str) -> GenericFileFacts {
    let mod_path = module_path_from_rel(rel_path);
    let mut symbols: Vec<RawSymbol> = vec![make_mod_symbol(rel_path)];
    let mut imports: Vec<RawGenericImport> = Vec::new();
    let mut inherits: Vec<RawInherit> = Vec::new();
    let mut type_bindings: Vec<RawTypeBinding> = Vec::new();
    let mut calls: Vec<RawGenericCall> = Vec::new();

    // Tracks (optional symbol local index, is_type) for each `class`/`module`/`def`/`do`/`if`/`begin` block.
    let mut block_stack: Vec<(Option<usize>, bool)> = Vec::new();
    let mut triple_quote: Option<u8> = None;

    for (idx, raw_line) in content.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let clean = strip_hash_comment(raw_line, &mut triple_quote);
        let t = clean.trim();
        if t.is_empty() {
            continue;
        }
        if t == "end" || t.starts_with("end ") {
            block_stack.pop();
            continue;
        }

        if let Some(rest) = t
            .strip_prefix("require_relative ")
            .or_else(|| t.strip_prefix("require "))
        {
            if let Some(end) = rest.rfind(['\'', '"']) {
                if let Some(start) = rest[..end].rfind(['\'', '"']) {
                    imports.push(RawGenericImport {
                        module_spec: rest[start + 1..end].to_string(),
                        imported_names: Vec::new(),
                        line: line_no,
                    });
                }
            }
            continue;
        }

        let owner_local = block_stack.iter().rev().find_map(|(s, _)| *s).unwrap_or(0);
        let in_type = block_stack
            .iter()
            .rev()
            .find(|(s, _)| s.is_some())
            .is_some_and(|(_, is_t)| *is_t);

        if let Some(rest) = t
            .strip_prefix("class ")
            .or_else(|| t.strip_prefix("module "))
        {
            if let Some(name) = take_ident_prefix(rest) {
                let local_idx = symbols.len();
                symbols.push(RawSymbol {
                    module_path: mod_path.clone(),
                    owner_local: Some(owner_local),
                    name: name.to_string(),
                    kind: SemanticSymbolKind::Struct,
                    declaration_start: line_no,
                    flags: 0,
                });
                if let Some((_, rhs)) = rest.split_once('<') {
                    if let Some(parent) = take_ident_prefix(rhs.trim()) {
                        inherits.push(RawInherit {
                            child_local: local_idx,
                            parent_name: parent.to_string(),
                            is_interface: false,
                            line: line_no,
                        });
                    }
                }
                block_stack.push((Some(local_idx), true));
                continue;
            }
        } else if let Some(rest) = t.strip_prefix("def ") {
            let rest = rest.strip_prefix("self.").unwrap_or(rest);
            if let Some(name) = take_ident_prefix(rest) {
                let local_idx = symbols.len();
                symbols.push(RawSymbol {
                    module_path: mod_path.clone(),
                    owner_local: Some(owner_local),
                    name: name.to_string(),
                    kind: if in_type {
                        SemanticSymbolKind::ImplMethod
                    } else {
                        SemanticSymbolKind::Function
                    },
                    declaration_start: line_no,
                    flags: 0,
                });
                if !t.ends_with(" end") {
                    block_stack.push((Some(local_idx), false));
                }
                continue;
            }
        } else if t.starts_with("if ")
            || t.starts_with("unless ")
            || t.starts_with("case ")
            || t.starts_with("begin")
            || t.starts_with("while ")
            || t.ends_with(" do")
        {
            block_stack.push((None, false));
        }

        if let Some((lhs, rhs)) = t.split_once('=') {
            if let Some(ty) = rhs.trim().strip_suffix(".new").and_then(take_ident_prefix) {
                let var = lhs.trim().trim_start_matches('@');
                if let Some(vn) = take_ident_prefix(var) {
                    type_bindings.push(RawTypeBinding {
                        owner_local,
                        var_name: vn.to_string(),
                        type_name: ty.to_string(),
                        line: line_no,
                    });
                }
            }
        }
        scan_calls_and_refs(t, owner_local, line_no, "self", &mut calls);
    }

    GenericFileFacts {
        lang: GenericLang::Ruby,
        symbols,
        imports,
        inherits,
        type_bindings,
        calls,
    }
}
