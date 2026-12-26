use crate::graph::{FxHashMap, FxHashSet, Graph, Kind, Op};
use std::fs;
use std::path::Path;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    "venv",
    ".agents",
    "graphify-out",
    ".zincos",
    ".next",
    "coverage",
    ".cache",
    ".pytest_cache",
    ".ruff_cache",
    "site-packages",
    "dist-packages",
    "doxygen",
    "CMSIS",
    "managed_components",
    ".worktrees",
    "worktrees",
    "workspaces",
];

const MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_CALLS_PER_FILE: usize = 240;

const STOPWORDS: &[&str] = &[
    "get", "set", "new", "run", "len", "str", "int", "err", "log", "map", "key", "val", "var",
    "let", "def", "for", "try", "add", "pop", "has", "out", "tmp", "res", "req", "ret", "idx",
    "num", "min", "max", "all", "any", "sum", "fmt", "use", "pub", "mod", "box", "vec", "opt",
    "arg", "cmd", "url", "dir", "pos", "end", "top", "row", "col", "img", "src", "dst", "buf",
    "data", "item", "list", "dict", "name", "type", "code", "line", "path", "file", "test", "init",
    "self", "this", "none", "null", "true", "false", "main", "open", "read", "next", "push", "sort",
    "join", "find", "trim", "from", "into", "with", "then", "else", "elif", "case", "loop", "send",
    "recv", "drop", "copy", "move", "size", "keys", "vals", "text", "info", "warn", "note", "args",
    "props", "state", "style", "class", "value", "error", "index", "count", "start", "close", "write",
    "print", "parse", "match", "check", "apply", "clone", "strip", "split", "range", "items",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Py,
    Js,
    Rs,
    Go,
    C,
    Md,
    Sql,
    Toml,
    Slint,
}

pub fn is_skipped_dir(name: &str) -> bool {
    SKIP_DIRS.contains(&name)
}

/// Minimal glob match supporting `*` (any chars) and `?` (one char), ASCII case-insensitive.
pub fn glob_match(pat: &str, text: &str) -> bool {
    let (p, t) = (pat.as_bytes(), text.as_bytes());
    let (mut pi, mut ti, mut star, mut matched) = (0usize, 0usize, None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            pi += 1;
            matched = ti;
        } else if let Some(sp) = star {
            pi = sp + 1;
            matched += 1;
            ti = matched;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// `.gitignore` matcher supporting exact names, `*`/`?` globs, and `!` negations (last match wins).
pub fn is_gitignored(ignored: &[String], name: &str, rel: &str) -> bool {
    let mut hit = false;
    for ig in ignored {
        let (neg, pat) = match ig.strip_prefix('!') {
            Some(r) => (true, r),
            None => (false, ig.as_str()),
        };
        let pat_clean = pat.strip_prefix("**/").unwrap_or(pat);
        let matched = pat_clean == name
            || pat_clean == rel
            || (pat_clean.contains('*') || pat_clean.contains('?'))
                && (glob_match(pat_clean, name) || glob_match(pat_clean, rel));
        if matched {
            hit = !neg;
        }
    }
    hit
}

pub fn is_venv_dir(path: &Path) -> bool {
    path.join("pyvenv.cfg").is_file()
}

pub fn detect_lang_pub(path: &Path) -> Option<Lang> {
    detect_lang(path)
}

pub fn extract_def_pub(line: &str, lang: Lang) -> Option<(Kind, String, bool)> {
    extract_def(line, lang)
}

/// Strip line/block comments and blank out string/char literal bodies for comment-safe scanning.
/// Preserves `in_block` state across lines for `/* ... */` languages.
pub fn strip_comments_line(line: &str, lang: Lang, in_block: &mut bool) -> String {
    if matches!(lang, Lang::Md | Lang::Toml) {
        return line.to_string();
    }
    if lang == Lang::Py {
        let mut out = String::with_capacity(line.len());
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                out.push(' ');
                if b == b'\\' && i + 1 < bytes.len() {
                    out.push(' ');
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if b == b'#' {
                break;
            }
            if b == b'"' || b == b'\'' {
                quote = Some(b);
                out.push(' ');
                i += 1;
                continue;
            }
            out.push(line[i..].chars().next().unwrap_or(' '));
            i += line[i..].chars().next().map_or(1, char::len_utf8);
        }
        return out;
    }

    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if *in_block {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                *in_block = false;
                out.push_str("  ");
                i += 2;
            } else {
                let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
                out.push(' ');
                i += ch_len;
            }
            continue;
        }
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                out.push_str("  ");
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
                out.push(' ');
            } else {
                let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
                out.push(' ');
                i += ch_len;
                continue;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            *in_block = true;
            out.push_str("  ");
            i += 2;
            continue;
        }
        if b == b'"' {
            quote = Some(b);
            out.push(' ');
            i += 1;
            continue;
        }
        if b == b'\'' {
            if lang == Lang::Rs {
                // In Rust, `'` is a char literal only when closed as `'x'` or `'\...'`;
                // otherwise it is a lifetime (`'a`, `'_`, `'static`) or loop label (`'outer:`).
                let is_char_lit = (i + 2 < bytes.len() && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'')
                    || (i + 3 < bytes.len()
                        && bytes[i + 1] == b'\\'
                        && bytes[i + 2..].iter().take(6).any(|&c| c == b'\''));
                if !is_char_lit {
                    out.push('\'');
                    i += 1;
                    continue;
                }
            }
            quote = Some(b);
            out.push(' ');
            i += 1;
            continue;
        }
        let ch = line[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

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
        .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .next()
        .unwrap_or("");
    if name.len() < 2
        || !name
            .bytes()
            .next()
            .map_or(false, |b| b.is_ascii_alphabetic() || b == b'_')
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
    let first_decl = s.split(',').next().unwrap_or(s).trim().trim_start_matches('*').trim();
    let name = take_ident(first_decl)?;
    let tail = first_decl[name.len()..].trim();
    if tail.is_empty()
        || tail.starts_with("__attribute__")
        || tail.starts_with('[')
    {
        Some((Kind::Type, name, true))
    } else {
        None
    }
}

fn detect_lang(path: &Path) -> Option<Lang> {
    let name = path.file_name()?.to_str()?;
    if name.ends_with(".min.js") || name.ends_with(".min.css") || name.ends_with(".d.ts") {
        return None;
    }
    match path.extension()?.to_str()? {
        "py" => Some(Lang::Py),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => Some(Lang::Js),
        "rs" => Some(Lang::Rs),
        "go" => Some(Lang::Go),
        "c" | "h" | "cpp" | "hpp" | "cc" | "cxx" | "hh" | "hxx" => Some(Lang::C),
        "md" => Some(Lang::Md),
        "sql" => Some(Lang::Sql),
        "toml" => Some(Lang::Toml),
        "slint" => Some(Lang::Slint),
        _ => None,
    }
}

pub struct FileData {
    file_id: u32,
    rel: String,
    lang: Lang,
    content: String,
}

fn norm_rel_join(from_rel: &str, spec: &str) -> String {
    let mut parts: Vec<&str> = match from_rel.rsplit_once('/') {
        Some((dir, _)) => dir.split('/').filter(|s| !s.is_empty()).collect(),
        None => Vec::new(),
    };
    for seg in spec.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn resolve_rel_spec(from_rel: &str, spec: &str, by_path: &FxHashMap<String, u32>) -> Option<u32> {
    let base = norm_rel_join(from_rel, spec);
    if let Some(&id) = by_path.get(&base) {
        return Some(id);
    }
    for ext in [".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".py"] {
        if let Some(&id) = by_path.get(&format!("{base}{ext}")) {
            return Some(id);
        }
    }
    for idx in ["/index.ts", "/index.tsx", "/index.js", "/index.jsx", "/__init__.py"] {
        if let Some(&id) = by_path.get(&format!("{base}{idx}")) {
            return Some(id);
        }
    }
    None
}

pub fn load_simple_gitignore(root: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(root.join(".gitignore")) else {
        return Vec::new();
    };
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| {
            let (neg, body) = match l.strip_prefix('!') {
                Some(r) => ("!", r),
                None => ("", l),
            };
            format!("{neg}{}", body.trim_start_matches('/').trim_end_matches('/'))
        })
        .filter(|l| !l.is_empty() && l != "!")
        .take(128)
        .collect()
}

fn load_ts_aliases(root: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for cfg in ["tsconfig.json", "frontend/tsconfig.json", "jsconfig.json"] {
        let Ok(raw) = fs::read_to_string(root.join(cfg)) else { continue };
        let prefix = if cfg.contains('/') {
            format!("{}/", cfg.rsplit_once('/').unwrap().0)
        } else {
            String::new()
        };
        for line in raw.lines() {
            let t = line.trim();
            if t.contains("/*") && t.contains(':') {
                if let Some((k, v)) = t.split_once(':') {
                    let key = k.trim().trim_matches('"').trim_end_matches('*').to_string();
                    let val = v
                        .trim()
                        .trim_start_matches('[')
                        .trim_end_matches([',', ']'])
                        .trim()
                        .trim_matches('"')
                        .trim_end_matches('*')
                        .trim_start_matches("./")
                        .to_string();
                    if !key.is_empty() && !val.is_empty() {
                        out.push((key, format!("{prefix}{val}")));
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
pub fn scan_dir(root: &Path) -> Graph {
    scan_dir_with_inv(root, None)
}

pub fn scan_dir_with_inv(root: &Path, inv_path: Option<&Path>) -> Graph {
    let mut g = Graph::default();
    let mut files_data: Vec<FileData> = Vec::new();
    let mut sym_by_name: FxHashMap<String, Vec<u32>> = FxHashMap::default();
    let mut file_by_stem: FxHashMap<String, u32> = FxHashMap::default();
    let mut file_by_rel: FxHashMap<String, u32> = FxHashMap::default();
    let stopwords: FxHashSet<&str> = STOPWORDS.iter().copied().collect();
    let ignored = load_simple_gitignore(root);
    let ts_aliases = load_ts_aliases(root);

    walk(
        root,
        root,
        &mut g,
        &mut files_data,
        &mut sym_by_name,
        &mut file_by_stem,
        &mut file_by_rel,
        &ignored,
    );

    // Pass 2: imports (relative + ts aliases first!), barrel re-exports, extends/impl, calls
    let mut seen_call_targets: FxHashSet<u32> = FxHashSet::default();
    for fd in &files_data {
        if fd.lang == Lang::Md {
            continue;
        }
        let mut emitted = 0usize;
        seen_call_targets.clear();
        for line in fd.content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || is_comment(trimmed, fd.lang) {
                continue;
            }
            let mut matched_rel = false;
            if let Some(rel_spec) = extract_relative_import(trimmed, fd.lang) {
                if let Some(tid) = resolve_rel_spec(&fd.rel, &rel_spec, &file_by_rel) {
                    let op = if trimmed.starts_with("export ") { Op::Export } else { Op::Import };
                    g.add_edge(fd.file_id, op, tid);
                    matched_rel = true;
                }
            } else if fd.lang == Lang::Js && !ts_aliases.is_empty() {
                if let Some(spec) = extract_js_spec(trimmed) {
                    for (ak, av) in &ts_aliases {
                        if let Some(rest) = spec.strip_prefix(ak.as_str()) {
                            let target = format!("{av}{rest}");
                            if let Some(tid) = resolve_rel_spec("", &target, &file_by_rel) {
                                let op = if trimmed.starts_with("export ") { Op::Export } else { Op::Import };
                                g.add_edge(fd.file_id, op, tid);
                                matched_rel = true;
                                break;
                            }
                        }
                    }
                }
            }
            if !matched_rel {
                for imp in extract_imports(trimmed, fd.lang) {
                    if let Some(&target_file) = file_by_stem.get(&imp) {
                        g.add_edge(fd.file_id, Op::Import, target_file);
                        // In C/C++, `#include "Foo.hpp"` also implies dependency on `class Foo`
                        // when header and class share the same stem (e.g. DspEngine.hpp -> DspEngine).
                        if fd.lang == Lang::C {
                            if let Some(ids) = sym_by_name.get(&imp) {
                                let class_ids: Vec<u32> = ids
                                    .iter()
                                    .copied()
                                    .filter(|&tid| g.nodes[tid as usize].kind == Kind::Class)
                                    .collect();
                                if class_ids.len() <= 2 {
                                    for tid in class_ids {
                                        g.add_edge(fd.file_id, Op::Import, tid);
                                    }
                                }
                            }
                        }
                    } else if let Some(ids) = sym_by_name.get(&imp) {
                        if ids.len() == 1 {
                            g.add_edge(fd.file_id, Op::Import, ids[0]);
                        }
                    }
                }
            }
            // Inheritance / impl
            if let Some(base) = extract_extend(trimmed, fd.lang) {
                if let Some(ids) = sym_by_name.get(&base) {
                    if ids.len() <= 2 {
                        for &tid in ids {
                            g.add_edge(fd.file_id, Op::Extend, tid);
                        }
                    }
                }
            }
            // Calls: ident followed by '(' (zero-alloc)
            if emitted < MAX_CALLS_PER_FILE {
                for_each_call(trimmed, |ident| {
                    if emitted >= MAX_CALLS_PER_FILE || ident.len() < 4 || stopwords.contains(ident) {
                        return;
                    }
                    if let Some(ids) = sym_by_name.get(ident) {
                        if ids.len() <= 2 {
                            for &tid in ids {
                                if (g.nodes[tid as usize].kind == Kind::Fn
                                    || g.nodes[tid as usize].kind == Kind::Class)
                                    && seen_call_targets.insert(tid)
                                {
                                    g.add_edge(fd.file_id, Op::Call, tid);
                                    emitted += 1;
                                }
                            }
                        }
                    }
                });
            }
        }
    }

    // H064: in Go, files in the same directory/package share symbols without explicit imports.
    // Link small Go packages (2..=12 non-noise files) in a sparse ring + chord so PPR sees package peers.
    {
        let mut go_pkgs: FxHashMap<&str, Vec<u32>> = FxHashMap::default();
        for fd in &files_data {
            if fd.lang == Lang::Go && !Graph::is_noise_path(&fd.rel) {
                let dir = fd.rel.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
                go_pkgs.entry(dir).or_default().push(fd.file_id);
            }
        }
        for ids in go_pkgs.values() {
            let n = ids.len();
            if !(2..=12).contains(&n) {
                continue;
            }
            for i in 0..n {
                let a = ids[i];
                let b = ids[(i + 1) % n];
                g.add_edge(a, Op::Import, b);
                if n > 2 {
                    g.add_edge(b, Op::Import, a);
                }
            }
        }
    }

    // Single-pass ZINV2 build directly from already-loaded file contents (0 extra open/read!)
    if let Some(inv_p) = inv_path {
        let mut docs: Vec<(&str, &str)> = files_data
            .iter()
            .filter(|fd| fd.lang != Lang::Md && !Graph::is_noise_path(&fd.rel))
            .map(|fd| (fd.rel.as_str(), fd.content.as_str()))
            .collect();
        docs.sort_by(|a, b| a.0.cmp(b.0));
        let _ = crate::intel::build_inv_from_mem(&docs, inv_p);
    }

    g.reorder_by_pagerank()
}

fn collect_scan_candidates(
    root: &Path,
    dir: &Path,
    ignored: &[String],
    out: &mut Vec<(String, String, std::path::PathBuf, Lang)>,
) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let local_ignored: Vec<String>;
    let eff_ignored: &[String] = if dir != root && dir.join(".gitignore").is_file() {
        let mut merged = ignored.to_vec();
        let dir_rel = dir.strip_prefix(root).unwrap_or(dir).to_string_lossy().replace('\\', "/");
        for pat in load_simple_gitignore(dir) {
            if pat.contains('/') {
                merged.push(format!("{dir_rel}/{pat}"));
            } else {
                merged.push(pat);
            }
        }
        local_ignored = merged;
        &local_ignored
    } else {
        ignored
    };
    let has_ig = !eff_ignored.is_empty();
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
        if ft.is_dir() {
            if SKIP_DIRS.contains(&name) || name.starts_with('.') || is_venv_dir(&p) {
                continue;
            }
            if has_ig {
                let rel_s = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
                if is_gitignored(eff_ignored, name, &rel_s) {
                    continue;
                }
            }
            subdirs.push(p);
        } else if ft.is_file() {
            let Some(lang) = detect_lang(&p) else { continue };
            let rel_s = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
            if has_ig && is_gitignored(eff_ignored, name, &rel_s) {
                continue;
            }
            let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
            out.push((rel_s, stem, p, lang));
        }
    }
    for sub in subdirs {
        collect_scan_candidates(root, &sub, eff_ignored, out);
    }
}

struct ParsedFile {
    rel: String,
    stem: String,
    lang: Lang,
    content: String,
    defs: Vec<(u32, Kind, String, bool)>,
}

fn parse_one_file(rel: &str, stem: &str, p: &Path, lang: Lang) -> Option<ParsedFile> {
    let meta = fs::metadata(p).ok()?;
    if meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let content = fs::read_to_string(p).ok()?;
    // H148: skip binary/minified files (\0 in prefix or very long average line length).
    if is_binary_or_minified(&content) {
        return None;
    }
    let mut defs = Vec::new();
    let mut skip_next_rs_fn = false;
    let mut in_go_type_block = false;
    let mut in_block_comment = false;
    let mut c_typedef_depth: usize = 0;
    let mut in_c_typedef = false;
    let mut c_typedef_start: u32 = 0;
    let mut c_typedef_saw_brace = false;
    let mut c_typedef_awaiting_alias = false;
    let mut c_brace_depth: usize = 0;
    let mut cur_cpp_class: Option<(String, usize)> = None;
    let mut pending_cpp_class: Option<String> = None;
    for (idx, line) in content.lines().enumerate() {
        let lt = line.trim();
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
            continue;
        }
        let line_no = (idx + 1) as u32;
        if lang == Lang::C {
            let depth_before = c_brace_depth;
            let update_c_braces = |s: &str, d: &mut usize, cur: &mut Option<(String, usize)>| {
                for b in s.bytes() {
                    if b == b'{' {
                        *d += 1;
                    } else if b == b'}' {
                        *d = d.saturating_sub(1);
                        if let Some((_, open_d)) = cur.as_ref() {
                            if *d <= *open_d {
                                *cur = None;
                            }
                        }
                    }
                }
            };
            if in_c_typedef {
                if c_typedef_awaiting_alias {
                    if eff_trim.contains(';') {
                        if let Some((k, n, exp)) = extract_c_typedef_closing(eff_trim) {
                            defs.push((c_typedef_start, k, n, exp));
                        }
                        in_c_typedef = false;
                        c_typedef_awaiting_alias = false;
                        c_typedef_saw_brace = false;
                    }
                    update_c_braces(eff_line, &mut c_brace_depth, &mut cur_cpp_class);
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
                        if let Some((k, n, exp)) = extract_c_typedef_closing(eff_trim) {
                            defs.push((c_typedef_start, k, n, exp));
                        }
                        in_c_typedef = false;
                        c_typedef_saw_brace = false;
                    } else {
                        c_typedef_awaiting_alias = true;
                    }
                } else if !c_typedef_saw_brace && eff_trim.ends_with(';') && c_typedef_depth == 0 {
                    in_c_typedef = false;
                }
                update_c_braces(eff_line, &mut c_brace_depth, &mut cur_cpp_class);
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
                c_typedef_start = line_no;
                c_typedef_saw_brace = opens > 0;
                c_typedef_awaiting_alias = false;
                in_c_typedef = true;
                update_c_braces(eff_line, &mut c_brace_depth, &mut cur_cpp_class);
                continue;
            }
            if let Some(cls) = pending_cpp_class.clone() {
                if eff_trim.contains('{') {
                    cur_cpp_class = Some((cls, depth_before));
                    pending_cpp_class = None;
                    update_c_braces(eff_line, &mut c_brace_depth, &mut cur_cpp_class);
                    continue;
                } else if eff_trim.contains(';') {
                    pending_cpp_class = None;
                }
            }
            if let Some((ref cls, open_d)) = cur_cpp_class {
                if depth_before == open_d + 1 {
                    if let Some((kind, name, is_export)) = extract_cpp_member_def(eff_trim, cls) {
                        defs.push((line_no, kind, name, is_export));
                    }
                }
                update_c_braces(eff_line, &mut c_brace_depth, &mut cur_cpp_class);
                continue;
            }
            if depth_before == 0 {
                if let Some((kind, name, is_export)) = extract_def(eff_line, lang) {
                    defs.push((line_no, kind, name.clone(), is_export));
                    if kind == Kind::Class && (eff_trim.starts_with("class ") || eff_trim.starts_with("struct ")) {
                        if eff_trim.contains('{') {
                            cur_cpp_class = Some((name, depth_before));
                        } else if !eff_trim.ends_with(';') {
                            pending_cpp_class = Some(name);
                        }
                    }
                }
            }
            update_c_braces(eff_line, &mut c_brace_depth, &mut cur_cpp_class);
            continue;
        }
        if lang == Lang::Rs {
            if lt.starts_with("#[cfg(test)]") {
                break;
            }
            if lt.starts_with("#[test]") || lt.starts_with("#[tokio::test") || lt.starts_with("#[async_std::test") {
                skip_next_rs_fn = true;
                continue;
            }
        }
        if lang == Lang::Go {
            if in_go_type_block {
                if lt == ")" || lt.starts_with(')') {
                    in_go_type_block = false;
                } else if !lt.is_empty() && !lt.starts_with("//") && !line.starts_with("\t\t") && !line.starts_with("        ") {
                    if let Some(n) = take_ident(lt) {
                        let k = if lt.contains("struct") || lt.contains("interface") {
                            Kind::Class
                        } else {
                            Kind::Type
                        };
                        let exp = n.chars().next().map_or(false, |c| c.is_ascii_uppercase());
                        defs.push((line_no, k, n, exp));
                    }
                }
                continue;
            }
            if lt.starts_with("type (") || lt == "type(" {
                in_go_type_block = true;
                continue;
            }
        }
        if let Some((kind, name, is_export)) = extract_def(eff_line, lang) {
            if skip_next_rs_fn && kind == Kind::Fn {
                skip_next_rs_fn = false;
                continue;
            }
            skip_next_rs_fn = false;
            defs.push((line_no, kind, name, is_export));
        }
    }
    Some(ParsedFile {
        rel: rel.to_string(),
        stem: stem.to_string(),
        lang,
        content,
        defs,
    })
}

fn walk(
    root: &Path,
    dir: &Path,
    g: &mut Graph,
    files_data: &mut Vec<FileData>,
    sym_by_name: &mut FxHashMap<String, Vec<u32>>,
    file_by_stem: &mut FxHashMap<String, u32>,
    file_by_rel: &mut FxHashMap<String, u32>,
    ignored: &[String],
) {
    let mut cands = Vec::new();
    collect_scan_candidates(root, dir, ignored, &mut cands);
    cands.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let parsed: Vec<ParsedFile> = if cands.len() >= 32 {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8);
        let chunk_sz = (cands.len() + workers - 1) / workers;
        let mut chunks: Vec<Vec<ParsedFile>> = Vec::with_capacity(workers);
        std::thread::scope(|s| {
            let handles: Vec<_> = cands
                .chunks(chunk_sz)
                .map(|chunk| {
                    s.spawn(move || {
                        chunk
                            .iter()
                            .filter_map(|(rel, stem, p, lang)| parse_one_file(rel, stem, p, *lang))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            for h in handles {
                chunks.push(h.join().unwrap_or_default());
            }
        });
        chunks.into_iter().flatten().collect()
    } else {
        cands
            .iter()
            .filter_map(|(rel, stem, p, lang)| parse_one_file(rel, stem, p, *lang))
            .collect()
    };

    for pf in parsed {
        let file_id = g.add_node(Kind::File, pf.stem.clone(), pf.rel.clone(), 1);
        file_by_rel.insert(pf.rel.clone(), file_id);
        if pf.lang != Lang::Md
            && !pf.stem.is_empty()
            && pf.stem != "index"
            && pf.stem != "__init__"
            && pf.stem != "mod"
        {
            file_by_stem.entry(pf.stem).or_insert(file_id);
        }
        for (line_no, kind, name, is_export) in pf.defs {
            let sid = g.add_node(kind, name.clone(), pf.rel.clone(), line_no);
            g.add_edge(file_id, Op::Define, sid);
            if is_export {
                g.add_edge(file_id, Op::Export, sid);
            }
            if name.len() >= 3 {
                sym_by_name.entry(name).or_default().push(sid);
            }
        }
        files_data.push(FileData {
            file_id,
            rel: pf.rel,
            lang: pf.lang,
            content: pf.content,
        });
    }
}

fn is_comment(trimmed: &str, lang: Lang) -> bool {
    match lang {
        Lang::Py => trimmed.starts_with('#'),
        Lang::Md => false,
        _ => trimmed.starts_with("//") || trimmed.starts_with("/*") || trimmed.starts_with('*'),
    }
}

fn take_ident(s: &str) -> Option<String> {
    let end = s
        .char_indices()
        .take_while(|(i, c)| {
            if *i == 0 {
                c.is_ascii_alphabetic() || *c == '_'
            } else {
                c.is_ascii_alphanumeric() || *c == '_'
            }
        })
        .last()
        .map(|(i, c)| i + c.len_utf8())?;
    let id = &s[..end];
    if id.is_empty() { None } else { Some(id.to_string()) }
}

fn extract_def(line: &str, lang: Lang) -> Option<(Kind, String, bool)> {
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
                        let k = if s.contains("=>") { Kind::Fn } else { Kind::Val };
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
                    let exp = n.chars().next().map_or(false, |c| c.is_ascii_uppercase());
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
                    let exp = n.chars().next().map_or(false, |c| c.is_ascii_uppercase());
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
                        .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .next()
                        .unwrap_or("");
                    if !name.is_empty()
                        && name.bytes().next().map_or(false, |b| b.is_ascii_alphabetic() || b == b'_')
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
                        .rsplit(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .next()
                        .unwrap_or("");
                    if name.len() >= 2
                        && !matches!(
                            name,
                            "if" | "for" | "while" | "switch" | "return" | "sizeof" | "else" | "catch" | "defined"
                        )
                        && name
                            .bytes()
                            .next()
                            .map_or(false, |b| b.is_ascii_alphabetic() || b == b'_')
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
                                let cls_ident = cls_base.rsplit("::").next().unwrap_or(cls_base).trim();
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
                                prefix.contains(' ') || prefix.contains('\t') || prefix.contains('*') || prefix.contains('&')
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
            let rest = rest.strip_prefix("temp ").or_else(|| rest.strip_prefix("temporary ")).unwrap_or(rest);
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
            let name_part = t[orig_off..].split(['(', ' ', '\t', ';']).next().unwrap_or("");
            let clean = name_part.rsplit('.').next().unwrap_or(name_part).trim_matches(['"', '`', '[', ']']);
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
        Lang::Slint => {
            let (is_exp, s) = match t.strip_prefix("export ") {
                Some(r) => (true, r),
                None => (false, t),
            };
            if let Some(r) = s.strip_prefix("component ") {
                return take_ident(r).map(|n| (Kind::Class, n, is_exp));
            }
            if let Some(r) = s.strip_prefix("struct ") {
                return take_ident(r).map(|n| (Kind::Type, n, is_exp));
            }
            None
        }
    }
}

fn extract_js_spec(t: &str) -> Option<&str> {
    if (t.starts_with("import ") || t.starts_with("export ")) && t.contains(" from ") {
        let pos = t.rfind(['\'', '"'])?;
        let start = t[..pos].rfind(['\'', '"'])?;
        return Some(&t[start + 1..pos]);
    }
    None
}

fn extract_relative_import(t: &str, lang: Lang) -> Option<String> {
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
                        return Some(if prefix.is_empty() { ".".to_string() } else { prefix });
                    }
                    return Some(format!("{prefix}{}", rest.replace('.', "/")));
                }
            }
        }
        _ => {}
    }
    None
}

fn extract_imports(t: &str, lang: Lang) -> Vec<String> {
    let mut out = Vec::new();
    match lang {
        Lang::Py => {
            if let Some(r) = t.strip_prefix("from ") {
                if let Some(mod_part) = r.split_whitespace().next() {
                    if let Some(last) = mod_part.trim_start_matches('.').split('.').last() {
                        if !last.is_empty() {
                            out.push(last.to_string());
                        }
                    }
                }
            } else if let Some(r) = t.strip_prefix("import ") {
                if let Some(mod_part) = r.split_whitespace().next() {
                    if let Some(last) = mod_part.split('.').last() {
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
                            let clean = stem.trim_end_matches(".ts").trim_end_matches(".tsx").trim_end_matches(".js");
                            if !clean.is_empty() && clean != "index" {
                                out.push(clean.to_string());
                            }
                        }
                    }
                }
            }
        }
        Lang::Rs => {
            if let Some(r) = t.strip_prefix("mod ").or_else(|| t.strip_prefix("pub mod ")).or_else(|| t.strip_prefix("pub(crate) mod ")) {
                if r.trim_end().ends_with(';') {
                    if let Some(id) = take_ident(r) {
                        out.push(id);
                    }
                }
            } else if let Some(r) = t.strip_prefix("use ").or_else(|| t.strip_prefix("pub use ")) {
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
        _ => {}
    }
    out
}

fn extract_extend(t: &str, lang: Lang) -> Option<String> {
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
        Lang::C => {
            // C++ inheritance: `class Derived : public Base` / `struct Derived : Base`
            if (t.starts_with("class ") || t.starts_with("struct ")) && t.contains(':') && !t.contains("::") {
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
fn for_each_call(line: &str, mut f: impl FnMut(&str)) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_def_and_imports_go_rust() {
        // Go methods & types
        assert_eq!(extract_def("func (s *Server) Handle(w ResponseWriter) {", Lang::Go), Some((Kind::Fn, "Handle".into(), true)));
        assert_eq!(extract_def("func helper() {}", Lang::Go), Some((Kind::Fn, "helper".into(), false)));
        assert_eq!(extract_def("type Config struct {", Lang::Go), Some((Kind::Class, "Config".into(), true)));
        assert_eq!(extract_def("type internalCfg struct {", Lang::Go), Some((Kind::Class, "internalCfg".into(), false)));
        assert_eq!(extract_def("pub unsafe fn raw_ptr() {", Lang::Rs), Some((Kind::Fn, "raw_ptr".into(), true)));
        assert_eq!(extract_def("export abstract class BaseSvc {", Lang::Js), Some((Kind::Class, "BaseSvc".into(), true)));
        // Go imports (single & block line)
        assert_eq!(extract_imports(r#"import "github.com/org/repo/pkg/router""#, Lang::Go), vec!["router"]);
        assert_eq!(extract_imports(r#"    mux "github.com/org/repo/http/mux""#, Lang::Go), vec!["mux"]);
        // Rust mod & grouped use
        assert_eq!(extract_imports("mod scanner;", Lang::Rs), vec!["scanner"]);
        assert_eq!(extract_imports("pub mod intel;", Lang::Rs), vec!["intel"]);
        assert_eq!(extract_imports("use crate::graph::{Graph, Kind, Op};", Lang::Rs), vec!["graph", "Graph", "Kind", "Op"]);
        // Rust defs
        assert_eq!(extract_def("pub(crate) async fn run_job() {}", Lang::Rs), Some((Kind::Fn, "run_job".into(), true)));
        assert_eq!(extract_def("pub trait Locator {", Lang::Rs), Some((Kind::Class, "Locator".into(), true)));
        assert_eq!(extract_def("pub enum Status {", Lang::Rs), Some((Kind::Type, "Status".into(), true)));
        // C functions
        assert_eq!(extract_def("int parse_packet(const char *buf) {", Lang::C), Some((Kind::Fn, "parse_packet".into(), true)));
        assert_eq!(extract_def("static void reset_state(void) {", Lang::C), Some((Kind::Fn, "reset_state".into(), false)));
        assert_eq!(extract_def("    if (ok) {", Lang::C), None);
        assert_eq!(extract_def("int forward_decl(int x);", Lang::C), Some((Kind::Fn, "forward_decl".into(), true)));
    }

    #[test]
    fn binary_and_minified_guard_works() {
        assert!(is_binary_or_minified("abc\0def"));
        assert!(is_binary_or_minified(&"x".repeat(3000)));
        assert!(!is_binary_or_minified("fn main() {\n    println!(\"ok\");\n}\n"));
    }

    #[test]
    fn gitignore_globs_negation_and_config_defs_work() {
        let ig = vec!["*.log".to_string(), "!keep.log".to_string(), "dist/**".to_string()];
        assert!(is_gitignored(&ig, "debug.log", "logs/debug.log"));
        assert!(!is_gitignored(&ig, "keep.log", "logs/keep.log"));
        assert!(is_gitignored(&ig, "app.js", "dist/app.js"));
        assert!(!is_gitignored(&ig, "app.js", "src/app.js"));

        assert_eq!(extract_def("CREATE TABLE IF NOT EXISTS users (id INT);", Lang::Sql), Some((Kind::Class, "users".into(), true)));
        assert_eq!(extract_def("CREATE FUNCTION calc_tax(x INT)", Lang::Sql), Some((Kind::Fn, "calc_tax".into(), true)));
        assert_eq!(extract_def("[dependencies]", Lang::Toml), Some((Kind::Type, "dependencies".into(), false)));
        assert_eq!(extract_def("export component AppWindow inherits Window {", Lang::Slint), Some((Kind::Class, "AppWindow".into(), true)));
    }

    #[test]
    fn edge_cases_go_rust_ts_python() {
        // Go interfaces & generics
        assert_eq!(extract_def("type Reader interface {", Lang::Go), Some((Kind::Class, "Reader".into(), true)));
        assert_eq!(extract_def("func Map[T any](xs []T) []T {", Lang::Go), Some((Kind::Fn, "Map".into(), true)));
        // Rust const fn, macro_rules, associated fn
        assert_eq!(extract_def("pub const fn max_buf() -> usize { 4096 }", Lang::Rs), Some((Kind::Fn, "max_buf".into(), true)));
        assert_eq!(extract_def("macro_rules! my_vec {", Lang::Rs), Some((Kind::Fn, "my_vec".into(), true)));
        assert_eq!(extract_def("impl Server { fn start(&self) {", Lang::Rs), None);
        // TypeScript declare, enum, async export
        assert_eq!(extract_def("export declare function initApp(): void;", Lang::Js), Some((Kind::Fn, "initApp".into(), true)));
        assert_eq!(extract_def("export enum Mode {", Lang::Js), Some((Kind::Type, "Mode".into(), true)));
        assert_eq!(extract_def("export async function fetchData(url: string) {", Lang::Js), Some((Kind::Fn, "fetchData".into(), true)));
        // Python async def & class
        assert_eq!(extract_def("async def handle_request(req):", Lang::Py), Some((Kind::Fn, "handle_request".into(), false)));
        assert_eq!(extract_def("def _private_helper():", Lang::Py), Some((Kind::Fn, "_private_helper".into(), false)));
        assert_eq!(extract_def("class HttpAdapter(BaseAdapter):", Lang::Py), Some((Kind::Class, "HttpAdapter".into(), false)));
    }

    #[test]
    fn scan_dir_with_inv_produces_valid_zinv3_index() {
        let tmp = std::env::temp_dir().join(format!("zincos_scan_z3_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("pkg")).unwrap();
        fs::write(tmp.join("pkg/auth.go"), "package pkg\n\ntype (\n\tTokenStore struct{}\n)\nfunc ValidateJWT(tok string) bool { return true }\n").unwrap();
        fs::write(tmp.join("pkg/render.ts"), "export abstract class View {\n  render(): void {}\n}\n").unwrap();
        let inv = tmp.join("idx.inv");
        let g = scan_dir_with_inv(&tmp, Some(&inv));
        assert!(g.nodes.iter().any(|n| n.name == "ValidateJWT"));
        assert!(g.nodes.iter().any(|n| n.name == "TokenStore"));
        assert!(g.nodes.iter().any(|n| n.name == "View"));
        let bytes = fs::read(&inv).unwrap();
        assert!(bytes.starts_with(b"ZINV3\0"), "expected ZINV3 magic");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn scan_dir_with_inv_skips_worktrees_and_workspaces() {
        let tmp = std::env::temp_dir().join(format!("zincos_scan_skip_wt_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".worktrees/clone_a")).unwrap();
        fs::create_dir_all(tmp.join("workspaces/ws_b")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join(".worktrees/clone_a/ignored.rs"), "pub fn shadow_fn_one() {}\n").unwrap();
        fs::write(tmp.join("workspaces/ws_b/ignored.rs"), "pub fn shadow_fn_two() {}\n").unwrap();
        fs::write(tmp.join("src/main.rs"), "pub fn real_src_fn() {}\n").unwrap();
        let g = scan_dir_with_inv(&tmp, None);
        assert!(g.nodes.iter().any(|n| n.name == "real_src_fn"));
        assert!(!g.nodes.iter().any(|n| n.name == "shadow_fn_one"));
        assert!(!g.nodes.iter().any(|n| n.name == "shadow_fn_two"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn c_header_ignores_comments_and_extracts_typedefs_and_prototypes() {
        let content = fs::read_to_string("docs/v1.6/fixtures/c_header_sample.h").unwrap();
        let tmp = std::env::temp_dir().join(format!("zincos_c_hdr_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let hdr = tmp.join("sample.h");
        fs::write(&hdr, &content).unwrap();
        let g = scan_dir_with_inv(&tmp, None);
        let names: Vec<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
        // Negative cases: comment banners and function-like macros must not appear.
        assert!(!names.contains(&"Addresses"), "banner comment leaked: {names:?}");
        assert!(!names.contains(&"Formulas"), "banner comment leaked: {names:?}");
        assert!(!names.contains(&"BMP280_IS_ERR"), "macro leaked: {names:?}");
        // Positive cases: typedefs, function pointer typedef, prototypes.
        assert!(names.contains(&"bmp280_status_t"), "missing enum typedef: {names:?}");
        assert!(names.contains(&"bmp280_t"), "missing struct typedef: {names:?}");
        assert!(names.contains(&"bmp280_read_fp"), "missing fp typedef: {names:?}");
        assert!(names.contains(&"bmp280_init"), "missing prototype: {names:?}");
        assert!(names.contains(&"bmp280_read_data"), "missing multiline prototype: {names:?}");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn tsx_arrow_and_default_export_parser() {
        let content = fs::read_to_string("docs/v1.6/fixtures/LoginPage_sample.tsx").unwrap();
        let tmp = std::env::temp_dir().join(format!("zincos_tsx_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        fs::write(tmp.join("LoginPage.tsx"), &content).unwrap();
        let g = scan_dir_with_inv(&tmp, None);
        let names: Vec<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
        // Negative cases: comments, strings, nested callbacks must not leak.
        assert!(!names.contains(&"FakeCommentedOut"), "comment leaked: {names:?}");
        assert!(!names.contains(&"AlsoCommented"), "block comment leaked: {names:?}");
        assert!(!names.contains(&"notASymbol"), "string literal leaked: {names:?}");
        assert!(!names.contains(&"handleSubmit"), "nested callback leaked: {names:?}");
        // Positive cases: interface, top-level arrow component, exported arrow component.
        assert!(names.contains(&"LoginProps"), "missing interface: {names:?}");
        assert!(names.contains(&"LoginPage"), "missing arrow component: {names:?}");
        assert!(names.contains(&"HelperBadge"), "missing exported arrow component: {names:?}");
        // Anonymous default export.
        assert_eq!(extract_def("export default function() {", Lang::Js), Some((Kind::Fn, "default".into(), true)));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cpp_oop_class_members_out_of_line_methods_and_includes() {
        let tmp = std::env::temp_dir().join(format!("zincos_cpp_oop_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("inc")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(
            tmp.join("inc/DspEngine.hpp"),
            "class DspEngine\n{\npublic:\n    DspEngine();\n    ~DspEngine() = default;\n    void Init(float sr);\n    float ProcessSample(float x);\n    bool IsEnabled(void) const;\nprivate:\n    float sr_;\n    int (*cb_)(int);\n};\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/DspEngine.cpp"),
            "#include \"DspEngine.hpp\"\nDspEngine::DspEngine()\n    : sr_(48000.0f)\n{\n    Init(48000.0f);\n}\nDspEngine::~DspEngine() {}\nvoid DspEngine::Init(float sr) { sr_ = sr; }\nfloat DspEngine::ProcessSample(float x) {\n    if (x > 1.0f) { return 1.0f; }\n    return x;\n}\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/main.cpp"),
            "#include \"DspEngine.hpp\"\nstatic DspEngine gEngine;\nint main() {\n    gEngine.ProcessSample(0.5f);\n    return 0;\n}\n",
        )
        .unwrap();

        let g = scan_dir_with_inv(&tmp, None);
        let names: Vec<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
        assert!(names.contains(&"DspEngine"), "missing class: {names:?}");
        assert!(names.contains(&"~DspEngine"), "missing dtor: {names:?}");
        assert!(names.contains(&"Init"), "missing method Init: {names:?}");
        assert!(names.contains(&"ProcessSample"), "missing method ProcessSample: {names:?}");
        assert!(names.contains(&"IsEnabled"), "missing const method: {names:?}");
        assert!(!names.contains(&"cb_"), "fn pointer field leaked as fn: {names:?}");
        assert!(!names.contains(&"sr_"), "init list member leaked as fn: {names:?}");

        // Verify `#include "DspEngine.hpp"` created an import edge from src/main.cpp to DspEngine class/header.
        let main_id = g.nodes.iter().position(|n| n.kind == Kind::File && n.path == "src/main.cpp").unwrap() as u32;
        let dsp_cls_id = g.nodes.iter().position(|n| n.kind == Kind::Class && n.name == "DspEngine").unwrap() as u32;
        assert!(
            g.edges.iter().any(|e| e.src == main_id && e.dst == dsp_cls_id),
            "expected import edge main.cpp -> DspEngine"
        );
        let _ = fs::remove_dir_all(&tmp);
    }
}
