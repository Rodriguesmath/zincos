#[cfg(test)]
use super::policy::canonical_root_for_standalone;
use super::policy::{
    is_sensitive_secret_file, repo_rel_path, resolve_contained_target, should_include_file,
    should_traverse_dir, SkipStats,
};
use super::{path_allowed_by_globs, GrepMatch, GrepOut, MAX_GREP_FILES};
use crate::scan::{detect_lang_pub, is_gitignored, is_skipped_dir, load_simple_gitignore};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn is_searchable_file(p: &Path) -> bool {
    if detect_lang_pub(p).is_some() {
        return true;
    }
    if let Some(ext) = p.extension().and_then(|s| s.to_str()) {
        if ext.eq_ignore_ascii_case("toml")
            || ext.eq_ignore_ascii_case("yaml")
            || ext.eq_ignore_ascii_case("yml")
            || ext.eq_ignore_ascii_case("json")
            || ext.eq_ignore_ascii_case("sql")
            || ext.eq_ignore_ascii_case("css")
            || ext.eq_ignore_ascii_case("scss")
            || ext.eq_ignore_ascii_case("html")
            || ext.eq_ignore_ascii_case("xml")
            || ext.eq_ignore_ascii_case("sh")
            || ext.eq_ignore_ascii_case("bash")
            || ext.eq_ignore_ascii_case("zsh")
            || ext.eq_ignore_ascii_case("slint")
            || ext.eq_ignore_ascii_case("vue")
            || ext.eq_ignore_ascii_case("svelte")
            || ext.eq_ignore_ascii_case("ini")
            || ext.eq_ignore_ascii_case("cfg")
            || ext.eq_ignore_ascii_case("txt")
        {
            return true;
        }
    }
    matches!(
        p.file_name().and_then(|s| s.to_str()),
        Some(
            "Dockerfile"
                | "Makefile"
                | "Justfile"
                | "Cargo.lock"
                | ".env.example"
                | ".env.sample"
                | ".env.template"
                | ".gitlab-ci.yml"
                | ".editorconfig"
                | ".gitignore"
                | ".dockerignore"
        )
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_search_files(
    canon_root: &Path,
    dir: &Path,
    ignored: &[String],
    hidden: bool,
    visited_dirs: &mut HashSet<PathBuf>,
    seen_files: &mut HashSet<String>,
    out: &mut Vec<(String, PathBuf)>,
    max: usize,
    stats: &mut SkipStats,
) {
    if out.len() >= max {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let has_ig = !ignored.is_empty();
    let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
    let mut files_here: Vec<(String, PathBuf)> = Vec::new();
    for e in entries.flatten() {
        if out.len() + files_here.len() >= max {
            break;
        }
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if ft.is_symlink() {
            let Ok(canon_p) = crate::security::canonicalize_clean(&p) else {
                continue;
            };
            if !canon_p.starts_with(canon_root) {
                continue;
            }
            let Some(rel) = repo_rel_path(canon_root, &canon_p) else {
                continue;
            };
            if crate::security::path_touches_git_internal(&rel)
                || crate::security::canon_touches_git_internal(&canon_p)
            {
                continue;
            }
            let canon_name = canon_p.file_name().and_then(|s| s.to_str()).unwrap_or(name);
            if canon_p.is_dir() {
                if !should_traverse_dir(name, hidden) || !should_traverse_dir(canon_name, hidden) {
                    continue;
                }
                if has_ig && is_gitignored(ignored, canon_name, &rel) {
                    continue;
                }
                subdirs.push((rel, canon_p));
            } else if canon_p.is_file() {
                if !should_include_file(&canon_p, canon_name, hidden) {
                    stats.record(canon_name);
                    continue;
                }
                if has_ig && is_gitignored(ignored, canon_name, &rel) {
                    continue;
                }
                files_here.push((rel, canon_p));
            }
            continue;
        }
        if ft.is_dir() {
            if !should_traverse_dir(name, hidden) {
                continue;
            }
            let Some(rel) = repo_rel_path(canon_root, &p) else {
                continue;
            };
            if has_ig && is_gitignored(ignored, name, &rel) {
                continue;
            }
            subdirs.push((rel, p));
        } else if ft.is_file() {
            let Some(rel) = repo_rel_path(canon_root, &p) else {
                continue;
            };
            if !should_include_file(&p, name, hidden) {
                stats.record(name);
                continue;
            }
            if has_ig && is_gitignored(ignored, name, &rel) {
                continue;
            }
            files_here.push((rel, p));
        }
    }
    files_here.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    subdirs.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for item in files_here {
        if out.len() >= max {
            return;
        }
        if seen_files.insert(item.0.clone()) {
            out.push(item);
        }
    }
    for (_, sub) in subdirs {
        if out.len() >= max {
            return;
        }
        if visited_dirs.insert(sub.clone()) {
            collect_search_files(
                canon_root,
                &sub,
                ignored,
                hidden,
                visited_dirs,
                seen_files,
                out,
                max,
                stats,
            );
        }
    }
}

/// `zincos f <pat> [dir]` — compact file-path finder (case-insensitive, supports `a|b`).
#[cfg(test)]
pub fn cmd_find(pattern: &str, root: &Path) -> Result<GrepOut, String> {
    let repo_root = canonical_root_for_standalone(root)?;
    cmd_find_in_repo(&repo_root, &repo_root, pattern, &[root.to_path_buf()])
}

/// Repository-rooted file finder preserving full repo-relative prefixes and symlink containment.
#[cfg(test)]
pub fn cmd_find_in_repo(
    repo_root: &Path,
    base_dir: &Path,
    pattern: &str,
    targets: &[PathBuf],
) -> Result<GrepOut, String> {
    cmd_find_in_repo_opts(repo_root, base_dir, pattern, targets, false)
}

/// Options for `zincos f` file-path search.
#[derive(Clone, Debug, Default)]
pub struct FindOpts {
    pub hidden: bool,
    pub all: bool,
    pub globs: Vec<String>,
}

/// Repository-rooted file finder with explicit hidden-file traversal control.
#[cfg(test)]
pub fn cmd_find_in_repo_opts(
    repo_root: &Path,
    base_dir: &Path,
    pattern: &str,
    targets: &[PathBuf],
    hidden: bool,
) -> Result<GrepOut, String> {
    cmd_find_in_repo_with_opts(
        repo_root,
        base_dir,
        pattern,
        targets,
        &FindOpts {
            hidden,
            ..Default::default()
        },
    )
}

/// Repository-rooted file finder with hidden, `--all`, and `--glob` controls.
pub fn cmd_find_in_repo_with_opts(
    repo_root: &Path,
    base_dir: &Path,
    pattern: &str,
    targets: &[PathBuf],
    opts: &FindOpts,
) -> Result<GrepOut, String> {
    if pattern.is_empty() && opts.globs.is_empty() {
        return Err("empty pattern".to_string());
    }
    let canon_root = crate::security::canonicalize_clean(repo_root)
        .map_err(|_| format!("path not found: {}", repo_root.display()))?;
    let needles: Vec<(String, bool)> = pattern
        .split('|')
        .map(|s| s.to_lowercase())
        .filter(|s| !s.is_empty())
        .map(|s| {
            let is_glob = s.contains('*') || s.contains('?');
            (s, is_glob)
        })
        .collect();
    if needles.is_empty() && opts.globs.is_empty() {
        return Err("empty pattern".to_string());
    }
    let effective_targets: Vec<PathBuf> = if targets.is_empty() {
        vec![canon_root.clone()]
    } else {
        targets.to_vec()
    };
    let mut resolved_targets: Vec<(PathBuf, String)> = Vec::with_capacity(effective_targets.len());
    let mut seen_targets: HashSet<PathBuf> = HashSet::new();
    for raw in &effective_targets {
        let (canon, rel) = resolve_contained_target(&canon_root, base_dir, raw)?;
        if seen_targets.insert(canon.clone()) {
            resolved_targets.push((canon, rel));
        }
    }
    let ignored = load_simple_gitignore(&canon_root);
    let mut files = Vec::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    let mut seen_files: HashSet<String> = HashSet::new();
    let mut skips = SkipStats::default();
    for (canon, rel) in &resolved_targets {
        if files.len() > MAX_GREP_FILES {
            break;
        }
        if canon.is_file() {
            let fname = canon.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if !rel.is_empty() && !is_sensitive_secret_file(fname) && seen_files.insert(rel.clone())
            {
                files.push((rel.clone(), canon.clone()));
            }
        } else if canon.is_dir() && visited_dirs.insert(canon.clone()) {
            collect_search_files(
                &canon_root,
                canon,
                &ignored,
                opts.hidden,
                &mut visited_dirs,
                &mut seen_files,
                &mut files,
                MAX_GREP_FILES + 1,
                &mut skips,
            );
        }
    }
    let capped = files.len() > MAX_GREP_FILES;
    if capped {
        files.truncate(MAX_GREP_FILES);
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let scanned = files.len();
    let mut hits = Vec::new();
    for (rel, _) in files {
        if !opts.globs.is_empty() && !path_allowed_by_globs(&rel, &opts.globs) {
            continue;
        }
        let low = rel.to_lowercase();
        let name = low.rsplit('/').next().unwrap_or(low.as_str());
        let matched = needles.is_empty()
            || needles.iter().any(|(n, is_glob)| {
                if *is_glob {
                    crate::scan::glob_match(n, &low) || crate::scan::glob_match(n, name)
                } else {
                    low.contains(n.as_str())
                }
            });
        if matched {
            hits.push(rel);
        }
    }
    let total = hits.len();
    let mut out = String::new();
    const MAX_FIND_OUT: usize = 50;
    let emit_limit = if opts.all { total } else { MAX_FIND_OUT };
    for rel in hits.iter().take(emit_limit) {
        out.push_str(rel);
        out.push('\n');
    }
    if total > emit_limit {
        out.push_str(&format!("+{}f (-a for all)\n", total - emit_limit));
    }
    let mut foot = format!("-- {total} / {scanned} files");
    if capped {
        foot.push_str(&format!("; scan stopped at {MAX_GREP_FILES} files"));
    }
    if let Some(note) = skips.note() {
        foot.push_str(&format!("; {note}"));
    }
    out.push_str(&foot);
    out.push('\n');
    let matches = hits
        .into_iter()
        .map(|path| GrepMatch {
            path,
            line: 0,
            column: 0,
        })
        .collect();
    Ok(GrepOut {
        out,
        hits: total,
        matches,
    })
}

pub(crate) fn collect_code_files(
    root: &Path,
    dir: &Path,
    ignored: &[String],
    out: &mut Vec<(String, PathBuf)>,
    max: usize,
) {
    let canon_root =
        crate::security::canonicalize_clean(root).unwrap_or_else(|_| root.to_path_buf());
    let canon_dir = crate::security::canonicalize_clean(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !canon_dir.starts_with(&canon_root) {
        return;
    }
    let mut visited_dirs = HashSet::new();
    visited_dirs.insert(canon_dir.clone());
    collect_code_files_visited(
        &canon_root,
        &canon_dir,
        ignored,
        &mut visited_dirs,
        out,
        max,
    );
}

fn collect_code_files_visited(
    canon_root: &Path,
    dir: &Path,
    ignored: &[String],
    visited_dirs: &mut HashSet<PathBuf>,
    out: &mut Vec<(String, PathBuf)>,
    max: usize,
) {
    if out.len() >= max {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths = Vec::new();
    for e in entries.flatten() {
        if let Ok(ft) = e.file_type() {
            paths.push((e.path(), ft));
        }
    }
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    for (p, ft) in paths {
        if out.len() >= max {
            return;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if ft.is_symlink() {
            let Ok(canon_p) = crate::security::canonicalize_clean(&p) else {
                continue;
            };
            if !canon_p.starts_with(canon_root) {
                continue;
            }
            let Some(rel) = repo_rel_path(canon_root, &canon_p) else {
                continue;
            };
            if crate::security::path_touches_git_internal(&rel)
                || crate::security::canon_touches_git_internal(&canon_p)
            {
                continue;
            }
            let canon_name = canon_p.file_name().and_then(|s| s.to_str()).unwrap_or(name);
            if is_sensitive_secret_file(name) || is_sensitive_secret_file(canon_name) {
                continue;
            }
            if is_gitignored(ignored, canon_name, &rel) {
                continue;
            }
            if canon_p.is_dir() {
                if is_skipped_dir(name)
                    || name.starts_with('.')
                    || is_skipped_dir(canon_name)
                    || canon_name.starts_with('.')
                {
                    continue;
                }
                if visited_dirs.insert(canon_p.clone()) {
                    collect_code_files_visited(
                        canon_root,
                        &canon_p,
                        ignored,
                        visited_dirs,
                        out,
                        max,
                    );
                }
            } else if canon_p.is_file() && detect_lang_pub(&canon_p).is_some() {
                out.push((rel, canon_p));
            }
            continue;
        }
        let Some(rel) = repo_rel_path(canon_root, &p) else {
            continue;
        };
        if is_gitignored(ignored, name, &rel) {
            continue;
        }
        if ft.is_dir() {
            if is_skipped_dir(name) || name.starts_with('.') {
                continue;
            }
            if visited_dirs.insert(p.clone()) {
                collect_code_files_visited(canon_root, &p, ignored, visited_dirs, out, max);
            }
        } else if ft.is_file() && detect_lang_pub(&p).is_some() {
            out.push((rel, p));
        }
    }
}
