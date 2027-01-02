use super::langs::take_ident;
use super::Lang;

pub(super) fn extract_js_spec(t: &str) -> Option<&str> {
    if (t.starts_with("import ") || t.starts_with("export ")) && t.contains(" from ") {
        let pos = t.rfind(['\'', '"'])?;
        let start = t[..pos].rfind(['\'', '"'])?;
        return Some(&t[start + 1..pos]);
    }
    None
}

pub(super) fn extract_relative_import(t: &str, lang: Lang) -> Option<String> {
    match lang {
        Lang::Js => {
            if (t.starts_with("import ") || t.starts_with("export ")) && t.contains(" from ") {
                let pos = t.rfind(['\'', '"'])?;
                let start = t[..pos].rfind(['\'', '"'])?;
                let spec = &t[start + 1..pos];
                if spec.starts_with("./") || spec.starts_with("../") {
                    return Some(spec.to_string());
                }
            }
        }
        Lang::Py => {
            if let Some(r) = t.strip_prefix("from ") {
                let mod_part = r.split_whitespace().next()?;
                if mod_part.starts_with('.') {
                    let dots = mod_part.bytes().take_while(|&b| b == b'.').count();
                    let rest = &mod_part[dots..];
                    let mut prefix = String::new();
                    for _ in 1..dots {
                        prefix.push_str("../");
                    }
                    if rest.is_empty() {
                        return Some(if prefix.is_empty() {
                            ".".to_string()
                        } else {
                            prefix
                        });
                    }
                    return Some(format!("{prefix}{}", rest.replace('.', "/")));
                }
            }
        }
        _ => {}
    }
    None
}

pub(super) fn extract_imports(t: &str, lang: Lang) -> Vec<String> {
    let mut out = Vec::new();
    match lang {
        Lang::Py => {
            if let Some(r) = t.strip_prefix("from ") {
                if let Some(mod_part) = r.split_whitespace().next() {
                    if let Some(last) = mod_part.trim_start_matches('.').split('.').next_back() {
                        if !last.is_empty() {
                            out.push(last.to_string());
                        }
                    }
                }
            } else if let Some(r) = t.strip_prefix("import ") {
                if let Some(mod_part) = r.split_whitespace().next() {
                    if let Some(last) = mod_part.split('.').next_back() {
                        out.push(last.trim_end_matches(',').to_string());
                    }
                }
            }
        }
        Lang::Js => {
            if (t.starts_with("import ") || t.starts_with("export ")) && t.contains(" from ") {
                if let Some(pos) = t.rfind(['\'', '"']) {
                    let before = &t[..pos];
                    if let Some(start) = before.rfind(['\'', '"']) {
                        let spec = &before[start + 1..];
                        if let Some(stem) = spec.rsplit('/').next() {
                            let clean = stem
                                .trim_end_matches(".ts")
                                .trim_end_matches(".tsx")
                                .trim_end_matches(".js");
                            if !clean.is_empty() && clean != "index" {
                                out.push(clean.to_string());
                            }
                        }
                    }
                }
            }
        }
        Lang::Rs => {
            if let Some(r) = t
                .strip_prefix("mod ")
                .or_else(|| t.strip_prefix("pub mod "))
                .or_else(|| t.strip_prefix("pub(crate) mod "))
            {
                if r.trim_end().ends_with(';') {
                    if let Some(id) = take_ident(r) {
                        out.push(id);
                    }
                }
            } else if let Some(r) = t
                .strip_prefix("use ")
                .or_else(|| t.strip_prefix("pub use "))
            {
                for seg in r.split("::").filter(|s| !s.is_empty()) {
                    let s = seg.trim();
                    if let Some(inner) = s.strip_prefix('{') {
                        for item in inner.split(['}', ';']).next().unwrap_or(inner).split(',') {
                            if let Some(id) = take_ident(item.trim()) {
                                if id != "self" && id != "super" && id != "crate" && id != "std" {
                                    out.push(id);
                                }
                            }
                        }
                    } else if let Some(id) = take_ident(s) {
                        if id != "crate" && id != "self" && id != "super" && id != "std" {
                            out.push(id);
                        }
                    }
                }
            }
        }
        Lang::Go => {
            let spec = if let Some(r) = t.strip_prefix("import ") {
                Some(r)
            } else if t.starts_with('"') || t.contains(" \"") {
                Some(t)
            } else {
                None
            };
            if let Some(s) = spec {
                if let Some(pos) = s.rfind('"') {
                    if let Some(start) = s[..pos].rfind('"') {
                        let pkg = &s[start + 1..pos];
                        if let Some(last) = pkg.rsplit('/').next() {
                            if !last.is_empty() && !last.contains('.') {
                                out.push(last.to_string());
                            }
                        }
                    }
                }
            }
        }
        Lang::C => {
            // Local C/C++ `#include "path/Header.hpp"` -> stem for graph edges.
            if let Some(r) = t.strip_prefix("#include") {
                let r = r.trim();
                if let Some(inner) = r.strip_prefix('"').and_then(|s| s.split('"').next()) {
                    if let Some(fname) = inner.rsplit(['/', '\\']).next() {
                        let stem = fname
                            .trim_end_matches(".hpp")
                            .trim_end_matches(".hxx")
                            .trim_end_matches(".hh")
                            .trim_end_matches(".h")
                            .trim_end_matches(".inc");
                        if !stem.is_empty() {
                            out.push(stem.to_string());
                        }
                    }
                }
            }
        }
        Lang::Java | Lang::Kotlin | Lang::Swift => {
            if let Some(r) = t.strip_prefix("import ") {
                let r = r
                    .strip_prefix("static ")
                    .unwrap_or(r)
                    .trim_end_matches(';')
                    .trim();
                if let Some(last) = r.rsplit('.').next() {
                    if let Some(id) = take_ident(last) {
                        out.push(id);
                    }
                }
            }
        }
        Lang::CSharp => {
            if let Some(r) = t.strip_prefix("using ") {
                let r = r
                    .strip_prefix("static ")
                    .unwrap_or(r)
                    .trim_end_matches(';')
                    .trim();
                if let Some(last) = r.rsplit('.').next() {
                    if let Some(id) = take_ident(last) {
                        out.push(id);
                    }
                }
            }
        }
        Lang::Php => {
            if let Some(r) = t.strip_prefix("use ") {
                let r = r.trim_end_matches(';').trim();
                if let Some(last) = r.rsplit('\\').next() {
                    let clean = last.split_whitespace().next().unwrap_or(last);
                    if let Some(id) = take_ident(clean) {
                        out.push(id);
                    }
                }
            }
        }
        Lang::Ruby => {
            if let Some(r) = t
                .strip_prefix("require_relative ")
                .or_else(|| t.strip_prefix("require "))
            {
                if let Some(pos) = r.rfind(['\'', '"']) {
                    if let Some(start) = r[..pos].rfind(['\'', '"']) {
                        let spec = &r[start + 1..pos];
                        if let Some(stem) = spec.rsplit('/').next() {
                            let clean = stem.trim_end_matches(".rb");
                            if !clean.is_empty() {
                                out.push(clean.to_string());
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }
    out
}

pub(super) fn extract_extend(t: &str, lang: Lang) -> Option<String> {
    match lang {
        Lang::Py => {
            if t.starts_with("class ") && t.contains('(') {
                let inside = t.split('(').nth(1)?.split(')').next()?;
                let first = inside.split(',').next()?.trim();
                return take_ident(first);
            }
        }
        Lang::Js => {
            if let Some(pos) = t.find(" extends ") {
                return take_ident(&t[pos + 9..]);
            }
        }
        Lang::Rs => {
            // H062: handle both `impl Trait for Type` and `impl<T> Trait for Type`.
            if let Some(r) = t.strip_prefix("impl ").or_else(|| t.strip_prefix("impl<")) {
                if let Some(pos) = r.find(" for ") {
                    return take_ident(r[pos + 5..].trim());
                }
            }
        }
        Lang::C
            // C++ inheritance: `class Derived : public Base` / `struct Derived : Base`
            if (t.starts_with("class ") || t.starts_with("struct ")) && t.contains(':') && !t.contains("::") => {
                if let Some((_, rhs)) = t.split_once(':') {
                    let base = rhs
                        .trim()
                        .trim_start_matches("public ")
                        .trim_start_matches("protected ")
                        .trim_start_matches("private ")
                        .trim_start_matches("virtual ")
                        .trim();
                    return take_ident(base);
                }
            }
        Lang::Java | Lang::Php => {
            if let Some(pos) = t.find(" extends ") {
                return take_ident(t[pos + 9..].trim());
            }
            if let Some(pos) = t.find(" implements ") {
                return take_ident(t[pos + 12..].trim());
            }
        }
        Lang::CSharp | Lang::Kotlin | Lang::Swift => {
            if (t.contains("class ") || t.contains("struct ") || t.contains("interface ") || t.contains("protocol "))
                && t.contains(':')
            {
                if let Some((_, rhs)) = t.split_once(':') {
                    return take_ident(rhs.trim());
                }
            }
        }
        Lang::Ruby => {
            if let Some(r) = t.strip_prefix("class ") {
                if let Some((_, rhs)) = r.split_once('<') {
                    return take_ident(rhs.trim());
                }
            }
        }
        _ => {}
    }
    None
}

/// H148: skip binary files (`\0` in first 512B) or minified single-line bundles.
pub fn is_binary_or_minified(content: &str) -> bool {
    let prefix = &content.as_bytes()[..content.len().min(512)];
    if prefix.contains(&0) {
        return true;
    }
    if content.len() > 2048 {
        let lines = content.lines().take(20).count().max(1);
        let sample_bytes = content.lines().take(20).map(|l| l.len()).sum::<usize>();
        if sample_bytes / lines > 500 {
            return true;
        }
    }
    false
}

#[inline]
pub(super) fn for_each_call(line: &str, mut f: impl FnMut(&str)) {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'(' {
                f(&line[start..i]);
            }
        } else {
            i += 1;
        }
    }
}
