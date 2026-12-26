use super::find::is_searchable_file;
use crate::scan::is_skipped_dir;
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

pub use crate::security::resolve_search_repo_root;
pub(crate) use crate::security::{
    find_repo_root_ancestry, is_git_internal_component, is_sensitive_secret_file,
    path_touches_git_internal, repo_rel_path, resolve_contained_target,
};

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

#[cfg(test)]
pub(super) fn canonical_root_for_standalone(target: &Path) -> Result<PathBuf, String> {
    let canon = crate::security::canonicalize_clean(target)
        .map_err(|_| format!("path not found: {}", target.display()))?;
    if let Some(found) = find_repo_root_ancestry(&canon) {
        return crate::security::canonicalize_clean(&found).or(Ok(found));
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
