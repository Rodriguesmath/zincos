use super::extract::extract_from_line;
use super::loc::{cmd_loc, LocOpts};
use super::log_gain;
use super::sig::cmd_sig_opts;
use crate::dsl::split_ident_tokens;
use crate::graph::Graph;
use crate::grep::{collect_code_files, MAX_GREP_FILES};
use crate::scan::{detect_lang_pub, extract_def_pub, load_simple_gitignore, Lang};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;

/// `zincos m <file|dir> [limit] [-b tokens]` — instant symbol skeleton / budget-capped repo map.
pub fn cmd_map(
    target: &Path,
    limit: usize,
    budget_tokens: Option<usize>,
) -> Result<String, String> {
    let budget_bytes = budget_tokens.map(|t| t * 4);
    if target.is_file() {
        let raw = fs::read_to_string(target).map_err(|e| format!("read:{e}"))?;
        let Some(lang) = detect_lang_pub(target) else {
            let lines = raw.lines().count();
            return Ok(format!(
                "{} {}L (no-lang)\n",
                crate::tools::display_path(target),
                lines
            ));
        };
        let mut out = format!(
            "{} {}L\n",
            crate::tools::display_path(target),
            raw.lines().count()
        );
        let mut count = 0;
        // The range is what tells a caller whether reading this symbol is 3 lines or 300,
        // and it comes from the same scanner that built the index rather than a guess.
        let spans = crate::scan::def_spans(&raw, lang);
        let mut ends: BTreeMap<(usize, String), usize> = BTreeMap::new();
        for sp in &spans {
            ends.insert((sp.start, sp.name.clone()), sp.end);
        }
        for (idx, line) in raw.lines().enumerate() {
            if let Some((kind, name, is_exp)) = extract_def_pub(line, lang) {
                let mark = if is_exp { "*" } else { "" };
                let start = idx + 1;
                let range = match ends.get(&(start, name.clone())) {
                    Some(&e) if e > start => format!("L{start}-{e}"),
                    _ => format!("L{start}"),
                };
                let row = format!("{range}:{}:{mark}{name}\n", kind.as_char());
                if let Some(bb) = budget_bytes {
                    if out.len() + row.len() > bb {
                        out.push_str("...\n");
                        break;
                    }
                }
                out.push_str(&row);
                count += 1;
                if count >= limit {
                    out.push_str("...\n");
                    break;
                }
            }
        }
        log_gain("m", raw.len(), out.len());
        return Ok(out);
    }

    if target.is_dir() {
        let mut files = Vec::new();
        let ignored = load_simple_gitignore(target);
        collect_code_files(target, target, &ignored, &mut files, MAX_GREP_FILES);
        // Greedy value/cost knapsack (LongCodeZip) when budget is set
        // `is_noise_path` marks tests, vendored trees and fixtures. They belong in a map,
        // after the code that they exercise: density alone puts a file of twenty tiny test
        // helpers first, which is the opposite of an orientation.
        let mut rows: Vec<(bool, bool, usize, String, String)> = Vec::new();
        for (rel, full) in &files {
            // A heading is not a symbol. A map built for code should not spend its first
            // lines on `CHANGELOG.md: Changelog,[Unreleased],Changed,Added`.
            if matches!(detect_lang_pub(full), Some(crate::scan::Lang::Md)) {
                continue;
            }
            let (value, defs, syms) = crate::intel::file_value_density(full);
            let rest = defs.saturating_sub(syms.len());
            let entry = is_entry_path(rel);
            let mut row = match (syms.is_empty(), rest) {
                (true, _) => format!("{rel}\n"),
                // `(+N)` is what stops a row from lying: six names out of forty looks like a
                // file with six definitions, and the caller then under-reads a fat module.
                (false, 0) => format!("{rel}: {}\n", syms.join(",")),
                (false, rest) => format!("{rel}: {} (+{rest})\n", syms.join(",")),
            };
            if entry {
                // `main.rs` has one definition and therefore no value by any symbol count,
                // yet it is the file an orientation is supposed to start at.
                row = format!("{} [entry]\n", row.trim_end());
            }
            rows.push((Graph::is_noise_path(rel), !entry, value, rel.clone(), row));
        }
        // The order is the whole value of a map: filesystem order put `tests_*` first.
        rows.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(b.2.cmp(&a.2)));
        let mut out = String::new();
        let mut shown = 0usize;
        for (_, _, _, _, row) in rows.iter() {
            if shown >= limit {
                break;
            }
            if let Some(bb) = budget_bytes {
                if out.len() + row.len() > bb {
                    break;
                }
            }
            out.push_str(row);
            shown += 1;
        }
        if shown < rows.len() {
            out.push_str(&hidden_dirs_line(&rows[shown..]));
        }
        // No gain log: no equivalent baseline (nobody reads every file to get a map).
        return Ok(out);
    }

    Err(format!("not found: {}", target.display()))
}

/// `zincos impact [-i idx] [--topo] [git-diff-args...]` — change-impact + UNTESTED + optional topo order.
pub fn cmd_impact(idx_path: &Path, git_args: &[String], topo: bool) -> Result<String, String> {
    let idx_bytes = fs::read(idx_path).map_err(|e| crate::tools::index_load_error(idx_path, &e))?;
    let hist_raw = fs::read_to_string(format!("{}.hist", idx_path.display())).ok();
    let arg_refs: Vec<&str> = git_args.iter().map(String::as_str).collect();
    cmd_impact_from_bytes(idx_path, &idx_bytes, hist_raw.as_deref(), &arg_refs, topo)
}

/// Zero-IO variant of `cmd_impact` operating on already-loaded index and history buffers.
pub fn cmd_impact_from_bytes(
    idx_path: &Path,
    idx_bytes: &[u8],
    hist_str: Option<&str>,
    git_args: &[&str],
    topo: bool,
) -> Result<String, String> {
    let g = Graph::load_from_bytes(idx_bytes)
        .map_err(|e| crate::tools::index_bytes_error(idx_bytes.len(), &e))?;
    let inferred_root = crate::security::infer_repo_root(idx_path).filter(|p| p.is_dir());
    let mut cmd = Command::new("git");
    if let Some(ref root) = inferred_root {
        cmd.current_dir(root);
    }
    cmd.arg("diff").arg("--name-only").args(git_args);
    let output = cmd.output().map_err(|e| format!("git:{e}"))?;
    // A failed `git diff` (bad revision, unknown pathspec, not a repository) leaves
    // stdout empty, which would be reported as a truthful-looking `0chg`.
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("git diff failed");
        return Err(format!(
            "git:impact diff {} failed ({reason}); pass a path or a revision, e.g. `zincos impact HEAD~1`",
            git_args.join(" ")
        ));
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    let changed: Vec<String> = raw
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace('\\', "/"))
        .collect();
    if changed.is_empty() {
        return Ok("0chg\n".to_string());
    }

    use std::collections::BTreeSet;
    let changed_set: BTreeSet<&str> = changed.iter().map(String::as_str).collect();
    let mut callers: BTreeSet<String> = BTreeSet::new();
    let mut tests: BTreeSet<String> = BTreeSet::new();
    let mut untested: BTreeSet<String> = BTreeSet::new();
    let mut depth_map: BTreeMap<String, usize> = BTreeMap::new();
    let mut matched = 0usize;

    for node in &g.nodes {
        if node.kind == crate::graph::Kind::File && changed_set.contains(node.path.as_str()) {
            matched += 1;
            let (ids, _) = g.bfs(node.id, 2, false, 40);
            let mut has_test = false;
            for (pos, cid) in ids.iter().enumerate() {
                let cn = &g.nodes[*cid as usize];
                if changed_set.contains(cn.path.as_str()) {
                    continue;
                }
                let low = cn.path.to_lowercase();
                if low.contains(".test.") || low.contains(".spec.") || low.contains("test_") {
                    tests.insert(cn.path.clone());
                    has_test = true;
                } else if !g.is_noise_node(*cid) {
                    callers.insert(cn.path.clone());
                    let entry = depth_map.entry(cn.path.clone()).or_insert(pos);
                    if pos < *entry {
                        *entry = pos;
                    }
                }
            }
            if !has_test {
                let full_p = inferred_root
                    .as_deref()
                    .unwrap_or_else(|| Path::new("."))
                    .join(&node.path);
                if crate::predict::has_inline_rust_tests(&full_p) {
                    tests.insert(format!("{} (inline #[cfg(test)])", node.path));
                    has_test = true;
                }
            }
            if !has_test && !g.is_noise_node(node.id) {
                untested.insert(node.path.clone());
            }
        }
    }

    let mut out = format!("CHG:{} MATCH:{matched}\n", changed.len());
    if !callers.is_empty() {
        let mut list: Vec<String> = callers.iter().cloned().collect();
        if topo {
            list.sort_by_key(|p| (*depth_map.get(p).unwrap_or(&99), p.clone()));
        }
        list.truncate(20);
        let label = if topo { "IMP[topo]" } else { "IMP" };
        out.push_str(&format!("{label}:{}\n", list.join(" ")));
    }
    if !tests.is_empty() {
        let list: Vec<&str> = tests.iter().take(15).map(String::as_str).collect();
        out.push_str(&format!("TST:{}\n", list.join(" ")));
        let py_tests: Vec<&str> = list
            .iter()
            .copied()
            .filter(|p| p.ends_with(".py"))
            .collect();
        let js_tests: Vec<&str> = list
            .iter()
            .copied()
            .filter(|p| {
                p.ends_with(".ts")
                    || p.ends_with(".tsx")
                    || p.ends_with(".js")
                    || p.ends_with(".jsx")
            })
            .collect();
        if !py_tests.is_empty() {
            out.push_str(&format!("RUN:pytest {}\n", py_tests.join(" ")));
        }
        if !js_tests.is_empty() {
            out.push_str(&format!("RUN:pnpm test -- {}\n", js_tests.join(" ")));
        }
    }
    if !untested.is_empty() {
        let list: Vec<&str> = untested.iter().take(12).map(String::as_str).collect();
        out.push_str(&format!("UNTESTED:{}\n", list.join(" ")));
    }
    // H086: append historical co-change peers from `idx.hist` not already in `changed`/`callers`.
    if let Some(hraw) = hist_str {
        if !hraw.is_empty() {
            let seed_refs: Vec<&str> = changed.iter().map(String::as_str).collect();
            let mut co_peers = crate::intel::query_hist_boost_str(hraw, "", &seed_refs);
            co_peers.retain(|(p, _)| !changed_set.contains(p.as_str()) && !callers.contains(p));
            co_peers.sort_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(&b.0))
            });
            if !co_peers.is_empty() {
                let list: Vec<&str> = co_peers.iter().take(10).map(|(p, _)| p.as_str()).collect();
                out.push_str(&format!("CO:{}\n", list.join(" ")));
            }
        }
    }
    // Symbol-level impact: the file BFS above starts from whole files and skips anything in
    // the changed set, which is exactly the case a rename creates -- every call site is in
    // the file that was renamed, so the answer to "what did this break" was `0 IMP`.
    let hunks = changed_hunk_lines(inferred_root.as_deref(), git_args);
    if !hunks.is_empty() {
        let touched = touched_symbols(&g, inferred_root.as_deref(), &hunks);
        if !touched.rows.is_empty() {
            let sites = reference_sites(inferred_root.as_deref(), &touched);
            for (idx, (path, line, name)) in touched.rows.iter().enumerate() {
                let mut row = format!("SYM:{path}:{line} {name}");
                let empty: Vec<String> = Vec::new();
                let mut refs: Vec<String> = sites.get(name).cloned().unwrap_or_default();
                // A renamed symbol's call sites still spell the name the diff removed, and
                // those are exactly the lines the caller has to fix.
                for (alias_idx, old) in &touched.aliases {
                    if *alias_idx != idx {
                        continue;
                    }
                    for r in sites.get(old).map(|v| v.as_slice()).unwrap_or(&empty) {
                        refs.push(format!("{r} (was {old})"));
                    }
                }
                refs.sort();
                refs.dedup();
                if !refs.is_empty() {
                    let shown = refs.len().min(3);
                    row.push_str(" <- ");
                    row.push_str(&refs[..shown].join(", "));
                    if refs.len() > shown {
                        row.push_str(&format!(" +{}", refs.len() - shown));
                    }
                }
                out.push_str(&row);
                out.push('\n');
            }
        }
    }
    if out.lines().count() == 1 {
        out.push_str("IMP:0\n");
    }
    Ok(out)
}

/// Most symbols one diff will be detailed for; past this the list stops being an answer.
const MAX_IMPACT_SYMS: usize = 8;

/// `name` as a whole word: `norm_clamped_z` must not answer for `norm_clamped_z_renamed`.
fn mentions_word(text: &str, name: &str) -> bool {
    let bytes = text.as_bytes();
    let mut from = 0usize;
    while let Some(pos) = text[from..].find(name) {
        let start = from + pos;
        let end = start + name.len();
        let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
        let after_ok = end >= bytes.len() || !is_ident_byte(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Where each changed name is mentioned in the repository, by literal search.
///
/// The scan graph records imports and definitions, not calls, so "who calls this" has no
/// answer inside the index -- and a rename is precisely when the caller needs it. The name
/// itself is the evidence, it costs one pass over the tree, and it works on every language.
fn reference_sites(
    root: Option<&Path>,
    touched: &Touched,
) -> std::collections::HashMap<String, Vec<String>> {
    let mut sites: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let Some(root) = root else {
        return sites;
    };
    let mut names: Vec<&str> = touched
        .rows
        .iter()
        .map(|(_, _, n)| n.as_str())
        .chain(touched.aliases.iter().map(|(_, n)| n.as_str()))
        .filter(|n| n.len() >= 4)
        .collect();
    names.sort_unstable();
    names.dedup();
    if names.is_empty() {
        return sites;
    }
    let opts = crate::grep::GrepOpts {
        word: true,
        code_only: true,
        collect_matches: true,
        per_file: 4,
        ..Default::default()
    };
    let Ok(gout) = crate::grep::cmd_grep_in_repo(root, root, &names.join("|"), &[], &opts) else {
        return sites;
    };
    let mut file_lines: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for m in &gout.matches {
        let lines = file_lines.entry(m.path.clone()).or_insert_with(|| {
            fs::read_to_string(root.join(&m.path))
                .map(|t| t.lines().map(str::to_string).collect())
                .unwrap_or_default()
        });
        let Some(text) = lines.get(m.line.saturating_sub(1)) else {
            continue;
        };
        for name in &names {
            if !mentions_word(text, name) {
                continue;
            }
            // The definition line is not a call site.
            if touched
                .rows
                .iter()
                .any(|(p, l, n)| n == name && p == &m.path && *l as usize == m.line)
            {
                continue;
            }
            sites
                .entry(name.to_string())
                .or_default()
                .push(format!("{}:{}", m.path, m.line));
        }
    }
    for v in sites.values_mut() {
        v.sort();
        v.dedup();
    }
    sites
}

/// The new-side lines each file's hunks touch, from `git diff -U0`.
///
/// `impact` asked git only for file names, so it could say which files changed but not which
/// symbols did -- and the symbol is what a caller acts on when a rename breaks its call sites.
fn changed_hunk_lines(
    root: Option<&Path>,
    git_args: &[&str],
) -> std::collections::BTreeMap<String, Vec<DiffHunk>> {
    let mut cmd = Command::new("git");
    if let Some(root) = root {
        cmd.current_dir(root);
    }
    cmd.arg("diff").arg("-U0").arg("--no-color");
    cmd.args(git_args);
    let Ok(output) = cmd.output() else {
        return std::collections::BTreeMap::new();
    };
    if !output.status.success() {
        return std::collections::BTreeMap::new();
    }
    parse_hunk_lines(&String::from_utf8_lossy(&output.stdout))
}

/// One `@@` block: the lines the diff added (with their new numbers) and the text it removed.
struct DiffHunk {
    added: Vec<(usize, String)>,
    removed: Vec<String>,
}

/// `+++ b/path` names the file; `@@ -a,b +c,d @@` says the new side starts at `c` for `d`;
/// the `+` lines that follow are the added ones, and their text is the only exact statement
/// of what changed -- the index is from before the edit, so a lookup by line number can name
/// the symbol that used to be there. Removed lines are kept because a rename's call sites
/// still spell the old name.
fn parse_hunk_lines(diff: &str) -> std::collections::BTreeMap<String, Vec<DiffHunk>> {
    let mut out: std::collections::BTreeMap<String, Vec<DiffHunk>> =
        std::collections::BTreeMap::new();
    let mut current: Option<String> = None;
    let mut next_line = 0usize;
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("+++ b/") {
            current = Some(rest.trim().replace('\\', "/"));
            continue;
        }
        if line.starts_with("+++ ") {
            // A deleted file has `+++ /dev/null`, which names no path to map symbols onto.
            current = None;
            continue;
        }
        if line.starts_with("--- ") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("@@ ") {
            next_line = rest
                .split(' ')
                .find(|p| p.starts_with('+'))
                .and_then(|plus| plus.trim_start_matches('+').split(',').next()?.parse().ok())
                .unwrap_or(0);
            if let Some(path) = &current {
                out.entry(path.clone()).or_default().push(DiffHunk {
                    added: Vec::new(),
                    removed: Vec::new(),
                });
            }
            continue;
        }
        let Some(paths) = current.as_ref().and_then(|p| out.get_mut(p)) else {
            continue;
        };
        let Some(hunk) = paths.last_mut() else {
            continue;
        };
        if let Some(text) = line.strip_prefix('+') {
            if next_line > 0 {
                hunk.added.push((next_line, text.to_string()));
            }
            next_line += 1;
            continue;
        }
        if let Some(text) = line.strip_prefix('-') {
            hunk.removed.push(text.to_string());
            continue;
        }
        if line.starts_with('\\') {
            continue;
        }
        next_line += 1;
    }
    out
}

/// The symbols a diff touched, plus the names a rename left behind.
struct Touched {
    rows: Vec<(String, u32, String)>,
    /// `(row index, old name)`: the diff removed a definition in this row's hunk.
    aliases: Vec<(usize, String)>,
}

/// The symbols a diff touched, from the added lines themselves.
///
/// An added definition names itself; a changed body line belongs to the declaration above it,
/// which is the closest the index can say without reindexing the tree mid-answer.
fn touched_symbols(
    g: &Graph,
    root: Option<&Path>,
    hunks: &std::collections::BTreeMap<String, Vec<DiffHunk>>,
) -> Touched {
    let mut rows: Vec<(String, u32, String)> = Vec::new();
    let mut aliases: Vec<(usize, String)> = Vec::new();
    let mut seen: std::collections::BTreeSet<(String, u32, String)> =
        std::collections::BTreeSet::new();
    for (path, hs) in hunks {
        let lang = root
            .map(|r| r.join(path))
            .as_deref()
            .and_then(crate::scan::detect_lang_pub);
        let mut syms: Vec<&crate::graph::Node> = g
            .nodes
            .iter()
            .filter(|n| n.path == *path && n.kind != crate::graph::Kind::File)
            .collect();
        syms.sort_by_key(|n| n.line);
        for hunk in hs {
            let mut row_idx: Option<usize> = None;
            for (ln, text) in &hunk.added {
                let ln = *ln as u32;
                if let Some((_, name, _)) = lang.and_then(|l| crate::scan::extract_def_pub(text, l))
                {
                    let row = (path.clone(), ln, name);
                    if seen.insert(row.clone()) {
                        rows.push(row);
                    }
                    row_idx = Some(rows.len() - 1);
                    continue;
                }
                if let Some(n) = syms.iter().rev().find(|n| n.line <= ln) {
                    // The index was built before this edit, so the declaration it names may
                    // have moved. A symbol whose declaration is not at its indexed line is a
                    // guess, and a wrong name in an impact report is worse than no name.
                    let declared = root
                        .map(|r| r.join(&n.path))
                        .and_then(|p| fs::read_to_string(p).ok())
                        .and_then(|t| {
                            t.lines()
                                .nth(n.line as usize - 1)
                                .map(|l| l.contains(&n.name))
                        })
                        .unwrap_or(false);
                    if !declared {
                        continue;
                    }
                    let row = (n.path.clone(), n.line, n.name.clone());
                    if seen.insert(row.clone()) {
                        rows.push(row);
                    }
                    row_idx = Some(rows.len() - 1);
                }
            }
            // A definition removed in the hunk that added one is a rename, and the call sites
            // of the old name are the work the caller still has to do.
            for text in &hunk.removed {
                let Some((_, old, _)) = lang.and_then(|l| crate::scan::extract_def_pub(text, l))
                else {
                    continue;
                };
                if let Some(idx) = row_idx {
                    if rows[idx].2 != old {
                        aliases.push((idx, old));
                    }
                }
            }
        }
    }
    rows.truncate(MAX_IMPACT_SYMS);
    aliases.retain(|(idx, _)| *idx < rows.len());
    Touched { rows, aliases }
}

fn rebuild_idx_if_git(idx_path: &Path, repo_root: &Path) -> bool {
    if !repo_root.join(".git").exists() {
        return false;
    }
    if let Some(parent) = idx_path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let inv = std::path::PathBuf::from(format!("{}.inv", idx_path.display()));
    let g = crate::scan::scan_dir_with_inv(repo_root, Some(&inv));
    if g.save(idx_path).is_err() {
        return false;
    }
    let hist = std::path::PathBuf::from(format!("{}.hist", idx_path.display()));
    crate::intel::build_hist_index(repo_root, &hist);
    if crate::serve::write_bundle(idx_path).is_err() {
        let _ = fs::remove_file(crate::serve::bundle_path_for(idx_path));
    }
    let mt_path = std::path::PathBuf::from(format!("{}.mtimes", idx_path.display()));
    let manifest = format!(
        "{}{}",
        crate::security::format_mtimes_header(repo_root, crate::INDEX_SCHEMA_VER),
        crate::intel::compute_manifest(repo_root)
    );
    let _ = fs::write(&mt_path, manifest);
    true
}

/// One-shot agent briefing: combines `loc` + compact signatures + surgical lean slice
/// of the top-ranked symbol within a hard token budget (`budget_tokens * 4` bytes).
/// Cuts 2-4 LLM round-trips compared to calling `loc` -> `sig` -> `read_file` separately.
pub fn cmd_brief(
    goal: &str,
    idx_path: &Path,
    repo_root: &Path,
    limit: usize,
    budget_tokens: usize,
) -> Result<String, String> {
    let mut loc_out = cmd_loc(goal, idx_path, limit.max(1), false, &LocOpts::default())?;
    if (loc_out.trim() == "0hit" || loc_out.contains("-- low conf"))
        && rebuild_idx_if_git(idx_path, repo_root)
    {
        if let Ok(re_out) = cmd_loc(goal, idx_path, limit.max(1), false, &LocOpts::default()) {
            loc_out = re_out;
        }
    }
    cmd_brief_from_loc(goal, &loc_out, repo_root, budget_tokens)
}

pub fn cmd_brief_from_loc(
    goal: &str,
    loc_out: &str,
    repo_root: &Path,
    budget_tokens: usize,
) -> Result<String, String> {
    cmd_brief_from_loc_opts(goal, loc_out, repo_root, budget_tokens, false)
}

fn truncate_at_line_boundary(s: &str, cap: usize) -> &str {
    if s.len() <= cap {
        return s;
    }
    let safe = floor_char_boundary(s, cap);
    let prefix = &s[..safe];
    match prefix.rfind('\n') {
        Some(nl) if nl > 0 => &s[..nl],
        _ => prefix,
    }
}

pub(super) fn reorder_sig_by_targets(
    sig: &str,
    target_lines: &[usize],
    budget_bytes: usize,
) -> String {
    if target_lines.is_empty() || sig.len() <= budget_bytes {
        return sig.to_string();
    }
    let mut lines = sig.lines();
    let header = match lines.next() {
        Some(h) => h,
        None => return String::new(),
    };
    let mut prioritized: Vec<(usize, &str)> = Vec::new();
    let mut rest = Vec::new();
    for line in lines {
        let ln = line
            .strip_prefix('L')
            .and_then(|s| s.split(':').next())
            .and_then(|n| n.parse::<usize>().ok());
        if let Some(n) = ln {
            if target_lines.contains(&n) {
                prioritized.push((n, line));
                continue;
            }
        }
        rest.push(line);
    }
    prioritized.sort_by_key(|(ln, _)| *ln);
    let mut out = String::with_capacity(sig.len() + 64);
    out.push_str(header);
    out.push('\n');
    for (_, line) in &prioritized {
        out.push_str(line);
        out.push('\n');
    }
    if !prioritized.is_empty() && !rest.is_empty() {
        out.push_str("-- other signatures --\n");
    }
    for line in rest {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// One `kind:sym@line` entry from a `LOC` symbol list, scored against the goal.
struct BriefCand<'a> {
    label: &'a str,
    ln: usize,
    score: i32,
}

/// Score every `kind:sym@line` entry of a `LOC` symbol list against `goal`, best first.
fn brief_cands<'a>(syms_s: &'a str, goal: &str) -> Vec<BriefCand<'a>> {
    let mut goal_toks: Vec<String> = split_ident_tokens(goal)
        .into_iter()
        .filter(|t| t.len() >= 2)
        .collect();
    goal_toks.sort();
    goal_toks.dedup();

    let mut cands: Vec<BriefCand> = Vec::new();
    for raw in syms_s.split(',') {
        let entry = raw.trim();
        let Some((sym_part, ln_s)) = entry.rsplit_once('@') else {
            continue;
        };
        let Ok(ln) = ln_s.trim().parse::<usize>() else {
            continue;
        };
        let (kind_prefix, label) = match sym_part.rsplit_once(':') {
            Some((k, l)) => (k.trim(), l.trim()),
            None => ("", sym_part.trim()),
        };
        let label_low = label.to_ascii_lowercase();
        let sym_toks = split_ident_tokens(label);
        let mut score: i32 = 0;
        for gt in &goal_toks {
            if label_low == *gt {
                score += 12;
            } else if sym_toks.iter().any(|st| st == gt) {
                score += 4;
            } else if gt.len() >= 4
                && (label_low.contains(gt.as_str())
                    || sym_toks
                        .iter()
                        .any(|st| st.len() >= 4 && gt.contains(st.as_str())))
            {
                score += 2;
            }
        }
        // Mild tie-breaker favoring functions over type/struct headers when relevance ties.
        if score > 0 && kind_prefix == "f" {
            score += 1;
        }
        cands.push(BriefCand { label, ln, score });
    }
    // Stable by score: the list arrives in file order, which breaks ties toward the top of
    // the file.
    cands.sort_by_key(|c| std::cmp::Reverse(c.score));
    cands
}

/// Pick the highest-relevance `kind:sym@line` entry from a `LOC` symbol list for `goal`,
/// avoiding line-order bias toward unrelated top-of-file declarations.
#[cfg(test)]
pub(super) fn pick_best_brief_sym<'a>(syms_s: &'a str, goal: &str) -> Option<(&'a str, usize)> {
    brief_cands(syms_s, goal)
        .into_iter()
        .next()
        .map(|c| (c.label, c.ln))
}

/// A picked symbol whose slice would be shorter than this has no body to show.
///
/// `brief "session token verification"` picked `SessionId`, a one-line
/// `pub struct SessionId(pub u64);`: the answer restated the declaration the signature block
/// above already printed and spent the one slice the budget allows on it. Four lines is the
/// floor where a body starts saying something the declaration does not.
const BRIEF_MIN_SLICE_LINES: usize = 4;

/// Pick the best-matching symbol that also has a body to slice, when the best match has none.
///
/// Naming the type a goal mentions is often right; *slicing* it is not, because a newtype or
/// a forward declaration is one line. A sibling from the same `LOC` entry that matched the
/// goal at all is the better thing to spend the slice on, since the name that won on score is
/// already in the signature list above it.
pub(super) fn pick_brief_sym_with_body<'a>(
    file_p: &Path,
    syms_s: &'a str,
    goal: &str,
) -> Option<(&'a str, usize)> {
    let cands = brief_cands(syms_s, goal);
    let best = cands.first()?;
    let (best_label, best_ln) = (best.label, best.ln);
    if cands.len() < 2 {
        return Some((best_label, best_ln));
    }
    let Ok(raw) = fs::read_to_string(file_p) else {
        return Some((best_label, best_ln));
    };
    let lines: Vec<&str> = raw.lines().collect();
    let lang = crate::scan::detect_lang_pub(file_p);
    let span_of = |ln: usize| -> usize {
        if ln == 0 || ln > lines.len() {
            return 0;
        }
        let span = crate::tools::spec::compute_symbol_span(&lines, lang, ln);
        let end = span.body_end.unwrap_or(0).max(span.declaration_end);
        end.saturating_sub(span.declaration_start) + 1
    };
    if span_of(best_ln) >= BRIEF_MIN_SLICE_LINES {
        return Some((best_label, best_ln));
    }
    for c in cands.iter().skip(1) {
        if c.score <= 0 {
            break;
        }
        if span_of(c.ln) >= BRIEF_MIN_SLICE_LINES {
            return Some((c.label, c.ln));
        }
    }
    Some((best_label, best_ln))
}

pub fn cmd_brief_from_loc_opts(
    goal: &str,
    loc_out: &str,
    repo_root: &Path,
    budget_tokens: usize,
    concise: bool,
) -> Result<String, String> {
    // The floor is real -- a LOC block plus one slice does not fit in fewer bytes -- but it
    // used to be silent: `brief -b 20` answered 200 tokens' worth and said nothing, which
    // reads as a budget that was honoured. The note follows the `-- ` convention, which
    // `--json` and the MCP envelope already drop.
    const BUDGET_FLOOR_TOKENS: usize = 200;
    let max_bytes = budget_tokens
        .clamp(BUDGET_FLOOR_TOKENS, 1_000_000)
        .saturating_mul(4);
    let floor_note = (budget_tokens < BUDGET_FLOOR_TOKENS).then(|| {
        format!(
            "-- budget {budget_tokens} is below the {BUDGET_FLOOR_TOKENS}-token floor (a LOC block plus one slice); answered at {BUDGET_FLOOR_TOKENS}\n"
        )
    });
    let mut out = String::from("LOC:\n");
    if concise {
        for line in loc_out.lines().filter(|l| !l.trim().is_empty()).take(2) {
            out.push_str(line);
            out.push('\n');
        }
    } else {
        out.push_str(loc_out);
        if !loc_out.ends_with('\n') {
            out.push('\n');
        }
    }
    if loc_out.trim() == "0hit" || loc_out.contains("-- low conf (0 term match)") {
        if let Some(note) = floor_note {
            out.push_str(&note);
        }
        return Ok(out);
    }

    // Ranked `file -> sym1@line, ...` entries. One slice is the whole point when the
    // answer is confident: the ranker put the edit there, so spending the budget on a
    // second body buys nothing. When it is not (`-- low conf`), the marker has already
    // told the caller to widen, and the numbers are why: on the 245 queries where it
    // fires, the single slice holds the edited lines `6.1%` of the time and the first
    // three candidates' slices `15.1%` -- the same order of gain as reading ranks 2-10
    // instead of trusting rank 1. Extra candidates get a body and not a signature,
    // because the LOC block above already lists their symbol names; `zincos sig` is one
    // call away if the body still misses.
    let widen = loc_out.contains("-- low conf");
    let mut emitted = 0usize;
    for line in loc_out.lines().filter(|l| l.contains(" -> ")) {
        if out.len() + 120 >= max_bytes {
            break;
        }
        if emitted > 0 && !widen {
            break;
        }
        let Some((file_s, syms_s)) = line.split_once(" -> ") else {
            continue;
        };
        let primary = emitted == 0;
        if emit_brief_candidate(
            &mut out, goal, repo_root, file_s, syms_s, max_bytes, concise, primary,
        ) {
            emitted += 1;
        }
        if emitted >= BRIEF_MAX_CANDIDATES {
            break;
        }
    }
    if let Some(note) = floor_note {
        out.push_str(&note);
    }

    Ok(out)
}

/// How many candidates a low-confidence brief may slice. Three is where the measured
/// gain flattens relative to the budget.
///
/// Measured on an index rebuilt per `base_commit` (`bench_out/brief_widen_aligned.py`,
/// stratified 10 per repository, n=120), coverage of the edited lines by the first *k*
/// picked bodies is: low-confidence `29.41% / 42.65% / 50.00%` at k=1/2/3, confident
/// `55.77 / 61.54 / 65.38`. Two things follow. The low-confidence floor is five times
/// higher than the `6.12%` this constant was originally justified with -- that number came
/// from the shifted benchmark index. And widening on *confident* answers would buy `+9.6pp`
/// for a second body and a third, which is real but not paid for: a body costs several
/// hundred tokens and the miss it prevents costs a turn of a few hundred, so the rule stays
/// where the loss is structural rather than marginal.
const BRIEF_MAX_CANDIDATES: usize = 3;

/// Appends the slice (and, for the primary candidate, the signature block) of one
/// `file -> sym1@line, ...` entry. Returns whether a slice was written.
#[allow(clippy::too_many_arguments)]
fn emit_brief_candidate(
    out: &mut String,
    goal: &str,
    repo_root: &Path,
    file_s: &str,
    syms_s: &str,
    max_bytes: usize,
    concise: bool,
    with_sig: bool,
) -> bool {
    let Some(file_p) = crate::security::resolve_contained_index_path(repo_root, file_s.trim())
    else {
        return false;
    };
    if !file_p.is_file() || out.len() >= max_bytes {
        return false;
    }
    let picked = pick_brief_sym_with_body(&file_p, syms_s, goal);
    let mut target_lines: Vec<usize> = syms_s
        .split(',')
        .filter_map(|s| {
            s.trim()
                .rsplit_once('@')
                .and_then(|(_, ln)| ln.trim().parse::<usize>().ok())
        })
        .collect();
    if let Some((_, best_ln)) = picked {
        if let Some(pos) = target_lines.iter().position(|&ln| ln == best_ln) {
            target_lines.remove(pos);
            target_lines.insert(0, best_ln);
        }
    }
    let mut slice_emitted = false;
    if let Some((label, mut ln)) = picked {
        // For C/C++ implementation files, prefer the actual definition over an early
        // forward-declaration prototype (`;`).
        let is_c_impl = matches!(
            file_p.extension().and_then(|e| e.to_str()),
            Some("c" | "cc" | "cpp" | "cxx")
        );
        if is_c_impl {
            if let Ok(raw_c) = fs::read_to_string(&file_p) {
                let c_lines: Vec<&str> = raw_c.lines().collect();
                if let Some(cur_l) = c_lines.get(ln.saturating_sub(1)) {
                    if cur_l.trim().ends_with(';') {
                        let mut better_ln: Option<usize> = None;
                        for (idx_l, l) in c_lines.iter().enumerate() {
                            let cand_ln = idx_l + 1;
                            if cand_ln == ln {
                                continue;
                            }
                            let lt = l.trim();
                            if lt.ends_with(';') || lt.starts_with("//") || lt.starts_with('*') {
                                continue;
                            }
                            if let Some((_, def_name, _)) = extract_def_pub(l, Lang::C) {
                                if def_name == label {
                                    better_ln = Some(cand_ln);
                                    break;
                                }
                            }
                        }
                        if let Some(b_ln) = better_ln {
                            ln = b_ln;
                        }
                    }
                }
            }
        }
        if let Ok(slice) = extract_from_line(&file_p, ln, label, true, None, Some(goal)) {
            let header = format!("\nSLICE ({file_s}:{ln}):\n");
            let trunc = "\n...[truncated]\n";
            let rem = max_bytes.saturating_sub(out.len() + header.len());
            let cap = if concise {
                rem.min(600usize.saturating_sub(header.len()))
            } else {
                rem
            };
            if cap > 80 {
                out.push_str(&header);
                if slice.len() <= cap {
                    out.push_str(&slice);
                } else {
                    let body_cap = cap.saturating_sub(trunc.len());
                    let cut = truncate_at_line_boundary(&slice, body_cap);
                    out.push_str(cut);
                    out.push_str(trunc);
                }
                slice_emitted = true;
            }
        }
    }
    // Compact signatures for the primary candidate only: a secondary candidate's symbol
    // names are already in the LOC block, so its budget is better spent on a body.
    if with_sig && (!concise || !slice_emitted) && out.len() + 120 < max_bytes {
        if let Ok(raw_sig) = cmd_sig_opts(&file_p, true) {
            let header = format!("\nSIG ({file_s}):\n");
            let trunc = "\n...[truncated]\n";
            let rem = max_bytes.saturating_sub(out.len() + header.len());
            let sig = reorder_sig_by_targets(&raw_sig, &target_lines, rem);
            if rem > 80 && !sig.is_empty() {
                out.push_str(&header);
                if sig.len() <= rem {
                    out.push_str(&sig);
                } else {
                    let body_cap = rem.saturating_sub(trunc.len());
                    let cut = truncate_at_line_boundary(&sig, body_cap);
                    out.push_str(cut);
                    out.push_str(trunc);
                }
            }
        }
    }
    slice_emitted
}

fn floor_char_boundary(s: &str, max_len: usize) -> usize {
    if max_len >= s.len() {
        return s.len();
    }
    let mut i = max_len;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Spell a map's rows repo-relative, so they paste straight into `x`/`sig`.
///
/// `m src/cli` prints `args.rs` because it maps the directory it was given; every other
/// surface addresses files from the repository root, and a caller that copies `args.rs` into
/// `zincos x` is addressing a different file whenever the basename is not unique.
pub fn relabel_map_paths(out: &str, dir_rel: &str) -> String {
    let prefix = dir_rel.trim_end_matches('/');
    if prefix.is_empty() || prefix == "." {
        return out.to_string();
    }
    let mut res = String::with_capacity(out.len() + 64);
    for line in out.lines() {
        // The cut-off summary names directories, not files; it is already repo-relative.
        if line.is_empty() || line.starts_with('+') {
            res.push_str(line);
        } else {
            res.push_str(prefix);
            res.push('/');
            res.push_str(line);
        }
        res.push('\n');
    }
    res
}

/// Entry points, by the names the toolchains themselves agree on. A repo map that buries
/// `main.rs` under `(+34)` modules has told the caller nothing about how the program starts.
fn is_entry_path(rel: &str) -> bool {
    let file = rel.rsplit('/').next().unwrap_or(rel);
    let depth = rel.matches('/').count();
    match file {
        "main.rs" | "lib.rs" | "main.go" | "main.py" | "__main__.py" | "manage.py" | "app.py" => {
            true
        }
        "index.ts" | "index.js" | "index.tsx" => depth <= 1,
        _ => false,
    }
}

/// What the cut-off hid, grouped the way the caller would ask for it next: one `m src/cli`
/// per directory. A bare `+106` says the map is incomplete but not where to continue.
fn hidden_dirs_line(hidden: &[(bool, bool, usize, String, String)]) -> String {
    let mut dirs: Vec<(String, usize)> = Vec::new();
    for (_, _, _, rel, _) in hidden {
        let dir = group_dir(rel);
        match dirs.iter_mut().find(|(d, _)| *d == dir) {
            Some((_, n)) => *n += 1,
            None => dirs.push((dir, 1)),
        }
    }
    dirs.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let total = hidden.len();
    let plural = if dirs.len() == 1 { "dir" } else { "dirs" };
    let mut line = format!("+{total} more in {} {plural}:", dirs.len());
    for (i, (dir, n)) in dirs.iter().take(6).enumerate() {
        line.push_str(if i == 0 { " " } else { ", " });
        line.push_str(&format!("{dir} {n}"));
    }
    if dirs.len() > 6 {
        line.push_str(&format!(", +{} dirs", dirs.len() - 6));
    }
    line.push('\n');
    line
}

/// Two path components is the granularity a caller descends at: `src/cli` before `src/cli/x`.
fn group_dir(rel: &str) -> String {
    let Some((head, _)) = rel.rsplit_once('/') else {
        return ".".to_string();
    };
    let mut parts = head.split('/');
    match (parts.next(), parts.next()) {
        (Some(a), Some(b)) => format!("{a}/{b}"),
        (Some(a), None) => a.to_string(),
        _ => ".".to_string(),
    }
}
