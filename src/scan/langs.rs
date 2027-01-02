use super::Lang;
use crate::graph::Kind;
use std::path::Path;

/// Validate a C/C++ type/qualifier prefix before a function/method name.
/// Allows C++ `::` scope resolution while rejecting single `:` (labels, ternary, bitfields, init lists).
pub fn is_valid_c_prefix(prefix: &str) -> bool {
    if prefix.is_empty() || prefix.starts_with('.') || prefix.starts_with(':') {
        return false;
    }
    if prefix.contains("->") || prefix.contains("&&") || prefix.contains("||") {
        return false;
    }
    let bytes = prefix.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b':' {
            if i + 1 < bytes.len() && bytes[i + 1] == b':' {
                i += 2;
                continue;
            }
            return false;
        }
        if matches!(
            b,
            b'=' | b',' | b';' | b'?' | b'!' | b'{' | b'}' | b'(' | b')' | b'"' | b'\''
        ) {
            return false;
        }
        i += 1;
    }
    !prefix
        .split_whitespace()
        .any(|w| matches!(w, "return" | "case" | "delete" | "throw" | "else" | "goto"))
}

/// Extract a C++ member function, constructor, or destructor declared directly inside a `class`/`struct` body.
pub fn extract_cpp_member_def(eff_trim: &str, class_name: &str) -> Option<(Kind, String, bool)> {
    if eff_trim.is_empty()
        || eff_trim.starts_with('#')
        || eff_trim.starts_with(':')
        || eff_trim.starts_with(',')
        || eff_trim.starts_with("friend ")
        || eff_trim.starts_with("typedef ")
        || eff_trim.starts_with("using ")
        || eff_trim.contains("(*")
        || matches!(eff_trim, "public:" | "private:" | "protected:")
    {
        return None;
    }
    let paren = eff_trim.find('(')?;
    let before = eff_trim[..paren].trim_end();
    if before.contains('=') || before.is_empty() {
        return None;
    }
    // Destructor: `[virtual|inline|constexpr] ~ClassName(...)`
    let before_clean = before
        .trim_start_matches("virtual ")
        .trim_start_matches("inline ")
        .trim_start_matches("constexpr ")
        .trim_start_matches("explicit ")
        .trim();
    if let Some(dtor_name) = before_clean.strip_prefix('~') {
        let dn = dtor_name.trim();
        if dn == class_name {
            return Some((Kind::Fn, format!("~{class_name}"), true));
        }
        return None;
    }
    // Constructor: `[explicit|inline|constexpr] ClassName(...)`
    if before_clean == class_name {
        return Some((Kind::Fn, class_name.to_string(), true));
    }
    // Regular member function: `[qualifiers] RetType MethodName(...)`
    let name = before
        .rsplit(|c: char| !is_ident_char(c))
        .next()
        .unwrap_or("");
    if name.len() < 2
        || !name
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        || matches!(
            name,
            "if" | "for"
                | "while"
                | "switch"
                | "return"
                | "sizeof"
                | "else"
                | "catch"
                | "defined"
                | "decltype"
                | "alignas"
                | "static_assert"
        )
    {
        return None;
    }
    let prefix = before[..before.len() - name.len()].trim();
    if !is_valid_c_prefix(prefix) {
        return None;
    }
    let is_exp = !prefix.starts_with("static ");
    Some((Kind::Fn, name.to_string(), is_exp))
}

/// Extract closing typedef alias name from `} alias_name;`, `} __attribute__((...)) alias_name;`,
/// `} alias_name, *ptr_t;`, or standalone `alias_name;` on the line following `}`.
pub fn extract_c_typedef_closing(clean_trimmed: &str) -> Option<(Kind, String, bool)> {
    let mut rest = clean_trimmed.trim();
    if let Some(pos) = rest.rfind('}') {
        rest = rest[pos + 1..].trim();
    }
    let rest = rest.strip_suffix(';')?.trim();
    // Strip optional leading `__attribute__((...))` or `_Alignas(...)`
    let mut s = rest;
    loop {
        if let Some(after) = s
            .strip_prefix("__attribute__")
            .or_else(|| s.strip_prefix("__declspec"))
        {
            let a = after.trim_start();
            if a.starts_with('(') {
                let mut depth = 0usize;
                let mut end = 0usize;
                for (idx, ch) in a.char_indices() {
                    if ch == '(' {
                        depth += 1;
                    } else if ch == ')' {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            end = idx + 1;
                            break;
                        }
                    }
                }
                if end > 0 {
                    s = a[end..].trim();
                    continue;
                }
            }
        }
        break;
    }
    let first_decl = s
        .split(',')
        .next()
        .unwrap_or(s)
        .trim()
        .trim_start_matches('*')
        .trim();
    let name = take_ident(first_decl)?;
    let tail = first_decl[name.len()..].trim();
    if tail.is_empty() || tail.starts_with("__attribute__") || tail.starts_with('[') {
        Some((Kind::Type, name, true))
    } else {
        None
    }
}

pub(super) fn detect_lang(path: &Path) -> Option<Lang> {
    let name = path.file_name()?.to_str()?;
    if name.ends_with(".min.js") || name.ends_with(".min.css") || name.ends_with(".d.ts") {
        return None;
    }
    match path.extension()?.to_str()? {
        "py" | "pyi" => Some(Lang::Py),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => Some(Lang::Js),
        "rs" => Some(Lang::Rs),
        "go" => Some(Lang::Go),
        "c" | "h" | "cpp" | "hpp" | "cc" | "cxx" | "hh" | "hxx" => Some(Lang::C),
        "java" => Some(Lang::Java),
        "cs" => Some(Lang::CSharp),
        "kt" | "kts" => Some(Lang::Kotlin),
        "php" => Some(Lang::Php),
        "rb" => Some(Lang::Ruby),
        "swift" => Some(Lang::Swift),
        "md" => Some(Lang::Md),
        "sql" => Some(Lang::Sql),
        "toml" => Some(Lang::Toml),
        "slint" => Some(Lang::Slint),
        _ => None,
    }
}

pub(super) fn is_comment(trimmed: &str, lang: Lang) -> bool {
    match lang {
        Lang::Py | Lang::Ruby => trimmed.starts_with('#'),
        Lang::Php => {
            trimmed.starts_with("//")
                || trimmed.starts_with("/*")
                || trimmed.starts_with('*')
                || trimmed.starts_with('#')
        }
        Lang::Md => false,
        _ => trimmed.starts_with("//") || trimmed.starts_with("/*") || trimmed.starts_with('*'),
    }
}

/// Identifier characters, Unicode-aware. Python 3 allows `verificar_ação`, and an
/// ASCII-only predicate cut the name at the `ç` -- `sig` printed `verificar_a`, `loc`
/// offered `f:verificar_a@2`, and `x file:verificar_ação` answered `symbol not found`.
/// Rust, C and Go identifiers are ASCII in practice, so the wider predicate changes
/// nothing for them.
fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

pub(super) fn take_ident(s: &str) -> Option<String> {
    let end = s
        .char_indices()
        .take_while(|(i, c)| {
            if *i == 0 {
                is_ident_start(*c)
            } else {
                is_ident_char(*c)
            }
        })
        .last()
        .map(|(i, c)| i + c.len_utf8())?;
    let id = &s[..end];
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

/// The name of a JavaScript definition written as an assignment, and whether it is exported.
///
/// Recognizes `a.b.c = function`/`= async function`/`= (...) =>`, the `exports.` and
/// `module.exports` families, and `const`/`let`/`var` bound to a function expression. It
/// deliberately does not recognize a plain value assignment (`a.b = 3`), a call
/// (`a.b = require("x")`) or object spread, because a symbol that is not a definition dilutes
/// the ranking the way a wrong answer does.
fn js_property_def(s: &str, at_top: bool) -> Option<(String, bool)> {
    let (lhs, rhs) = s.split_once('=')?;
    // `==`, `=>`, `>=` and friends are not assignments.
    let rhs = rhs.strip_prefix('>').unwrap_or(rhs);
    let lhs = lhs.trim();
    let rhs = rhs.trim_start();
    let is_fn = rhs.starts_with("function")
        || rhs.starts_with("async function")
        || rhs.starts_with("async (")
        || rhs.starts_with('(')
        || rhs.starts_with("async	(");
    if !lhs.is_empty() && rhs.starts_with("async") {
        let rest = rhs.strip_prefix("async").unwrap_or(rhs).trim_start();
        if rest.starts_with("function") || rest.starts_with('(') {
            return js_assignment_target(lhs, rest, at_top);
        }
    }
    if !is_fn {
        return None;
    }
    js_assignment_target(lhs, rhs, at_top)
}

/// The identifier an assignment defines: `exports.foo` -> `foo`, `Foo.prototype.bar` -> `bar`,
/// `module.exports` -> the named function on the right, else `default`.
fn js_assignment_target(lhs: &str, rhs: &str, at_top: bool) -> Option<(String, bool)> {
    let lhs = lhs.trim();
    // `const render = function`, and TypeScript's `const render: Handler = ...`.
    let lhs = lhs
        .strip_prefix("const ")
        .or_else(|| lhs.strip_prefix("let "))
        .or_else(|| lhs.strip_prefix("var "))
        .unwrap_or(lhs)
        .trim();
    let lhs = lhs.split(':').next().unwrap_or(lhs).trim();
    if !lhs
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '$' || c == '.')
    {
        return None;
    }
    // An indented assignment is a definition only when the left side says it is one for the
    // whole module -- `exports.x`, `module.exports.x`, `Foo.prototype.bar`. Anything else
    // indented is a local callback inside a function, and a local called `handleSubmit` is
    // not something a caller can localize or extract.
    let module_level = lhs == "module.exports"
        || lhs.starts_with("exports.")
        || lhs == "exports"
        || lhs.contains(".prototype.");
    if !at_top && !module_level {
        return None;
    }
    let last = lhs.rsplit('.').next().unwrap_or(lhs);
    let exported = lhs == "module.exports" || lhs == "exports" || lhs.starts_with("exports.");
    if last.is_empty() || last == "exports" {
        // `module.exports = function init(...)`: the function names itself.
        let named = rhs
            .strip_prefix("async")
            .unwrap_or(rhs)
            .trim_start()
            .strip_prefix("function")
            .map(str::trim_start)
            .and_then(take_ident);
        return Some((named.unwrap_or_else(|| "default".to_string()), true));
    }
    if !last
        .chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_' || c == '$')
    {
        return None;
    }
    Some((last.to_string(), exported))
}

pub(super) fn extract_def(line: &str, lang: Lang) -> Option<(Kind, String, bool)> {
    let t = line.trim();
    match lang {
        Lang::Py => {
            if let Some(rest) = t.strip_prefix("async def ") {
                return take_ident(rest).map(|n| (Kind::Fn, n, false));
            }
            if let Some(rest) = t.strip_prefix("def ") {
                return take_ident(rest).map(|n| (Kind::Fn, n, false));
            }
            if let Some(rest) = t.strip_prefix("class ") {
                return take_ident(rest).map(|n| (Kind::Class, n, false));
            }
            None
        }
        Lang::Js => {
            let (is_exp, s) = match t.strip_prefix("export ") {
                Some(r) => {
                    let r = r.strip_prefix("default ").unwrap_or(r);
                    (true, r)
                }
                None => (false, t),
            };
            let s = s.strip_prefix("declare ").unwrap_or(s);
            let s = s.strip_prefix("abstract ").unwrap_or(s);
            let s = s.strip_prefix("async ").unwrap_or(s);
            if let Some(r) = s.strip_prefix("function ") {
                if let Some(n) = take_ident(r) {
                    return Some((Kind::Fn, n, is_exp));
                }
                if is_exp && t.starts_with("export default ") && r.trim_start().starts_with('(') {
                    return Some((Kind::Fn, "default".to_string(), true));
                }
                return None;
            }
            if is_exp && t.starts_with("export default ") {
                if let Some(r) = s.strip_prefix("function") {
                    if r.trim_start().starts_with('(') {
                        return Some((Kind::Fn, "default".to_string(), true));
                    }
                }
            }
            if let Some(r) = s.strip_prefix("class ") {
                return take_ident(r).map(|n| (Kind::Class, n, is_exp));
            }
            if let Some(r) = s.strip_prefix("interface ") {
                return take_ident(r).map(|n| (Kind::Type, n, is_exp));
            }
            if let Some(r) = s.strip_prefix("enum ") {
                return take_ident(r).map(|n| (Kind::Type, n, is_exp));
            }
            if let Some(r) = s.strip_prefix("type ") {
                return take_ident(r).map(|n| (Kind::Type, n, is_exp));
            }
            if is_exp {
                if let Some(r) = s.strip_prefix("const ") {
                    return take_ident(r).map(|n| {
                        let k = if s.contains("=>") {
                            Kind::Fn
                        } else {
                            Kind::Val
                        };
                        (k, n, true)
                    });
                }
            } else if !line.starts_with(' ') && !line.starts_with('\t') {
                // Top-level arrow function / React component: `const Comp = (...) =>` or `const fn = async (...) =>`
                if let Some(r) = s.strip_prefix("const ") {
                    if s.contains("=>") {
                        return take_ident(r).map(|n| (Kind::Fn, n, false));
                    }
                }
            }
            // Property assignment: the shape Node and Express are made of.
            //
            // `exports.foo = function`, `Foo.prototype.method = async function`,
            // `app.set = function set` and `module.exports = function init` are definitions
            // in JavaScript, and every one of them was invisible: `sig` on express's
            // `lib/application.js` (639 lines, the core of the framework) listed two
            // functions, `logerror` and `tryRender`, because everything else is assigned to a
            // property. A file with no symbols cannot be localized inside, which is where the
            // JavaScript row of `docs/multilang-benchmark.md` loses its recall.
            let at_top = !line.starts_with(' ') && !line.starts_with('\t');
            if let Some((name, exported)) = js_property_def(s, at_top) {
                return Some((Kind::Fn, name, is_exp || exported));
            }
            None
        }
        Lang::Rs => {
            let (is_pub, s) = if let Some(r) = t.strip_prefix("pub(crate) ") {
                (true, r)
            } else if let Some(r) = t.strip_prefix("pub(super) ") {
                (true, r)
            } else if let Some(r) = t.strip_prefix("pub ") {
                (true, r)
            } else {
                (false, t)
            };
            let s = s.strip_prefix("unsafe ").unwrap_or(s);
            let s = s.strip_prefix("const ").unwrap_or(s);
            let s = s.strip_prefix("async ").unwrap_or(s);
            if let Some(r) = s.strip_prefix("fn ") {
                return take_ident(r).map(|n| (Kind::Fn, n, is_pub));
            }
            if let Some(r) = s.strip_prefix("struct ") {
                return take_ident(r).map(|n| (Kind::Class, n, is_pub));
            }
            if let Some(r) = s.strip_prefix("trait ") {
                return take_ident(r).map(|n| (Kind::Class, n, is_pub));
            }
            if let Some(r) = s.strip_prefix("enum ") {
                return take_ident(r).map(|n| (Kind::Type, n, is_pub));
            }
            if let Some(r) = s.strip_prefix("type ") {
                return take_ident(r).map(|n| (Kind::Type, n, is_pub));
            }
            if let Some(r) = t.strip_prefix("macro_rules! ") {
                return take_ident(r).map(|n| (Kind::Fn, n, true));
            }
            None
        }
        Lang::Go => {
            if let Some(r) = t.strip_prefix("func ") {
                let r = if r.starts_with('(') {
                    r.split(')').nth(1).map(str::trim_start).unwrap_or(r)
                } else {
                    r
                };
                return take_ident(r).map(|n| {
                    let exp = n.chars().next().is_some_and(|c| c.is_ascii_uppercase());
                    (Kind::Fn, n, exp)
                });
            }
            if let Some(r) = t.strip_prefix("type ") {
                if r.starts_with('(') {
                    return None;
                }
                return take_ident(r).map(|n| {
                    let k = if r.contains("struct") || r.contains("interface") {
                        Kind::Class
                    } else {
                        Kind::Type
                    };
                    let exp = n.chars().next().is_some_and(|c| c.is_ascii_uppercase());
                    (k, n, exp)
                });
            }
            None
        }
        Lang::C => {
            if t.is_empty() || is_comment(t, Lang::C) || t.starts_with('#') {
                return None;
            }
            // Function-pointer typedef: `typedef int8_t (*bmp280_read_fp)(...);`
            if let Some(rest) = t.strip_prefix("typedef ") {
                if let Some(fp_pos) = rest.find("(*") {
                    let after_star = rest[fp_pos + 2..].trim_start();
                    if let Some(name) = take_ident(after_star) {
                        return Some((Kind::Type, name, true));
                    }
                }
                // Single-line `typedef ... alias;` (no `{`, or `{ ... } alias;`).
                if rest.ends_with(';') && !rest.contains('(') {
                    let no_semi = rest.trim_end_matches(';').trim_end();
                    let name = no_semi
                        .rsplit(|c: char| !is_ident_char(c))
                        .next()
                        .unwrap_or("");
                    if !name.is_empty()
                        && name
                            .bytes()
                            .next()
                            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                        && !matches!(name, "struct" | "enum" | "union")
                    {
                        return Some((Kind::Type, name.to_string(), true));
                    }
                }
                return None;
            }
            if let Some(r) = t.strip_prefix("struct ") {
                if r.contains('{') || r.ends_with(';') {
                    return take_ident(r).map(|n| (Kind::Class, n, false));
                }
            }
            if let Some(r) = t.strip_prefix("union ") {
                if r.contains('{') || r.ends_with(';') {
                    return take_ident(r).map(|n| (Kind::Type, n, false));
                }
            }
            if let Some(r) = t.strip_prefix("enum ") {
                if r.contains('{') || r.ends_with(';') {
                    return take_ident(r).map(|n| (Kind::Type, n, false));
                }
            }
            if let Some(r) = t.strip_prefix("class ") {
                if !r.ends_with(';') {
                    return take_ident(r).map(|n| (Kind::Class, n, false));
                }
                return take_ident(r).map(|n| (Kind::Class, n, false));
            }
            // Top-level C/C++ function definition, prototype, or out-of-line Class::Method / ctor / dtor:
            //   `ret_type name(...) {` | `ret_type Class::Method(...)` | `Class::Class(...)` | `Class::~Class()`
            if !line.starts_with(' ') && !line.starts_with('\t') && t.contains('(') {
                if let Some(paren) = t.find('(') {
                    let before = t[..paren].trim_end();
                    let name = before
                        .rsplit(|c: char| !is_ident_char(c))
                        .next()
                        .unwrap_or("");
                    if name.len() >= 2
                        && !matches!(
                            name,
                            "if" | "for"
                                | "while"
                                | "switch"
                                | "return"
                                | "sizeof"
                                | "else"
                                | "catch"
                                | "defined"
                        )
                        && name
                            .bytes()
                            .next()
                            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                    {
                        let raw_prefix = before[..before.len() - name.len()].trim_end();
                        let after_paren = &t[paren..];
                        let ok_tail = !after_paren.ends_with(',') || after_paren.contains('(');
                        if ok_tail {
                            // C++ out-of-line destructor: `Class::~Class(...)`
                            if let Some(cls_part) = raw_prefix.strip_suffix("::~") {
                                let cls_trim = cls_part.trim();
                                if is_valid_c_prefix(cls_trim) {
                                    return Some((Kind::Fn, format!("~{name}"), true));
                                }
                            }
                            // C++ out-of-line constructor: `Class::Class(...)` (no return type before `Class::`)
                            if let Some(cls_part) = raw_prefix.strip_suffix("::") {
                                let cls_trim = cls_part.trim();
                                let cls_base = cls_trim.split('<').next().unwrap_or(cls_trim);
                                let cls_ident =
                                    cls_base.rsplit("::").next().unwrap_or(cls_base).trim();
                                if !cls_trim.contains(' ')
                                    && !cls_trim.contains('\t')
                                    && cls_ident == name
                                    && is_valid_c_prefix(cls_trim)
                                {
                                    return Some((Kind::Fn, name.to_string(), true));
                                }
                            }
                            let prefix = raw_prefix.trim();
                            // If qualified (`Ret Class::Method`), require a return type token before `Class::`.
                            let qual_ok = if prefix.ends_with("::") {
                                prefix.contains(' ')
                                    || prefix.contains('\t')
                                    || prefix.contains('*')
                                    || prefix.contains('&')
                            } else {
                                true
                            };
                            if qual_ok && is_valid_c_prefix(prefix) {
                                let is_exp = !prefix.starts_with("static ");
                                return Some((Kind::Fn, name.to_string(), is_exp));
                            }
                        }
                    }
                }
            }
            None
        }
        Lang::Md => {
            if t.starts_with("# ") || t.starts_with("## ") || t.starts_with("### ") {
                let heading = t.trim_start_matches('#').trim();
                if !heading.is_empty() {
                    let short = heading.chars().take(48).collect::<String>();
                    return Some((Kind::Heading, short, false));
                }
            }
            None
        }
        Lang::Sql => {
            let low = t.to_ascii_lowercase();
            let rest = low.strip_prefix("create ")?;
            let rest = rest.strip_prefix("or replace ").unwrap_or(rest);
            let rest = rest
                .strip_prefix("temp ")
                .or_else(|| rest.strip_prefix("temporary "))
                .unwrap_or(rest);
            let (kind, kw_len) = if rest.starts_with("table ") {
                (Kind::Class, 6)
            } else if rest.starts_with("view ") {
                (Kind::Class, 5)
            } else if rest.starts_with("function ") {
                (Kind::Fn, 9)
            } else if rest.starts_with("index ") {
                (Kind::Type, 6)
            } else {
                return None;
            };
            let after_kw = rest[kw_len..].trim_start();
            let after_kw = after_kw.strip_prefix("if not exists ").unwrap_or(after_kw);
            let orig_off = t.len() - after_kw.len();
            let name_part = t[orig_off..]
                .split(['(', ' ', '\t', ';'])
                .next()
                .unwrap_or("");
            let clean = name_part
                .rsplit('.')
                .next()
                .unwrap_or(name_part)
                .trim_matches(['"', '`', '[', ']']);
            if clean.len() >= 2 {
                Some((kind, clean.to_string(), true))
            } else {
                None
            }
        }
        Lang::Toml => {
            if let Some(inner) = t.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                let clean = inner.trim().trim_matches(['[', ']']);
                if !clean.is_empty() && !clean.contains(' ') {
                    return Some((Kind::Type, clean.to_string(), false));
                }
            }
            None
        }
        Lang::Java | Lang::CSharp => {
            let mut is_pub = false;
            let mut s = t;
            loop {
                if let Some(r) = s.strip_prefix("public ") {
                    is_pub = true;
                    s = r;
                } else if let Some(r) = s
                    .strip_prefix("private ")
                    .or_else(|| s.strip_prefix("protected "))
                    .or_else(|| s.strip_prefix("internal "))
                    .or_else(|| s.strip_prefix("static "))
                    .or_else(|| s.strip_prefix("final "))
                    .or_else(|| s.strip_prefix("abstract "))
                    .or_else(|| s.strip_prefix("sealed "))
                    .or_else(|| s.strip_prefix("partial "))
                    .or_else(|| s.strip_prefix("async "))
                    .or_else(|| s.strip_prefix("override "))
                    .or_else(|| s.strip_prefix("virtual "))
                {
                    s = r;
                } else {
                    break;
                }
            }
            for (kw, kind) in [
                ("class ", Kind::Class),
                ("interface ", Kind::Class),
                ("record ", Kind::Class),
                ("struct ", Kind::Class),
                ("enum ", Kind::Type),
            ] {
                if let Some(r) = s.strip_prefix(kw) {
                    return take_ident(r).map(|n| (kind, n, is_pub));
                }
            }
            if !s.starts_with("return ")
                && !s.starts_with("if ")
                && !s.starts_with("for ")
                && !s.starts_with("while ")
                && !s.starts_with("switch ")
                && !s.starts_with("new ")
                && !s.contains('=')
            {
                if let Some(paren) = s.find('(') {
                    let before = s[..paren].trim_end();
                    let name = before.split_whitespace().last().unwrap_or("");
                    if before.contains(' ')
                        && !name.is_empty()
                        && name
                            .bytes()
                            .next()
                            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    {
                        return Some((Kind::Fn, name.to_string(), is_pub));
                    }
                }
            }
            None
        }
        Lang::Kotlin => {
            let is_pub = !t.starts_with("private ") && !t.starts_with("protected ");
            let mut s = t;
            for _ in 0..4 {
                if let Some(r) = s
                    .strip_prefix("public ")
                    .or_else(|| s.strip_prefix("private "))
                    .or_else(|| s.strip_prefix("protected "))
                    .or_else(|| s.strip_prefix("internal "))
                    .or_else(|| s.strip_prefix("open "))
                    .or_else(|| s.strip_prefix("abstract "))
                    .or_else(|| s.strip_prefix("sealed "))
                    .or_else(|| s.strip_prefix("data "))
                    .or_else(|| s.strip_prefix("suspend "))
                    .or_else(|| s.strip_prefix("override "))
                    .or_else(|| s.strip_prefix("inline "))
                {
                    s = r;
                } else {
                    break;
                }
            }
            for (kw, kind) in [
                ("fun ", Kind::Fn),
                ("class ", Kind::Class),
                ("interface ", Kind::Class),
                ("object ", Kind::Class),
                ("typealias ", Kind::Type),
            ] {
                if let Some(r) = s.strip_prefix(kw) {
                    let r = r
                        .strip_prefix('<')
                        .and_then(|x| x.split_once('>').map(|(_, rest)| rest.trim_start()))
                        .unwrap_or(r);
                    return take_ident(r).map(|n| (kind, n, is_pub));
                }
            }
            None
        }
        Lang::Php => {
            let is_pub = !t.starts_with("private ") && !t.starts_with("protected ");
            let mut s = t;
            for _ in 0..4 {
                if let Some(r) = s
                    .strip_prefix("public ")
                    .or_else(|| s.strip_prefix("private "))
                    .or_else(|| s.strip_prefix("protected "))
                    .or_else(|| s.strip_prefix("static "))
                    .or_else(|| s.strip_prefix("final "))
                    .or_else(|| s.strip_prefix("abstract "))
                {
                    s = r;
                } else {
                    break;
                }
            }
            for (kw, kind) in [
                ("function ", Kind::Fn),
                ("class ", Kind::Class),
                ("interface ", Kind::Class),
                ("trait ", Kind::Class),
                ("enum ", Kind::Type),
            ] {
                if let Some(r) = s.strip_prefix(kw) {
                    return take_ident(r.trim_start_matches('&')).map(|n| (kind, n, is_pub));
                }
            }
            None
        }
        Lang::Ruby => {
            if let Some(r) = t.strip_prefix("def ") {
                let r = r.strip_prefix("self.").unwrap_or(r);
                return take_ident(r).map(|n| (Kind::Fn, n, true));
            }
            if let Some(r) = t
                .strip_prefix("class ")
                .or_else(|| t.strip_prefix("module "))
            {
                return take_ident(r).map(|n| (Kind::Class, n, true));
            }
            None
        }
        Lang::Swift => {
            let is_pub = t.starts_with("public ") || t.starts_with("open ");
            let mut s = t;
            for _ in 0..4 {
                if let Some(r) = s
                    .strip_prefix("public ")
                    .or_else(|| s.strip_prefix("open "))
                    .or_else(|| s.strip_prefix("private "))
                    .or_else(|| s.strip_prefix("fileprivate "))
                    .or_else(|| s.strip_prefix("internal "))
                    .or_else(|| s.strip_prefix("static "))
                    .or_else(|| s.strip_prefix("final "))
                    .or_else(|| s.strip_prefix("override "))
                    .or_else(|| s.strip_prefix("mutating "))
                {
                    s = r;
                } else {
                    break;
                }
            }
            for (kw, kind) in [
                ("func ", Kind::Fn),
                ("class ", Kind::Class),
                ("struct ", Kind::Class),
                ("protocol ", Kind::Class),
                ("actor ", Kind::Class),
                ("enum ", Kind::Type),
                ("typealias ", Kind::Type),
            ] {
                if let Some(r) = s.strip_prefix(kw) {
                    return take_ident(r).map(|n| (kind, n, is_pub));
                }
            }
            None
        }
        Lang::Slint => {
            let (is_exp, s) = match t.strip_prefix("export ") {
                Some(r) => (true, r),
                None => (false, t),
            };
            if let Some(r) = s.strip_prefix("component ") {
                return take_ident(r).map(|n| (Kind::Class, n, is_exp));
            }
            if let Some(r) = s.strip_prefix("global ") {
                return take_ident(r).map(|n| (Kind::Class, n, is_exp));
            }
            if let Some(r) = s.strip_prefix("struct ") {
                return take_ident(r).map(|n| (Kind::Type, n, is_exp));
            }
            None
        }
    }
}
