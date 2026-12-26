use super::find::is_searchable_file;
use crate::scan::is_skipped_dir;
use std::fs;
use std::path::{Component, Path, PathBuf};

const HIDDEN_CONFIG_DIRS: &[&str] = &[
    ".github",
    ".gitlab",
    ".circleci",
    ".vscode",
    ".devcontainer",
];

const HIDDEN_CONFIG_FILES: &[&str] = &[
    ".gitlab-ci.yml",
    ".env.example",
    ".env.sample",
    ".env.template",
];

pub(crate) fn is_git_internal_component(name: &str) -> bool {
    name == ".git"
}

pub(crate) fn path_touches_git_internal(rel: &str) -> bool {
    rel.split('/').any(is_git_internal_component)
}

/// Sensitive secret files excluded from automatic discovery even when `--hidden` is enabled.
pub(crate) fn is_sensitive_secret_file(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        ".env.example" | ".env.sample" | ".env.template"
    ) {
        return false;
    }
    if low == ".env" || low.starts_with(".env.") {
        return true;
    }
    if matches!(
        low.as_str(),
        ".npmrc"
            | ".pypirc"
            | ".netrc"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "credentials.json"
    ) {
        return true;
    }
    low.ends_with(".pem") || low.ends_with(".key") || low.ends_with(".p12") || low.ends_with(".pfx")
}

/// Explicit hidden directory traversal policy: `.git` is always excluded; CI/editor config dirs are
/// allowed by default; other dotfiles/dirs require `--hidden` (still respecting `.gitignore`).
pub(crate) fn should_traverse_dir(name: &str, hidden: bool) -> bool {
    if is_git_internal_component(name) || is_skipped_dir(name) {
        return false;
    }
    if name.starts_with('.') {
        hidden || HIDDEN_CONFIG_DIRS.contains(&name)
    } else {
        true
    }
}

/// Explicit file inclusion policy for search/find: excludes `.git` and sensitive secrets even under `--hidden`.
pub(crate) fn should_include_file(p: &Path, name: &str, hidden: bool) -> bool {
    if is_git_internal_component(name) || is_sensitive_secret_file(name) {
        return false;
    }
    if name.starts_with('.') {
        if HIDDEN_CONFIG_FILES.contains(&name) {
            return true;
        }
        if !hidden {
            return false;
        }
    }
    is_searchable_file(p)
}

/// Walk up ancestors of `start` looking for a repository marker (`.git` or `.zincos/idx`).
pub(crate) fn find_repo_root_ancestry(start: &Path) -> Option<PathBuf> {
    let seed = fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    let mut cur = if seed.is_file() { seed.parent()? } else { seed.as_path() };
    loop {
        if cur.join(".git").exists() || cur.join(".zincos/idx").exists() {
            return Some(cur.to_path_buf());
        }
        cur = cur.parent()?;
    }
}

/// Compute a normalized POSIX-style path relative to `canon_root` without string concatenation.
/// Returns `None` if `abs_path` is not strictly inside (or equal to) `canon_root`.
pub(crate) fn repo_rel_path(canon_root: &Path, abs_path: &Path) -> Option<String> {
    let stripped = abs_path.strip_prefix(canon_root).ok()?;
    let mut parts: Vec<String> = Vec::new();
    for comp in stripped.components() {
        match comp {
            Component::Normal(os) => parts.push(os.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.join("/"))
}

/// Resolve the canonical repository root for search commands (`f`, `g`) consistently across CLI and MCP.
pub fn resolve_search_repo_root(
    explicit_repo: Option<&Path>,
    base_dir: &Path,
    targets: &[PathBuf],
) -> Result<PathBuf, String> {
    if let Some(repo) = explicit_repo {
        let canon = fs::canonicalize(repo)
            .map_err(|_| format!("path not found: {}", repo.display()))?;
        return if canon.is_file() {
            canon
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("invalid repo root: {}", repo.display()))
        } else {
            Ok(canon)
        };
    }
    if !targets.is_empty() && targets.iter().all(|t| t.is_absolute()) {
        let first = &targets[0];
        if let Some(found) = find_repo_root_ancestry(first) {
            return fs::canonicalize(&found).or(Ok(found));
        }
        // If the caller is inside a git repo and passed an absolute path outside any git repo
        // (e.g. `cd repo && zincos g root /etc/passwd`), keep the caller's repo root so
        // `resolve_contained_target` enforces containment instead of pivoting to `/etc`.
        if let Some(cwd_repo) = find_repo_root_ancestry(base_dir) {
            return fs::canonicalize(&cwd_repo).or(Ok(cwd_repo));
        }
        if let Ok(canon_base) = fs::canonicalize(base_dir) {
            if targets.iter().all(|t| {
                fs::canonicalize(t)
                    .map(|c| c.starts_with(&canon_base))
                    .unwrap_or(false)
            }) {
                return Ok(canon_base);
            }
        }
        let canon = fs::canonicalize(first)
            .map_err(|_| format!("path not found: {}", first.display()))?;
        return if canon.is_file() {
            canon
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("invalid path: {}", first.display()))
        } else {
            Ok(canon)
        };
    }
    if let Some(found) = find_repo_root_ancestry(base_dir) {
        return fs::canonicalize(&found).or(Ok(found));
    }
    fs::canonicalize(base_dir).map_err(|_| format!("path not found: {}", base_dir.display()))
}

/// Resolve `raw_target` relative to `base_dir` (if relative), canonicalize it, and verify it stays inside `canon_root`.
pub(crate) fn resolve_contained_target(
    canon_root: &Path,
    base_dir: &Path,
    raw_target: &Path,
) -> Result<(PathBuf, String), String> {
    let joined = if raw_target.is_absolute() {
        raw_target.to_path_buf()
    } else {
        base_dir.join(raw_target)
    };
    let canon = fs::canonicalize(&joined)
        .map_err(|_| format!("path not found: {}", raw_target.display()))?;
    if !canon.starts_with(canon_root) {
        return Err(format!(
            "path escapes repository root: {} (root: {})",
            raw_target.display(),
            canon_root.display()
        ));
    }
    let rel = repo_rel_path(canon_root, &canon).ok_or_else(|| {
        format!(
            "path escapes repository root: {} (root: {})",
            raw_target.display(),
            canon_root.display()
        )
    })?;
    if path_touches_git_internal(&rel) {
        return Err(format!(
            "access to .git internals is excluded: {}",
            raw_target.display()
        ));
    }
    if canon.is_file() {
        let fname = canon.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if is_sensitive_secret_file(fname) {
            return Err(format!(
                "access to sensitive secret file is excluded: {}",
                raw_target.display()
            ));
        }
    }
    Ok((canon, rel))
}

#[cfg(test)]
pub(super) fn canonical_root_for_standalone(target: &Path) -> Result<PathBuf, String> {
    let canon = fs::canonicalize(target)
        .map_err(|_| format!("path not found: {}", target.display()))?;
    if let Some(found) = find_repo_root_ancestry(&canon) {
        return fs::canonicalize(&found).or(Ok(found));
    }
    if canon.is_file() {
        canon
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| format!("path not found: {}", target.display()))
    } else {
        Ok(canon)
    }
}

