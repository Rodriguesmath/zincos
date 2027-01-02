use crate::dsl::{bm25_scores, split_ident_tokens};
use crate::graph::{to_b36, Graph, Kind, Op};
use crate::scan::{detect_lang_pub, Lang};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::Path;

/// Extract 1-line signature at (file, 1-based line) without body.
pub fn one_line_sig(path: &Path, line_no: usize) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let lang = detect_lang_pub(path)?;
    let lines: Vec<&str> = raw.lines().collect();
    one_line_sig_lines(&lines, Some(lang), line_no)
}

/// `one_line_sig` over lines the caller already holds.
pub fn one_line_sig_lines(lines: &[&str], lang: Option<Lang>, line_no: usize) -> Option<String> {
    let lang = lang?;
    if line_no == 0 || line_no > lines.len() {
        return None;
    }
    let i = line_no - 1;
    let mut sig = lines[i].trim().to_string();
    let needs_close = match lang {
        Lang::Py => !sig.ends_with(':'),
        Lang::Md => false,
        _ => !sig.contains('{') && !sig.ends_with(';'),
    };
    if needs_close {
        let mut j = i;
        while j + 1 < lines.len() && j - i < 5 {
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
    if sig.len() > 110 {
        sig.truncate(107);
        sig.push_str("...");
    }
    Some(sig)
}

/// The first line of a Python docstring, which begins after the `def` rather than above it.
fn py_docstring(lines: &[&str], line_no: usize) -> Option<String> {
    let mut i = line_no;
    while i < lines.len() && i < line_no + 4 {
        let t = lines[i].trim();
        i += 1;
        let delim = if t.starts_with("\"\"\"") {
            "\"\"\""
        } else if t.starts_with("'''") {
            "'''"
        } else if t.is_empty() || t.ends_with(':') || t.ends_with(',') || t.ends_with(')') {
            continue;
        } else {
            return None;
        };
        let body = t.trim_start_matches(delim);
        let body = body.split(delim).next().unwrap_or("").trim();
        if body.is_empty() {
            // The opener alone: the summary is the next non-empty line.
            while i < lines.len() {
                let next = lines[i].trim();
                i += 1;
                if next.is_empty() {
                    continue;
                }
                let cut = next.split(delim).next().unwrap_or(next).trim();
                return (!cut.is_empty()).then(|| cut.chars().take(80).collect());
            }
            return None;
        }
        return Some(body.chars().take(80).collect());
    }
    None
}

/// The first sentence of a symbol's doc, wherever the language puts it.
///
/// Rust and the `/** ... */` family (C, C++, Java, TS) document an item from above, so the
/// text is outside the definition and no slice of the symbol contains it. Python documents
/// from inside the body, so the summary is the first line of the docstring.
pub fn doc_summary_before(lines: &[&str], line_no: usize, lang: Option<Lang>) -> Option<String> {
    let lang = lang?;
    // Python documents from inside the body, so the prose a caller wants is the first line of
    // the docstring rather than a comment above the definition.
    if matches!(lang, Lang::Py) {
        return py_docstring(lines, line_no);
    }
    let mut i = line_no.checked_sub(1)?;
    let mut text: Option<String> = None;
    while i > 0 {
        let raw = lines[i - 1];
        let t = raw.trim();
        let is_doc = match lang {
            Lang::Rs => t.starts_with("///") || t.starts_with("#["),
            // Ruby documents a method with `#` above it; a shebang and the magic comments a
            // file opens with are about the file, not the item below them.
            Lang::Ruby => {
                t.starts_with('#')
                    && !t.starts_with("#!")
                    && !t.starts_with("# frozen_string_literal")
                    && !t.starts_with("# encoding")
                    && !t.starts_with("# -*-")
            }
            // Go, Java, TS, C#, Kotlin and Swift document with `//` right above the item, the
            // same way Rust uses `///`; missing those lines hides the only sentence that says
            // what the symbol is for.
            _ => {
                t.starts_with("/**")
                    || t.starts_with('*')
                    || t.ends_with("*/")
                    || t.starts_with("//")
            }
        };
        if !is_doc {
            break;
        }
        let body = match lang {
            Lang::Ruby => t.trim_start_matches('#').trim(),
            _ => t
                .trim_start_matches("/**")
                .trim_start_matches("/*!")
                .trim_start_matches("///")
                .trim_start_matches("//")
                .trim_start_matches('*')
                .trim_end_matches("*/")
                .trim(),
        };
        if !body.is_empty() {
            text = Some(body.to_string());
        }
        i -= 1;
    }
    let text = text?;
    // A doxygen tag line (`@param x`) is not a summary.
    if text.starts_with('@') {
        return None;
    }
    let mut d: String = text.chars().take(80).collect();
    if let Some(cut) = d.find(" @") {
        d.truncate(cut);
    }
    let d = d.trim().to_string();
    // A rule of dashes or a box-drawing separator above an item is not a summary.
    if d.is_empty() || !d.chars().any(|c| c.is_alphanumeric()) {
        None
    } else {
        Some(d)
    }
}

/// Extract up to 2 invariant/decision comments (TODO/FIXME/SAFETY/NOTE) from a file.
pub(super) fn decision_notes(path: &Path) -> Vec<String> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut notes = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let t = line.trim();
        if t.contains("TODO") || t.contains("FIXME") || t.contains("SAFETY") || t.contains("NOTE:")
        {
            let snip: String = t.chars().take(90).collect();
            notes.push(format!("L{}:{snip}", idx + 1));
            if notes.len() >= 2 {
                break;
            }
        }
    }
    notes
}

pub(super) fn load_seen(path: &Path) -> HashSet<String> {
    fs::read_to_string(path)
        .map(|s| s.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

pub(super) fn save_seen(path: &Path, seen: &HashSet<String>) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut lines: Vec<&str> = seen.iter().map(String::as_str).collect();
    lines.sort();
    let _ = fs::write(path, lines.join("\n"));
}

const GENERIC_STDLIB_METHODS: &[&str] = &[
    "new",
    "default",
    "clone",
    "fmt",
    "from",
    "into",
    "drop",
    "get",
    "set",
    "insert",
    "remove",
    "delete",
    "clear",
    "push",
    "pop",
    "len",
    "is_empty",
    "contains",
    "contains_key",
    "entry",
    "extend",
    "append",
    "iter",
    "into_iter",
    "next",
    "map",
    "filter",
    "collect",
    "fold",
    "keys",
    "values",
    "items",
    "sort",
    "sort_by",
    "retain",
    "truncate",
    "read",
    "write",
    "flush",
    "open",
    "close",
    "seek",
    "parse",
    "format",
    "to_string",
    "as_str",
    "as_ref",
    "as_mut",
    "split",
    "join",
    "trim",
    "replace",
    "find",
    "count",
    "add",
    "update",
];

fn snippet_calls_ident_kind(snippet: &str, ident: &str) -> (bool, bool) {
    if ident.is_empty() {
        return (false, false);
    }
    let bytes = snippet.as_bytes();
    let pat = ident.as_bytes();
    let mut start = 0usize;
    let mut any_call = false;
    while let Some(pos) = snippet[start..].find(ident) {
        let abs = start + pos;
        let prev_ok =
            abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let end = abs + pat.len();
        if prev_ok {
            // Skip declaration headers (`def ident(`, `fn ident(`, `function ident(`, `class ident(`).
            let mut p = abs;
            while p > 0 && (bytes[p - 1] == b' ' || bytes[p - 1] == b'\t') {
                p -= 1;
            }
            let preceded_by_dot = p > 0 && bytes[p - 1] == b'.';
            let kw_end = p;
            while p > 0 && (bytes[p - 1].is_ascii_alphanumeric() || bytes[p - 1] == b'_') {
                p -= 1;
            }
            let prev_kw = &snippet[p..kw_end];
            let is_decl_kw = matches!(prev_kw, "def" | "fn" | "function" | "class" | "struct");
            if !is_decl_kw {
                let mut j = end;
                while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'(' {
                    any_call = true;
                    if !preceded_by_dot {
                        return (true, true);
                    }
                }
            }
        }
        start = abs + pat.len();
    }
    (any_call, false)
}

pub(super) fn snippet_calls_ident(snippet: &str, ident: &str) -> bool {
    snippet_calls_ident_kind(snippet, ident).0
}

pub(super) fn snippet_line_range(snippet: &str) -> Option<(u32, u32)> {
    let first = snippet.lines().next()?;
    let (_, after_hash) = first.rsplit_once('#')?;
    let range_part = after_hash.split_whitespace().next()?;
    let (a, b) = range_part.split_once('-')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

pub(super) fn snippet_mentions_ident(snippet: &str, ident: &str) -> bool {
    if ident.is_empty() {
        return false;
    }
    let bytes = snippet.as_bytes();
    let pat = ident.as_bytes();
    let mut start = 0usize;
    while let Some(pos) = snippet[start..].find(ident) {
        let abs = start + pos;
        let end = abs + pat.len();
        let prev_ok =
            abs == 0 || !(bytes[abs - 1].is_ascii_alphanumeric() || bytes[abs - 1] == b'_');
        let next_ok =
            end >= bytes.len() || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
        if prev_ok && next_ok {
            return true;
        }
        start = abs + pat.len();
    }
    false
}

/// CoCoMIC-style callee/type dependency signatures scoped to `snippet` (or whole file if None).
/// Includes cross-file calls/imported symbols, plus same-file helper callees defined outside `snippet`.
pub fn deps_for_snippet(
    file_path: &Path,
    snippet: Option<&str>,
    idx_path: &Path,
    limit: usize,
    use_seen: bool,
) -> Option<String> {
    let g = Graph::load(idx_path).ok()?;
    let norm_owned = file_path.to_string_lossy().replace('\\', "/");
    let norm = norm_owned.trim_start_matches("./");
    let fnode = g.nodes.iter().find(|n| {
        n.kind == Kind::File && (norm == n.path || norm.ends_with(&format!("/{}", n.path)))
    })?;
    let repo_root = crate::security::infer_repo_root(idx_path);
    let snip_range = snippet.and_then(snippet_line_range);
    let snip_body = snippet.map(|s| s.split_once('\n').map(|(_, rest)| rest).unwrap_or(s));
    let seen_path = idx_path
        .parent()
        .unwrap_or(Path::new(".zincos"))
        .join("seen.txt");
    let mut session_seen = if use_seen {
        load_seen(&seen_path)
    } else {
        HashSet::new()
    };
    let imported_paths: HashSet<&str> = g.out_adj[fnode.id as usize]
        .iter()
        .filter(|&&(op, _)| op == Op::Import)
        .map(|&(_, dst)| g.nodes[dst as usize].path.as_str())
        .collect();
    let mut lines = Vec::new();
    let mut seen = HashSet::new();
    for &(op, dst) in &g.out_adj[fnode.id as usize] {
        if op != Op::Call && op != Op::Import {
            continue;
        }
        let dn = &g.nodes[dst as usize];
        if dn.kind == Kind::File || !seen.insert(dst) {
            continue;
        }
        let same_file = dn.path == fnode.path;
        if same_file {
            // Only emit same-file callees when scoping to a specific snippet (and outside that snippet's range).
            if op != Op::Call || snippet.is_none() {
                continue;
            }
            if let Some((s, e)) = snip_range {
                if dn.line >= s && dn.line <= e {
                    continue;
                }
            }
        } else if op == Op::Call {
            // Avoid heuristic cross-file collisions on short or ubiquitous stdlib/collection methods
            // (e.g. `seen_rel.insert(...)` colliding with `insert@session/cache.rs`).
            if dn.name.len() <= 2 {
                continue;
            }
            if GENERIC_STDLIB_METHODS.contains(&dn.name.as_str())
                && !imported_paths.contains(dn.path.as_str())
            {
                if let Some(body) = snip_body {
                    let (_, non_dot) = snippet_calls_ident_kind(body, &dn.name);
                    if !non_dot {
                        continue;
                    }
                } else {
                    continue;
                }
            }
        }
        if let Some(body) = snip_body {
            let matched = if op == Op::Call {
                snippet_calls_ident(body, &dn.name)
            } else {
                snippet_mentions_ident(body, &dn.name)
            };
            if !matched {
                continue;
            }
        }
        let skey = format!("{}:{}", dn.path, dn.name);
        if use_seen && !session_seen.insert(skey) {
            continue;
        }
        let p = repo_root
            .as_deref()
            .and_then(|rr| crate::security::resolve_contained_index_path(rr, &dn.path));
        let sig = if let Some(ref p) = p {
            if p.is_file() {
                one_line_sig(p, dn.line as usize).unwrap_or_else(|| dn.name.clone())
            } else {
                dn.name.clone()
            }
        } else {
            dn.name.clone()
        };
        lines.push(format!("  {}@{}#{} | {sig}", dn.name, dn.path, dn.line));
        if lines.len() >= limit {
            break;
        }
    }
    if use_seen {
        save_seen(&seen_path, &session_seen);
    }
    if lines.is_empty() {
        return None;
    }
    Some(format!("DEPS:\n{}\n", lines.join("\n")))
}

/// CoCoMIC-style cross-file callee signatures for an extracted file.
#[allow(dead_code)]
pub fn deps_for_file(
    file_path: &Path,
    idx_path: &Path,
    limit: usize,
    use_seen: bool,
) -> Option<String> {
    deps_for_snippet(file_path, None, idx_path, limit, use_seen)
}

/// Lost-in-the-Middle U-shape ordering: best item at top, #2 at bottom, rest in middle.
pub(super) fn u_shape_order<T>(items: Vec<T>) -> Vec<T> {
    if items.len() <= 2 {
        return items;
    }
    let mut iter = items.into_iter();
    let first = iter.next().unwrap();
    let second = iter.next().unwrap();
    let mut out = vec![first];
    out.extend(iter);
    out.push(second);
    out
}

/// RIG/SPADE: extract key build/test commands from Makefile, package.json, Cargo.toml, pyproject.toml.
pub fn project_targets(root: &Path) -> Vec<String> {
    let mut tgts = Vec::new();
    if let Ok(mk) = fs::read_to_string(root.join("Makefile")) {
        for line in mk.lines() {
            if let Some((name, _)) = line.split_once(':') {
                let t = name.trim();
                if matches!(
                    t,
                    "test"
                        | "check"
                        | "lint"
                        | "build"
                        | "format"
                        | "frontend-test"
                        | "backend-test"
                ) {
                    tgts.push(format!("make {t}"));
                }
            }
        }
    }
    for pkg in ["package.json", "frontend/package.json"] {
        if let Ok(raw) = fs::read_to_string(root.join(pkg)) {
            let mut in_scripts = false;
            for line in raw.lines() {
                let t = line.trim();
                if t.starts_with("\"scripts\"") {
                    in_scripts = true;
                    continue;
                }
                if in_scripts && t.starts_with('}') {
                    break;
                }
                if in_scripts {
                    if let Some((k, _)) = t.split_once(':') {
                        let key = k.trim().trim_matches('"');
                        if matches!(key, "test" | "lint" | "build" | "typecheck") {
                            let label = if pkg.starts_with("frontend/") {
                                format!("pnpm --dir frontend {key}")
                            } else {
                                format!("pnpm {key}")
                            };
                            if !tgts.contains(&label) {
                                tgts.push(label);
                            }
                        }
                    }
                }
            }
        }
    }
    if root.join("Cargo.toml").is_file() {
        tgts.push("cargo test".to_string());
    }
    if (root.join("pyproject.toml").is_file() || root.join("backend/pyproject.toml").is_file())
        && !tgts.iter().any(|x| x.contains("test"))
    {
        tgts.push("pytest".to_string());
    }
    tgts.truncate(4);
    tgts
}

/// Extract query terms from a free-form draft/plan on stdin (Draft-Driven Recall).
pub fn draft_query_from_stdin() -> Result<String, String> {
    let mut buf = String::new();
    io::stdin()
        .read_to_string(&mut buf)
        .map_err(|e| format!("stdin:{e}"))?;
    let mut toks = Vec::new();
    let mut seen = HashSet::new();
    for raw_tok in split_ident_tokens(&buf) {
        if raw_tok.len() >= 3 && seen.insert(raw_tok.clone()) {
            toks.push(raw_tok);
            if toks.len() >= 18 {
                break;
            }
        }
    }
    Ok(toks.join(" "))
}

/// `zincos ctx "<task>" [-i idx] [-b tokens] [--from-stdin]` — SpecRover + CoCoMIC + HCP + REPOREASON.
pub fn cmd_ctx(task: &str, idx_path: &Path, budget_tokens: usize) -> Result<String, String> {
    let idx_bytes = fs::read(idx_path).map_err(|e| crate::tools::index_load_error(idx_path, &e))?;
    let repo_root = crate::security::infer_repo_root_or_cwd(idx_path);
    let seeds = loc_seed_paths(task, idx_path);
    cmd_ctx_from_bytes_seeded(task, &idx_bytes, None, &repo_root, budget_tokens, &seeds)
}

/// The top files `zincos loc` would answer with, in its order.
///
/// `ctx` used to rank files by a BM25 over node *names* plus a random walk, and the two
/// together put `plotting/pygletplot/util.py` first for a question about inequalities
/// while `loc` put `sympy/solvers/inequalities.py` first. The better scorer existed; the
/// context pack now takes its file order from it and uses the walk only to widen.
pub fn loc_seed_paths(task: &str, idx_path: &Path) -> Vec<String> {
    const SEED_FILES: usize = 6;
    let opts = crate::tools::LocOpts::default();
    match crate::tools::cmd_loc(task, idx_path, SEED_FILES, false, &opts) {
        Ok(out) => ctx_seed_paths(&out),
        Err(_) => Vec::new(),
    }
}

/// Files named by a `loc` answer, in order. A `loc` line is `path -> syms`; a marker line
/// starts with `-- ` and carries no path.
pub fn ctx_seed_paths(loc_out: &str) -> Vec<String> {
    loc_out
        .lines()
        .map(str::trim)
        .filter(|l| {
            !l.is_empty() && *l != "0hit" && !l.starts_with("-- ") && !l.starts_with("zconf=")
        })
        .map(|l| l.split_once(" -> ").map(|(p, _)| p).unwrap_or(l).trim())
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Zero-IO variant of `cmd_ctx` operating on an already-loaded index buffer, with the
/// file order handed in by the caller (see [`loc_seed_paths`]). Empty seeds leave the
/// blended score as the only order.
pub fn cmd_ctx_from_bytes_seeded(
    goal: &str,
    idx_bytes: &[u8],
    hist_str: Option<&str>,
    repo_root: &Path,
    budget_tokens: usize,
    seed_paths: &[String],
) -> Result<String, String> {
    let _ = hist_str;
    let g = Graph::load_from_bytes(idx_bytes)
        .map_err(|e| crate::tools::index_bytes_error(idx_bytes.len(), &e))?;
    let seeds = bm25_scores(&g, goal);
    if seeds.iter().all(|&x| x <= 0.0) {
        return Ok("0hit\n".to_string());
    }
    let ranks = g.pagerank_seeded(16, 0.85, Some(&seeds));
    // Two signals, and they disagree about what the caller wants. The random walk from
    // the seeds lands in dense parts of the graph -- `basisdependent.py`, `gamma_matrices`
    // -- while the file that actually matched the words ranks fifth, so the pack answered
    // a question about inequalities with `plotting/pygletplot/util.py`. The walk widens
    // the candidate set; the direct match decides the order.
    let mut direct: BTreeMap<String, f32> = BTreeMap::new();
    let mut spread: BTreeMap<String, f32> = BTreeMap::new();
    let mut file_syms: BTreeMap<String, Vec<(u32, u32, char, String)>> = BTreeMap::new();
    let mut file_id_map: BTreeMap<String, u32> = BTreeMap::new();
    for node in &g.nodes {
        if g.is_noise_node(node.id) {
            continue;
        }
        let s = ranks[node.id as usize];
        let d = seeds[node.id as usize].max(0.0);
        let de = direct.entry(node.path.clone()).or_insert(0.0);
        *de += d;
        let se = spread.entry(node.path.clone()).or_insert(0.0);
        if s > *se {
            *se = s;
        }
        if node.kind == Kind::File {
            file_id_map.insert(node.path.clone(), node.id);
        } else {
            file_syms.entry(node.path.clone()).or_default().push((
                node.id,
                node.line,
                node.kind.as_char(),
                node.name.clone(),
            ));
        }
    }
    // Both signals are normalised before they are mixed: BM25 mass and PageRank mass live
    // on scales three orders of magnitude apart, and an unnormalised sum is just the one
    // with the larger scale.
    let dmax = direct.values().cloned().fold(0.0f32, f32::max).max(1e-6);
    let pmax = spread.values().cloned().fold(0.0f32, f32::max).max(1e-6);
    const SPREAD_WEIGHT: f32 = 0.15;
    // `direct` and `spread` hold the same paths (both are filled in the loop above), so
    // iterating one of them keeps every file exactly once.
    let mut ranked: Vec<(String, f32)> = direct
        .keys()
        .map(|path| {
            let d = direct.get(path).copied().unwrap_or(0.0) / dmax;
            let p = spread.get(path).copied().unwrap_or(0.0) / pmax;
            (path.clone(), d + SPREAD_WEIGHT * p)
        })
        .collect();
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    if !seed_paths.is_empty() {
        // A file the caller's words matched directly outranks one the walk merely reached.
        let mut by_seed: Vec<(String, f32)> = Vec::with_capacity(ranked.len());
        for seed in seed_paths {
            if let Some(pos) = ranked.iter().position(|(p, _score)| p == seed) {
                by_seed.push(ranked.remove(pos));
            }
        }
        by_seed.extend(ranked);
        ranked = by_seed;
    }
    ranked.truncate(6);
    let ordered = u_shape_order(ranked);

    // The floor is real -- a header, one file and one signature do not fit in fewer bytes --
    // but the header used to name the *requested* budget while spending the floor:
    // `--budget 20` answered 508 characters (~127 tokens) under a `[U-shape,20t]` label.
    // Name what was spent whenever the two differ.
    const BUDGET_FLOOR_TOKENS: usize = 120;
    let budget_bytes = budget_tokens
        .clamp(BUDGET_FLOOR_TOKENS, 1_000_000)
        .saturating_mul(4);
    // A header cut mid-word (`...solving inequalities of absolute`) reads as a bug in the
    // answer rather than as a budget. Cut at the last whole word and say it was cut.
    let label: String = {
        const HEAD_CHARS: usize = 48;
        let head: String = goal.chars().take(HEAD_CHARS).collect();
        if goal.chars().count() > HEAD_CHARS {
            match head.rsplit_once(' ') {
                Some((whole, _)) => format!("{whole}..."),
                None => format!("{head}..."),
            }
        } else {
            head
        }
    };
    let budget_label = if budget_tokens < BUDGET_FLOOR_TOKENS {
        format!("{BUDGET_FLOOR_TOKENS}t (floor; asked {budget_tokens})")
    } else {
        format!("{budget_tokens}t")
    };
    let mut out = format!("CTX:{label} [U-shape,{budget_label}]\n");
    let mut dep_seen = HashSet::new();
    let mut deps = Vec::new();
    let mut shown_files = 0usize;
    let mut caller_set = HashSet::new();
    let mut test_set = HashSet::new();

    for (path, _) in ordered {
        let mut block = format!("@ {path}\n");
        let p_opt = crate::security::resolve_contained_index_path(repo_root, &path);
        if let Some(ref p) = p_opt {
            for note in decision_notes(p) {
                block.push_str(&format!("  WHY {note}\n"));
            }
        }
        if let Some(syms) = file_syms.get_mut(&path) {
            syms.sort_by_key(|x| x.1);
            // One read per file: the signature and its doc both live in these lines, and the
            // rows used to re-open the file once per symbol.
            let lang = p_opt.as_deref().and_then(detect_lang_pub);
            let file_lines: Option<Vec<String>> = p_opt
                .as_deref()
                .filter(|p| p.is_file())
                .and_then(|p| fs::read_to_string(p).ok())
                .map(|t| t.lines().map(str::to_string).collect());
            for (sid, ln, k, name) in syms.iter().take(4) {
                let (sig, doc) = match &file_lines {
                    Some(lines) => {
                        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
                        let sig = one_line_sig_lines(&refs, lang, *ln as usize)
                            .unwrap_or_else(|| name.clone());
                        // The doc line is the densest sentence a file has about a symbol, and
                        // a pack of signatures without it makes the caller guess what each one
                        // is for. Only the first line, only 80 chars.
                        let doc = doc_summary_before(&refs, *ln as usize, lang);
                        (sig, doc)
                    }
                    None => (name.clone(), None),
                };
                match doc {
                    Some(d) => {
                        block.push_str(&format!("  {}:{k}@{ln} {sig} -- {d}\n", to_b36(*sid)))
                    }
                    None => block.push_str(&format!("  {}:{k}@{ln} {sig}\n", to_b36(*sid))),
                }
            }
        }
        // A path with no symbol under it says nothing: `@ sympy/solvers/__init__.py` on its
        // own line was a file the caller had to look up to learn he had learned nothing.
        if block.lines().count() < 2 {
            continue;
        }
        if out.len() + block.len() > budget_bytes {
            break;
        }
        out.push_str(&block);
        shown_files += 1;

        if let Some(&fid) = file_id_map.get(&path) {
            for &(_, src) in &g.in_adj[fid as usize] {
                let sn = &g.nodes[src as usize];
                if sn.path == path {
                    continue;
                }
                let low = sn.path.to_lowercase();
                if low.contains(".test.") || low.contains(".spec.") || low.contains("test_") {
                    test_set.insert(sn.path.clone());
                } else if !g.is_noise_node(src) {
                    caller_set.insert(sn.path.clone());
                }
            }
            for &(op, dst) in &g.out_adj[fid as usize] {
                if op == Op::Call && deps.len() < 6 {
                    let dn = &g.nodes[dst as usize];
                    if dn.path != path && !g.is_noise_node(dst) && dep_seen.insert(dst) {
                        deps.push(format!("  {}@{}#{}", dn.name, dn.path, dn.line));
                    }
                }
            }
        }
    }

    if !deps.is_empty() && out.len() + 20 < budget_bytes {
        out.push_str("DEPS:\n");
        for d in deps {
            if out.len() + d.len() + 1 > budget_bytes {
                break;
            }
            out.push_str(&d);
            out.push('\n');
        }
    }
    let tgts = project_targets(repo_root);
    if !tgts.is_empty() {
        out.push_str(&format!("TGT:{}\n", tgts.join(" | ")));
    }
    // REPOREASON aggregation summary line
    // `AGG: 3f 29c 2t` asked the reader to guess three abbreviations.
    out.push_str(&format!(
        "AGG: {shown_files} files, {} callers, {} tests\n",
        caller_set.len(),
        test_set.len()
    ));
    Ok(out)
}

#[cfg(test)]
mod doc_tests {
    use super::doc_summary_before;
    use crate::scan::Lang;

    /// The doc line is outside the definition in Rust and in the `/** */` family, so a pack of
    /// signatures without it makes the caller guess what each symbol is for.
    #[test]
    fn the_doc_summary_is_the_first_sentence_above_the_item() {
        let src = vec![
            "/// Fast BM25 over the SoA slices.",
            "/// Second line is detail, not the summary.",
            "#[inline]",
            "pub fn bm25_fast_loc() {}",
        ];
        assert_eq!(
            doc_summary_before(&src, 4, Some(Lang::Rs)).as_deref(),
            Some("Fast BM25 over the SoA slices.")
        );

        // A blank line detaches it, exactly as rustc treats it.
        let detached = vec!["/// Old docs.", "", "pub fn f() {}"];
        assert_eq!(doc_summary_before(&detached, 3, Some(Lang::Rs)), None);

        // JSDoc: the summary is the first `* ` line, not the opener or the closer.
        let ts = vec![
            "/**",
            " * Parse the build args.",
            " * @param argv",
            " */",
            "function f() {}",
        ];
        assert_eq!(
            doc_summary_before(&ts, 5, Some(Lang::Js)).as_deref(),
            Some("Parse the build args.")
        );

        // A doxygen tag is not a summary.
        let tag_only = vec!["/** @param x the thing", " */", "fn f() {}"];
        assert_eq!(doc_summary_before(&tag_only, 3, Some(Lang::C)), None);
    }

    /// Go and the `//` family document above the item with line comments; without them `sig`
    /// shows `func Open(name string) (*DB, error)` and nothing about what Open is for.
    #[test]
    fn a_line_comment_documents_go_and_the_slash_slash_family() {
        let go = vec![
            "// Open opens the named database, creating it when missing.",
            "// It is safe for concurrent use.",
            "func Open(name string) (*DB, error) {",
        ];
        assert_eq!(
            doc_summary_before(&go, 3, Some(Lang::Go)).as_deref(),
            Some("Open opens the named database, creating it when missing.")
        );

        // A separator rule is not prose.
        let ruled = vec!["// ----------", "func f() {}"];
        assert_eq!(doc_summary_before(&ruled, 2, Some(Lang::Go)), None);

        // Rust keeps `//` out of the doc: only `///` documents there.
        let rust_plain = vec!["// just a note", "pub fn f() {}"];
        assert_eq!(doc_summary_before(&rust_plain, 2, Some(Lang::Rs)), None);

        // Ruby documents a method with `#` above it.
        let rb = vec![
            "# Close the handle and flush pending writes.",
            "# Safe to call twice.",
            "def close",
        ];
        assert_eq!(
            doc_summary_before(&rb, 3, Some(Lang::Ruby)).as_deref(),
            Some("Close the handle and flush pending writes.")
        );
        // A shebang is not a doc comment for the method below it.
        let shebang = vec!["#!/usr/bin/env ruby", "def f", "end"];
        assert_eq!(doc_summary_before(&shebang, 2, Some(Lang::Ruby)), None);
    }
}

#[cfg(test)]
mod py_doc_tests {
    use super::doc_summary_before;
    use crate::scan::Lang;

    /// Python documents from inside the body, so a signature list without the docstring hides
    /// the one line that says what the function is for.
    #[test]
    fn a_python_docstring_is_read_from_inside_the_body() {
        let one_liner = vec![
            "def dup_add_term(f, c, i, K):",
            "    \"\"\"Add c*x**i to f.\"\"\"",
            "    return f",
        ];
        assert_eq!(
            doc_summary_before(&one_liner, 1, Some(Lang::Py)).as_deref(),
            Some("Add c*x**i to f.")
        );

        // A multi-line signature puts the docstring after the colon line.
        let multi = vec![
            "def compute(",
            "    value,",
            "):",
            "    \"\"\"Compute the thing.\"\"\"",
        ];
        assert_eq!(
            doc_summary_before(&multi, 1, Some(Lang::Py)).as_deref(),
            Some("Compute the thing.")
        );

        // Opener alone: the summary is the next line.
        let block = vec![
            "def f():",
            "    \"\"\"",
            "    Summarise the block.",
            "    \"\"\"",
            "    pass",
        ];
        assert_eq!(
            doc_summary_before(&block, 1, Some(Lang::Py)).as_deref(),
            Some("Summarise the block.")
        );

        // No docstring at all stays silent instead of inventing one.
        let bare = vec!["def f():", "    return 1"];
        assert_eq!(doc_summary_before(&bare, 1, Some(Lang::Py)), None);
    }
}
