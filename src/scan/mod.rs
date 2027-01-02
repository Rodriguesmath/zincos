use crate::graph::{FxHashMap, FxHashSet, Graph, Kind, Op};
use std::fs;
use std::path::Path;

pub(super) const SKIP_DIRS: &[&str] = &[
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

pub(super) const MAX_FILE_BYTES: u64 = 512 * 1024;
const MAX_CALLS_PER_FILE: usize = 240;

const STOPWORDS: &[&str] = &[
    "get", "set", "new", "run", "len", "str", "int", "err", "log", "map", "key", "val", "var",
    "let", "def", "for", "try", "add", "pop", "has", "out", "tmp", "res", "req", "ret", "idx",
    "num", "min", "max", "all", "any", "sum", "fmt", "use", "pub", "mod", "box", "vec", "opt",
    "arg", "cmd", "url", "dir", "pos", "end", "top", "row", "col", "img", "src", "dst", "buf",
    "data", "item", "list", "dict", "name", "type", "code", "line", "path", "file", "test", "init",
    "self", "this", "none", "null", "true", "false", "main", "open", "read", "next", "push",
    "sort", "join", "find", "trim", "from", "into", "with", "then", "else", "elif", "case", "loop",
    "send", "recv", "drop", "copy", "move", "size", "keys", "vals", "text", "info", "warn", "note",
    "args", "props", "state", "style", "class", "value", "error", "index", "count", "start",
    "close", "write", "print", "parse", "match", "check", "apply", "clone", "strip", "split",
    "range", "items",
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Py,
    Js,
    Rs,
    Go,
    C,
    Java,
    CSharp,
    Kotlin,
    Php,
    Ruby,
    Swift,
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

mod comments;
mod imports;
mod langs;
#[cfg(test)]
mod tests;
mod walk;

pub use comments::{strip_comments_keep_strings, strip_comments_line};
#[cfg(test)]
use imports::is_binary_or_minified;
use imports::{
    extract_extend, extract_imports, extract_js_spec, extract_relative_import, for_each_call,
};
use langs::{detect_lang, extract_def, is_comment};
#[allow(unused_imports)]
pub use langs::{extract_c_typedef_closing, extract_cpp_member_def, is_valid_c_prefix};
use walk::walk;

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
    for idx in [
        "/index.ts",
        "/index.tsx",
        "/index.js",
        "/index.jsx",
        "/__init__.py",
    ] {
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
            format!(
                "{neg}{}",
                body.trim_start_matches('/').trim_end_matches('/')
            )
        })
        .filter(|l| !l.is_empty() && l != "!")
        .take(128)
        .collect()
}

fn load_ts_aliases(root: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for cfg in ["tsconfig.json", "frontend/tsconfig.json", "jsconfig.json"] {
        let Ok(raw) = fs::read_to_string(root.join(cfg)) else {
            continue;
        };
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
    let mut imported_file_ids: FxHashSet<u32> = FxHashSet::default();
    for fd in &files_data {
        if fd.lang == Lang::Md {
            continue;
        }
        let mut emitted = 0usize;
        seen_call_targets.clear();
        imported_file_ids.clear();
        for line in fd.content.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || is_comment(trimmed, fd.lang) {
                continue;
            }
            let mut matched_rel = false;
            if let Some(rel_spec) = extract_relative_import(trimmed, fd.lang) {
                if let Some(tid) = resolve_rel_spec(&fd.rel, &rel_spec, &file_by_rel) {
                    let op = if trimmed.starts_with("export ") {
                        Op::Export
                    } else {
                        Op::Import
                    };
                    g.add_edge(fd.file_id, op, tid);
                    imported_file_ids.insert(tid);
                    matched_rel = true;
                }
            } else if fd.lang == Lang::Js && !ts_aliases.is_empty() {
                if let Some(spec) = extract_js_spec(trimmed) {
                    for (ak, av) in &ts_aliases {
                        if let Some(rest) = spec.strip_prefix(ak.as_str()) {
                            let target = format!("{av}{rest}");
                            if let Some(tid) = resolve_rel_spec("", &target, &file_by_rel) {
                                let op = if trimmed.starts_with("export ") {
                                    Op::Export
                                } else {
                                    Op::Import
                                };
                                g.add_edge(fd.file_id, op, tid);
                                imported_file_ids.insert(tid);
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
                        imported_file_ids.insert(target_file);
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
                            if let Some(&fid) =
                                file_by_rel.get(g.nodes[ids[0] as usize].path.as_str())
                            {
                                imported_file_ids.insert(fid);
                            }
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
                    if emitted >= MAX_CALLS_PER_FILE || ident.len() < 4 || stopwords.contains(ident)
                    {
                        return;
                    }
                    if let Some(ids) = sym_by_name.get(ident) {
                        if ids.len() <= 2 {
                            let cands: Vec<u32> = ids
                                .iter()
                                .copied()
                                .filter(|&tid| {
                                    let k = g.nodes[tid as usize].kind;
                                    k == Kind::Fn || k == Kind::Class
                                })
                                .collect();
                            // Disambiguate 2-way homonyms: same file > imported file > unique top-level package.
                            let resolved: Vec<u32> = if cands.len() == 2 {
                                let local: Vec<u32> = cands
                                    .iter()
                                    .copied()
                                    .filter(|&tid| g.nodes[tid as usize].path == fd.rel)
                                    .collect();
                                if !local.is_empty() {
                                    local
                                } else {
                                    let imported: Vec<u32> = cands
                                        .iter()
                                        .copied()
                                        .filter(|&tid| {
                                            file_by_rel
                                                .get(g.nodes[tid as usize].path.as_str())
                                                .is_some_and(|fid| imported_file_ids.contains(fid))
                                        })
                                        .collect();
                                    if !imported.is_empty() {
                                        imported
                                    } else if let Some((caller_pkg, _)) = fd.rel.split_once('/') {
                                        let same_pkg: Vec<u32> = cands
                                            .iter()
                                            .copied()
                                            .filter(|&tid| {
                                                g.nodes[tid as usize]
                                                    .path
                                                    .split_once('/')
                                                    .is_some_and(|(p, _)| p == caller_pkg)
                                            })
                                            .collect();
                                        if same_pkg.len() == 1 {
                                            same_pkg
                                        } else {
                                            cands
                                        }
                                    } else {
                                        cands
                                    }
                                }
                            } else {
                                cands
                            };
                            for tid in resolved {
                                if seen_call_targets.insert(tid) {
                                    g.add_edge(fd.file_id, Op::Call, tid);
                                    emitted += 1;
                                }
                            }
                        }
                    }
                });
                // Non-call function references (callbacks / function pointers, e.g. `= cb`, `(cb`, `, cb`)
                // Restricted to unique cross-file Fn symbols (len >= 6) to avoid noise.
                let b = trimmed.as_bytes();
                let mut k = 0usize;
                while k < b.len() && emitted < MAX_CALLS_PER_FILE {
                    if b[k].is_ascii_alphabetic() || b[k] == b'_' {
                        let s = k;
                        k += 1;
                        while k < b.len() && (b[k].is_ascii_alphanumeric() || b[k] == b'_') {
                            k += 1;
                        }
                        if k - s >= 6 {
                            let mut prev_i = s;
                            while prev_i > 0 && (b[prev_i - 1] == b' ' || b[prev_i - 1] == b'\t') {
                                prev_i -= 1;
                            }
                            let prev_ch = if prev_i > 0 {
                                Some(b[prev_i - 1])
                            } else {
                                None
                            };
                            let mut next_i = k;
                            while next_i < b.len() && (b[next_i] == b' ' || b[next_i] == b'\t') {
                                next_i += 1;
                            }
                            let next_ch = b.get(next_i).copied();
                            if matches!(prev_ch, Some(b'=' | b',' | b'(' | b':'))
                                && next_ch != Some(b'(')
                            {
                                let ident = &trimmed[s..k];
                                if !stopwords.contains(ident) {
                                    if let Some(ids) = sym_by_name.get(ident) {
                                        if ids.len() == 1 {
                                            let tid = ids[0];
                                            if g.nodes[tid as usize].kind == Kind::Fn
                                                && g.nodes[tid as usize].path != fd.rel
                                                && seen_call_targets.insert(tid)
                                            {
                                                g.add_edge(fd.file_id, Op::Call, tid);
                                                emitted += 1;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        k += 1;
                    }
                }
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

/// One definition with the line range it occupies in the source.
///
/// `Node` in the index stores only the definition *line*, so every surface that wants to
/// say how big a symbol is -- `sig`, `m`, the brief's slice header, the "you are inside
/// X" note when an agent guesses a line number -- has to recompute the end from the file.
/// Doing it here, from the same `extract_def` the indexer uses, keeps the answer identical
/// to what was indexed instead of to a second opinion about it.
///
/// The end is the line before the next definition at the same or a lower nesting depth, or
/// end-of-file. Nesting is approximated by indentation width, which is exact for the
/// brace-less languages and good enough where every surface only reports a range for
/// navigation: a range that is one definition too wide still contains the code an agent
/// asked for, and the alternative -- claiming a function ends four lines into its own body
/// -- does not.
#[derive(Debug, Clone)]
pub struct DefSpan {
    pub kind: char,
    pub name: String,
    pub start: usize,
    pub end: usize,
}

/// Definitions in `raw` with their line ranges. `start` is 1-based, `end` inclusive.
pub fn def_spans(raw: &str, lang: Lang) -> Vec<DefSpan> {
    let mut out: Vec<(usize, char, String, usize)> = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        if let Some((kind, name, _)) = extract_def_pub(line, lang) {
            let indent = line.len() - line.trim_start().len();
            out.push((idx + 1, kind.as_char(), name, indent));
        }
    }
    let total = raw.lines().count().max(1);
    let src: Vec<&str> = raw.lines().collect();
    let mut spans = Vec::with_capacity(out.len());
    for i in 0..out.len() {
        let (start, kind, ref name, indent) = out[i];
        let mut end = total;
        for &(next_start, _, _, next_indent) in &out[i + 1..] {
            if next_indent <= indent {
                end = next_start.saturating_sub(1).max(start);
                break;
            }
        }
        // Indentation alone cannot see a block's end in a brace language: a `struct` whose
        // methods sit inside a following `impl` has no same-indent successor, so the span
        // ran to the end of the file (`RegexCompiler` at 8 was reported as `L8-552` when it
        // closes at 14). The closing brace is the fact; take whichever end is earlier, so a
        // structural guess can never widen a range past what the syntax says.
        if let Some(brace) = brace_span_end(&src, start, lang) {
            end = end.min(brace);
        }
        // The next definition's line is not the last line of this one: the blank lines and
        // the doc block that introduce the next symbol belong to neither, and reporting
        // them inflates every range a caller uses to decide what to read. A function
        // followed by `///` comments was reported as running twenty-five lines past its own
        // closing brace, which is exactly the kind of range that sends a reader to the
        // wrong place.
        while end > start && src.get(end - 1).is_some_and(|l| is_blank_or_comment(l)) {
            end -= 1;
        }
        spans.push(DefSpan {
            kind,
            name: name.clone(),
            start,
            end,
        });
    }
    spans
}

/// True when the language delimits a definition with braces rather than with `end`/dedent.
fn uses_braces(lang: Lang) -> bool {
    matches!(
        lang,
        Lang::Js
            | Lang::Rs
            | Lang::Go
            | Lang::C
            | Lang::Java
            | Lang::CSharp
            | Lang::Kotlin
            | Lang::Php
            | Lang::Swift
            | Lang::Slint
    )
}

/// Braces inside a literal open or close nothing: a `'}'` in a message used to end a span
/// on the line it appears in (`alpha` above `let c = '}';` was reported as `L1-2`), and a
/// `'{'` opened one that never closed.
fn brace_deltas(line: &str) -> (i32, i32) {
    let cs: Vec<char> = line.chars().collect();
    let (mut open, mut close) = (0, 0);
    let mut i = 0;
    while i < cs.len() {
        match cs[i] {
            '"' => {
                i += 1;
                while i < cs.len() {
                    if cs[i] == '\\' {
                        i += 2;
                        continue;
                    }
                    if cs[i] == '"' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
            }
            '\'' => {
                // `'x'` / `'\x'` is a character literal; `'a` on its own is a lifetime and
                // carries no closing quote here.
                let mut j = i + 1;
                if j < cs.len() && cs[j] == '\\' {
                    j += 2;
                } else {
                    j += 1;
                }
                if j < cs.len() && cs[j] == '\'' {
                    i = j + 1;
                } else {
                    i += 1;
                }
            }
            '{' => {
                open += 1;
                i += 1;
            }
            '}' => {
                close += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    (open, close)
}

/// The line where the block opened on `start` closes, if the language uses braces and the
/// block is balanced before EOF.
fn brace_span_end(src: &[&str], start: usize, lang: Lang) -> Option<usize> {
    if !uses_braces(lang) {
        return None;
    }
    let mut depth = 0i32;
    let mut opened = false;
    for (i, line) in src.iter().enumerate().skip(start - 1) {
        let (open, close) = brace_deltas(line);
        if open > 0 {
            opened = true;
        }
        depth += open - close;
        if opened && depth <= 0 {
            return Some(i + 1);
        }
    }
    None
}

/// A line that carries no code: blank, or a comment in the syntaxes the scanner knows.
/// Used only to trim a range's tail, so a false positive costs one line of the range and a
/// false negative swallows the next symbol's documentation.
fn is_blank_or_comment(line: &str) -> bool {
    let t = line.trim();
    t.is_empty()
        || t.starts_with("//")
        || t.starts_with("/*")
        || t.starts_with('*')
        || t.starts_with('#')
        || t.starts_with("--")
        || t.starts_with("'''")
        || t.starts_with("\"\"\"")
}

/// The innermost definition containing `line`, if any.
pub fn enclosing_def(spans: &[DefSpan], line: usize) -> Option<&DefSpan> {
    spans
        .iter()
        .filter(|s| s.start <= line && line <= s.end)
        .max_by_key(|s| s.start)
}
