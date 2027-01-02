//! Fast literal search (`zincos g` with runtime AVX2), file path search (`zincos f`),
//! and compact git diff (`zincos d`).

use crate::graph::Graph;
use crate::scan::{is_gitignored, load_simple_gitignore};
use crate::tools::log_gain;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) const MAX_GREP_FILES: usize = 3000;
const MAX_GREP_HITS_PER_FILE: usize = 6;
const GREP_SNIPPET_CHARS: usize = 120;
const MAX_GREP_TOTAL_FILES: usize = 25;
const MAX_DIFF_LINES: usize = 160;

/// Structured match coordinate with path separated from line and 1-based column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepMatch {
    pub path: String,
    pub line: usize,
    pub column: usize,
}

/// Result of `zincos g` / `zincos f`: rendered text (footer included), hit count, and optional structured matches.
#[derive(Debug)]
pub struct GrepOut {
    pub out: String,
    pub hits: usize,
    pub matches: Vec<GrepMatch>,
}

#[derive(Debug, Default, Clone)]
pub struct GrepOpts {
    pub files_only: bool,
    pub count_only: bool,
    pub word: bool,
    pub code_only: bool,
    pub case_sensitive: bool,
    pub all_hits: bool,
    pub no_trunc: bool,
    pub regex: bool,
    pub context: usize,
    pub globs: Vec<String>,
    pub rank: bool,
    pub per_file: usize,
    pub collect_matches: bool,
    pub hidden: bool,
}

mod diff;
mod find;
mod literal;
mod policy;
mod regex;
mod render;
#[cfg(test)]
mod tests;

pub use diff::cmd_diff;
pub(crate) use find::collect_code_files;
use find::collect_search_files;
#[cfg(test)]
pub use find::{cmd_find, cmd_find_in_repo, cmd_find_in_repo_opts};
pub use find::{cmd_find_in_repo_with_opts, FindOpts};
#[cfg(all(test, target_arch = "x86_64"))]
use literal::find_ci_ascii_avx2;
use literal::{grep_one_file, FileGrepRes};
#[cfg(test)]
use policy::canonical_root_for_standalone;
pub use policy::resolve_search_repo_root;
pub(crate) use policy::{
    find_repo_root_ancestry, is_sensitive_secret_file, path_touches_git_internal, repo_rel_path,
    resolve_contained_target, should_include_file, should_traverse_dir, SkipStats,
};
pub(crate) use regex::SimpleRegex;
#[cfg(test)]
use regex::{MAX_REGEX_GROUP_DEPTH, MAX_REGEX_PATTERN_LEN};

fn format_snippet(t: &str, no_trunc: bool) -> (String, bool) {
    if no_trunc {
        return (t.to_string(), false);
    }
    let mut snip = t.chars().take(GREP_SNIPPET_CHARS).collect::<String>();
    if t.chars().count() > GREP_SNIPPET_CHARS {
        snip.push('…');
        (snip, true)
    } else {
        (snip, false)
    }
}

fn cmd_grep_regex_in_repo(
    rx: &SimpleRegex,
    canon_root: &Path,
    resolved_targets: &[(PathBuf, String)],
    opts: &GrepOpts,
) -> Result<GrepOut, String> {
    let single_file_mode = resolved_targets.len() == 1 && resolved_targets[0].0.is_file();
    let ignored = load_simple_gitignore(canon_root);
    let mut skips = SkipStats::default();
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut seen_rel: HashSet<String> = HashSet::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    for (canon_target, rel) in resolved_targets {
        if canon_target.is_file() {
            if !rel.is_empty() && seen_rel.insert(rel.clone()) {
                files.push((rel.clone(), canon_target.clone()));
            }
        } else if canon_target.is_dir() {
            let mut batch: Vec<(String, PathBuf)> = Vec::new();
            let mut batch_seen: HashSet<String> = HashSet::new();
            collect_search_files(
                canon_root,
                canon_target,
                &ignored,
                opts.hidden,
                &mut visited_dirs,
                &mut batch_seen,
                &mut batch,
                MAX_GREP_FILES.saturating_sub(files.len()),
                &mut skips,
            );
            for (r, p) in batch {
                if (!opts.code_only || !Graph::is_noise_path(&r))
                    && (opts.globs.is_empty() || path_allowed_by_globs(&r, &opts.globs))
                    && seen_rel.insert(r.clone())
                {
                    files.push((r, p));
                }
            }
        } else {
            return Err(format!("path not found: {}", canon_target.display()));
        }
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let scanned = files.len();
    let hit_cap = if single_file_mode || opts.all_hits {
        usize::MAX
    } else if opts.per_file > 0 {
        opts.per_file
    } else {
        MAX_GREP_HITS_PER_FILE
    };
    let mut out = String::new();
    let mut matches: Vec<GrepMatch> = Vec::new();
    let mut total_hits = 0usize;
    let mut matched_files = 0usize;
    let mut snip_trunc = 0usize;
    let mut hit_trunc = false;
    for (rel, full) in &files {
        let Ok(content) = fs::read_to_string(full) else {
            continue;
        };
        let lines: Vec<&str> = content.lines().collect();
        let mut match_idxs: Vec<usize> = Vec::new();
        for (idx, line) in lines.iter().enumerate() {
            if rx.is_match(line) {
                match_idxs.push(idx);
                if opts.collect_matches {
                    let column = rx.find_first_col(line).unwrap_or(1);
                    matches.push(GrepMatch {
                        path: rel.clone(),
                        line: idx + 1,
                        column,
                    });
                }
            }
        }
        let f_hits = match_idxs.len();
        if f_hits == 0 {
            continue;
        }
        matched_files += 1;
        total_hits += f_hits;
        if opts.files_only {
            out.push_str(&format!("{rel}\n"));
        } else if opts.count_only {
            out.push_str(&format!("{rel}: {f_hits}\n"));
        } else {
            let (buf, st, ht) = render::render_hits_with_context(
                rel,
                &lines,
                &match_idxs,
                hit_cap,
                opts.context,
                opts.no_trunc,
            );
            snip_trunc += st;
            hit_trunc |= ht;
            out.push_str(&buf);
        }
    }
    let mut notes = Vec::new();
    if snip_trunc > 0 {
        notes.push(format!(
            "{snip_trunc} lines cut at {GREP_SNIPPET_CHARS} chars (…)"
        ));
    }
    if hit_trunc {
        notes.push(format!("capped at {hit_cap} hits/file (+Nh; -a for all)"));
    }
    if let Some(note) = skips.note() {
        notes.push(note);
    }
    let foot = if total_hits == 0 {
        if notes.is_empty() {
            format!("-- 0 hits / {scanned} files")
        } else {
            format!("-- 0 hits / {scanned} files; {}", notes.join("; "))
        }
    } else if notes.is_empty() {
        format!("-- {total_hits} hits in {matched_files} / {scanned} files")
    } else {
        format!(
            "-- {total_hits} hits in {matched_files} / {scanned} files; {}",
            notes.join("; ")
        )
    };
    out.push_str(&foot);
    out.push('\n');
    Ok(GrepOut {
        out,
        hits: total_hits,
        matches,
    })
}

/// Metacharacters that are plain literals in default mode but regex syntax under `-E`.
const LITERAL_METACHARS: &[char] = &['[', ']', '(', ')', '{', '}', '+', '*', '?', '^', '$'];

fn looks_like_regex(pattern: &str) -> bool {
    const SUPPORTED_ESC: &str = "dDwWsSbBtnr";
    const MARKERS: &[&str] = &[
        "\\s", "\\S", "\\d", "\\D", "\\w", "\\W", "\\b", "\\B", ".*", ".+", ".?",
    ];
    if MARKERS.iter().any(|m| pattern.contains(m)) {
        return true;
    }
    if pattern.starts_with('^') || pattern.ends_with('$') {
        return true;
    }
    // Bare metacharacters are literal here: `[A-Z]+`, `(a|b)` and `a{2,3}` would otherwise miss
    // silently with no hint at all.
    if pattern.chars().any(|c| LITERAL_METACHARS.contains(&c)) {
        return true;
    }
    // Unknown escapes (`\p{`, `\A`, `\x41`) match nothing in default mode.
    let chars: Vec<char> = pattern.chars().collect();
    for (i, c) in chars.iter().enumerate() {
        if *c == '\\' {
            if let Some(&n) = chars.get(i + 1) {
                if n.is_ascii_alphabetic() && !SUPPORTED_ESC.contains(n) {
                    return true;
                }
            }
        }
    }
    false
}

fn is_non_code_or_doc(p: &str) -> bool {
    let Some(ext) = Path::new(p).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("json")
        || ext.eq_ignore_ascii_case("toml")
        || ext.eq_ignore_ascii_case("yaml")
        || ext.eq_ignore_ascii_case("yml")
        || ext.eq_ignore_ascii_case("lock")
        || ext.eq_ignore_ascii_case("md")
        || ext.eq_ignore_ascii_case("txt")
        || ext.eq_ignore_ascii_case("csv")
        || ext.eq_ignore_ascii_case("tsv")
}

fn path_allowed_by_globs(rel: &str, globs: &[String]) -> bool {
    if globs.is_empty() {
        return true;
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let mut has_inc = false;
    let mut inc_hit = false;
    for g in globs {
        if let Some(ex) = g.strip_prefix('!') {
            if crate::scan::glob_match(ex, rel) || crate::scan::glob_match(ex, name) {
                return false;
            }
        } else {
            has_inc = true;
            if crate::scan::glob_match(g, rel) || crate::scan::glob_match(g, name) {
                inc_hit = true;
            }
        }
    }
    !has_inc || inc_hit
}

/// `zincos g <pat> [dir|file]` — compact grouped literal search (case-insensitive substring).
#[cfg(test)]
pub fn cmd_grep(pattern: &str, root: &Path) -> Result<GrepOut, String> {
    cmd_grep_opts(pattern, root, &GrepOpts::default())
}

/// `zincos g [-l|-c|-w] [-C n] [--glob p] <pat> [dir|file]` — supports `a|b` alternation.
#[cfg(test)]
pub fn cmd_grep_opts(pattern: &str, root: &Path, opts: &GrepOpts) -> Result<GrepOut, String> {
    let repo_root = canonical_root_for_standalone(root)?;
    cmd_grep_in_repo(&repo_root, &repo_root, pattern, &[root.to_path_buf()], opts)
}

/// Repository-rooted grep supporting multiple filter targets, symlink containment, and deduplicated repo-relative paths.
pub fn cmd_grep_in_repo(
    repo_root: &Path,
    base_dir: &Path,
    pattern: &str,
    targets: &[PathBuf],
    opts: &GrepOpts,
) -> Result<GrepOut, String> {
    if pattern.is_empty() {
        return Err("empty pattern".to_string());
    }
    let canon_root = crate::security::canonicalize_clean(repo_root)
        .map_err(|_| format!("path not found: {}", repo_root.display()))?;
    let effective_targets: Vec<PathBuf> = if targets.is_empty() {
        vec![canon_root.clone()]
    } else {
        targets.to_vec()
    };
    let mut resolved_targets: Vec<(PathBuf, String)> = Vec::with_capacity(effective_targets.len());
    let mut seen_canon_targets: HashSet<PathBuf> = HashSet::new();
    for raw in &effective_targets {
        let (canon, rel) = resolve_contained_target(&canon_root, base_dir, raw)?;
        if seen_canon_targets.insert(canon.clone()) {
            resolved_targets.push((canon, rel));
        }
    }
    if opts.regex {
        let rx = SimpleRegex::compile(pattern, opts.case_sensitive)?;
        return cmd_grep_regex_in_repo(&rx, &canon_root, &resolved_targets, opts);
    }
    let needles: Vec<String> = pattern
        .split('|')
        .map(|s| {
            if opts.case_sensitive {
                s.to_string()
            } else {
                s.to_lowercase()
            }
        })
        .filter(|s| !s.is_empty())
        .collect();
    if needles.is_empty() {
        return Err("empty pattern".to_string());
    }
    let all_ascii = needles.iter().all(|n| n.is_ascii());
    let needle_bytes: Vec<&[u8]> = needles.iter().map(|s| s.as_bytes()).collect();
    let single_file_mode = resolved_targets.len() == 1 && resolved_targets[0].0.is_file();
    let mut scan_capped = false;
    let (scanned, results, skips): (usize, Vec<FileGrepRes>, SkipStats) = if single_file_mode {
        let (ref full, ref rel) = resolved_targets[0];
        let mut raw_buf = Vec::new();
        let r = grep_one_file(
            rel,
            full,
            true,
            &needles,
            &needle_bytes,
            all_ascii,
            opts,
            &mut raw_buf,
        );
        (1, vec![r], SkipStats::default())
    } else {
        use std::sync::{Condvar, Mutex};
        let ignored = load_simple_gitignore(&canon_root);
        let has_ig = !ignored.is_empty();
        let mut init_dirs: Vec<PathBuf> = Vec::new();
        let mut init_files: Vec<(String, PathBuf)> = Vec::new();
        let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
        let mut seen_files: HashSet<String> = HashSet::new();
        for (canon, rel) in &resolved_targets {
            if canon.is_file() {
                if !rel.is_empty() && seen_files.insert(rel.clone()) {
                    init_files.push((rel.clone(), canon.clone()));
                }
            } else if canon.is_dir() && seen_dirs.insert(canon.clone()) {
                init_dirs.push(canon.clone());
            }
        }
        struct WorkState {
            dirs: Vec<PathBuf>,
            visited_dirs: HashSet<PathBuf>,
            seen_files: HashSet<String>,
            active: usize,
            waiting: usize,
            scanned: usize,
            capped: bool,
        }
        let init_scanned = init_files.len();
        let state = Mutex::new(WorkState {
            dirs: init_dirs,
            visited_dirs: seen_dirs,
            seen_files,
            active: 0,
            waiting: 0,
            scanned: init_scanned,
            capped: init_scanned >= MAX_GREP_FILES,
        });
        let cv = Condvar::new();
        // Walkers run on scoped threads, so policy skips are counted with relaxed atomics and
        // folded into the footer after the scope joins.
        let skipped_unsearchable = std::sync::atomic::AtomicUsize::new(0);
        let skipped_secret = std::sync::atomic::AtomicUsize::new(0);
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8);
        let mut all_hits: Vec<(String, FileGrepRes)> = Vec::new();
        let mut total_unreadable = 0usize;
        {
            let mut raw_buf = Vec::with_capacity(64 * 1024);
            for (rel, full) in init_files {
                let res = grep_one_file(
                    &rel,
                    &full,
                    true,
                    &needles,
                    &needle_bytes,
                    all_ascii,
                    opts,
                    &mut raw_buf,
                );
                if res.single_err.is_some() || res.skipped_large || res.file_hits > 0 {
                    all_hits.push((rel, res));
                } else if res.unreadable {
                    total_unreadable += 1;
                }
            }
        }
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    let st = &state;
                    let su = &skipped_unsearchable;
                    let ss = &skipped_secret;
                    let cv_r = &cv;
                    let ig = &ignored;
                    let root_ref = &canon_root;
                    let n_ref = &needles;
                    let nb_ref = &needle_bytes;
                    s.spawn(move || {
                        let mut local_hits: Vec<(String, FileGrepRes)> = Vec::new();
                        let mut local_unreadable = 0usize;
                        let mut local_files: Vec<(String, PathBuf)> = Vec::new();
                        let mut local_dirs: Vec<PathBuf> = Vec::new();
                        let mut raw_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
                        // Count a policy exclusion so the footer can explain an empty result.
                        let record_skip = |name: &str| {
                            let counter = if is_sensitive_secret_file(name) {
                                ss
                            } else {
                                su
                            };
                            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        };
                        loop {
                            let dir = {
                                let mut g = st.lock().unwrap();
                                loop {
                                    if g.capped {
                                        return (local_hits, local_unreadable);
                                    }
                                    if let Some(d) = g.dirs.pop() {
                                        g.active += 1;
                                        break d;
                                    }
                                    if g.active == 0 {
                                        if g.waiting > 0 {
                                            cv_r.notify_all();
                                        }
                                        return (local_hits, local_unreadable);
                                    }
                                    g.waiting += 1;
                                    g = cv_r.wait(g).unwrap();
                                    g.waiting -= 1;
                                }
                            };
                            local_files.clear();
                            local_dirs.clear();
                            if let Ok(entries) = fs::read_dir(&dir) {
                                for e in entries.flatten() {
                                    let Ok(ft) = e.file_type() else { continue };
                                    let p = e.path();
                                    let Some(name) = p.file_name().and_then(|x| x.to_str()) else {
                                        continue;
                                    };
                                    if ft.is_symlink() {
                                        let Ok(canon_p) = crate::security::canonicalize_clean(&p)
                                        else {
                                            continue;
                                        };
                                        if !canon_p.starts_with(root_ref) {
                                            continue;
                                        }
                                        let Some(rel) = repo_rel_path(root_ref, &canon_p) else {
                                            continue;
                                        };
                                        if crate::security::path_touches_git_internal(&rel)
                                            || crate::security::canon_touches_git_internal(&canon_p)
                                        {
                                            continue;
                                        }
                                        let canon_name = canon_p
                                            .file_name()
                                            .and_then(|x| x.to_str())
                                            .unwrap_or(name);
                                        if canon_p.is_dir() {
                                            if !should_traverse_dir(name, opts.hidden)
                                                || !should_traverse_dir(canon_name, opts.hidden)
                                            {
                                                continue;
                                            }
                                            if has_ig && is_gitignored(ig, canon_name, &rel) {
                                                continue;
                                            }
                                            local_dirs.push(canon_p);
                                        } else if canon_p.is_file() {
                                            if !should_include_file(
                                                &canon_p,
                                                canon_name,
                                                opts.hidden,
                                            ) {
                                                record_skip(canon_name);
                                                continue;
                                            }
                                            if has_ig && is_gitignored(ig, canon_name, &rel) {
                                                continue;
                                            }
                                            if opts.code_only && Graph::is_noise_path(&rel) {
                                                continue;
                                            }
                                            if !opts.globs.is_empty()
                                                && !path_allowed_by_globs(&rel, &opts.globs)
                                            {
                                                continue;
                                            }
                                            local_files.push((rel, canon_p));
                                        }
                                        continue;
                                    }
                                    if ft.is_dir() {
                                        if !should_traverse_dir(name, opts.hidden) {
                                            continue;
                                        }
                                        let Some(rel) = repo_rel_path(root_ref, &p) else {
                                            continue;
                                        };
                                        if has_ig && is_gitignored(ig, name, &rel) {
                                            continue;
                                        }
                                        local_dirs.push(p);
                                    } else if ft.is_file() {
                                        let Some(rel) = repo_rel_path(root_ref, &p) else {
                                            continue;
                                        };
                                        if !should_include_file(&p, name, opts.hidden) {
                                            record_skip(name);
                                            continue;
                                        }
                                        if has_ig && is_gitignored(ig, name, &rel) {
                                            continue;
                                        }
                                        if opts.code_only && Graph::is_noise_path(&rel) {
                                            continue;
                                        }
                                        if !opts.globs.is_empty()
                                            && !path_allowed_by_globs(&rel, &opts.globs)
                                        {
                                            continue;
                                        }
                                        local_files.push((rel, p));
                                    }
                                }
                            }
                            let accepted: Vec<(String, PathBuf)> = {
                                let mut g = st.lock().unwrap();
                                g.active -= 1;
                                for d in local_dirs.drain(..) {
                                    if !g.capped && g.visited_dirs.insert(d.clone()) {
                                        g.dirs.push(d);
                                    }
                                }
                                if g.waiting > 0
                                    && ((!g.dirs.is_empty() && !g.capped)
                                        || (g.active == 0 && g.dirs.is_empty()))
                                {
                                    cv_r.notify_all();
                                }
                                let mut uniq: Vec<(String, PathBuf)> = Vec::new();
                                for item in local_files.drain(..) {
                                    if g.seen_files.insert(item.0.clone()) {
                                        uniq.push(item);
                                    }
                                }
                                let rem = MAX_GREP_FILES.saturating_sub(g.scanned);
                                if uniq.len() > rem {
                                    g.capped = true;
                                    g.scanned = MAX_GREP_FILES;
                                    if g.waiting > 0 {
                                        cv_r.notify_all();
                                    }
                                    uniq.truncate(rem);
                                } else {
                                    g.scanned += uniq.len();
                                }
                                uniq
                            };
                            for (rel, full) in accepted {
                                let res = grep_one_file(
                                    &rel,
                                    &full,
                                    false,
                                    n_ref,
                                    nb_ref,
                                    all_ascii,
                                    opts,
                                    &mut raw_buf,
                                );
                                if res.unreadable || res.skipped_large {
                                    if res.unreadable {
                                        local_unreadable += 1;
                                    } else {
                                        local_hits.push((rel, res));
                                    }
                                } else if res.file_hits > 0 {
                                    local_hits.push((rel, res));
                                }
                            }
                        }
                    })
                })
                .collect();
            for h in handles {
                if let Ok((lh, lu)) = h.join() {
                    all_hits.extend(lh);
                    total_unreadable += lu;
                }
            }
        });
        let g = state.into_inner().unwrap();
        scan_capped = g.capped;
        if opts.rank {
            all_hits.sort_unstable_by(|a, b| {
                (
                    is_non_code_or_doc(&a.0),
                    crate::graph::Graph::is_noise_path(&a.0),
                    std::cmp::Reverse(a.1.file_hits),
                    &a.0,
                )
                    .cmp(&(
                        is_non_code_or_doc(&b.0),
                        crate::graph::Graph::is_noise_path(&b.0),
                        std::cmp::Reverse(b.1.file_hits),
                        &b.0,
                    ))
            });
        } else {
            all_hits.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        }
        let mut flat: Vec<FileGrepRes> = all_hits.into_iter().map(|(_, r)| r).collect();
        for _ in 0..total_unreadable {
            flat.push(FileGrepRes {
                unreadable: true,
                ..Default::default()
            });
        }
        let skips = SkipStats {
            secret: skipped_secret.load(std::sync::atomic::Ordering::Relaxed),
            unsearchable: skipped_unsearchable.load(std::sync::atomic::Ordering::Relaxed),
        };
        (g.scanned, flat, skips)
    };

    let mut out = String::new();
    let mut matches: Vec<GrepMatch> = Vec::new();
    let mut raw_est = 0usize;
    let mut total_hits = 0usize;
    let mut matched_files = 0usize;
    let mut more_files = 0usize;
    let mut snip_trunc = 0usize;
    let mut hit_trunc_files = 0usize;
    let mut unreadable = 0usize;

    let mut large_skipped = 0usize;
    for r in results {
        if let Some(e) = r.single_err {
            return Err(e);
        }
        if r.skipped_large {
            large_skipped += 1;
            continue;
        }
        if r.unreadable {
            unreadable += 1;
            continue;
        }
        if r.file_hits == 0 {
            continue;
        }
        raw_est += r.raw_est;
        total_hits += r.file_hits;
        if opts.collect_matches {
            matches.extend(r.matches);
        }
        if matched_files < MAX_GREP_TOTAL_FILES {
            if let Some(txt) = r.rendered {
                out.push_str(&txt);
            }
            snip_trunc += r.snip_trunc;
            if r.hit_trunc {
                hit_trunc_files += 1;
            }
        } else {
            more_files += 1;
        }
        matched_files += 1;
    }
    if more_files > 0 {
        out.push_str(&format!("+{more_files}f\n"));
    }

    // Footer: always present so "no match" is distinguishable from a broken query.
    let mut foot = if total_hits == 0 {
        format!("-- 0 hits / {scanned} files")
    } else {
        format!("-- {total_hits} hits in {matched_files} / {scanned} files")
    };
    let mut notes: Vec<String> = Vec::new();
    if total_hits == 0 && !opts.regex && looks_like_regex(pattern) {
        notes.push("pattern looks like regex; try -E".to_string());
    }
    if snip_trunc > 0 {
        notes.push(format!(
            "{snip_trunc} lines cut at {GREP_SNIPPET_CHARS} chars (…)"
        ));
    }
    if hit_trunc_files > 0 {
        let cap_used = if opts.per_file > 0 {
            opts.per_file
        } else {
            MAX_GREP_HITS_PER_FILE
        };
        notes.push(format!(
            "{hit_trunc_files} files capped at {cap_used} hits (+Nh; -a for all)"
        ));
    }
    if more_files > 0 {
        notes.push(format!("{more_files} matching files not shown (+Nf)"));
    }
    if scan_capped {
        notes.push(format!(
            "scan stopped at {MAX_GREP_FILES} files, results incomplete"
        ));
    }
    if unreadable > 0 {
        notes.push(format!("{unreadable} files unreadable as text"));
    }
    if large_skipped > 0 {
        notes.push(format!("{large_skipped} files >1MB skipped"));
    }
    if let Some(note) = skips.note() {
        notes.push(note);
    }
    if !notes.is_empty() {
        foot.push_str(&format!("; {}", notes.join("; ")));
    }
    out.push_str(&foot);
    out.push('\n');
    // Baseline is an *estimate* of `rg -n` output (all matching lines, uncapped); see show_gain.
    log_gain("g", raw_est, out.len());
    Ok(GrepOut {
        out,
        hits: total_hits,
        matches,
    })
}
