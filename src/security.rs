//! Single source of truth for path containment, secret/system-directory exclusion,
//! repository root inference (including `#zincos-root=` in `.mtimes`), and index layout.

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Component, Path, PathBuf};

const FORBIDDEN_SYSTEM_PREFIXES: &[&str] = &[
    "/etc", "/proc", "/sys", "/dev", "/boot", "/root", "/usr", "/bin", "/sbin", "/lib", "/lib64",
    "/var", "/run",
];

pub(crate) fn is_git_internal_component(name: &str) -> bool {
    name == ".git"
}

pub(crate) fn path_touches_git_internal(rel: &str) -> bool {
    rel.split(['/', '\\']).any(is_git_internal_component)
}

pub(crate) fn canon_touches_git_internal(canon: &Path) -> bool {
    canon
        .components()
        .any(|c| matches!(c, Component::Normal(os) if os == ".git"))
}

/// Sensitive secret files excluded from automatic discovery and direct access even under `--hidden`.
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
        ".npmrc" | ".pypirc" | ".netrc" | "id_rsa" | "id_ed25519" | "id_ecdsa" | "credentials.json"
    ) {
        return true;
    }
    low.ends_with(".pem") || low.ends_with(".key") || low.ends_with(".p12") || low.ends_with(".pfx")
}

/// System directories blocked for both CLI (Option A) and MCP regardless of `.git` presence.
pub(crate) fn is_forbidden_system_path(canon: &Path) -> bool {
    if canon.parent().is_none() {
        return true;
    }
    let s = canon.to_string_lossy();
    if s == "/" {
        return true;
    }
    if FORBIDDEN_SYSTEM_PREFIXES
        .iter()
        .any(|p| s == *p || s.starts_with(&format!("{p}/")))
    {
        return true;
    }
    let win = s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/");
    let win_low = win.to_ascii_lowercase();
    let bytes = win_low.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/' {
        let rest = &win_low[3..];
        const WIN_SYS_ROOTS: &[&str] = &[
            "windows",
            "program files",
            "program files (x86)",
            "programdata",
            "system volume information",
        ];
        if WIN_SYS_ROOTS
            .iter()
            .any(|p| rest == *p || rest.starts_with(&format!("{p}/")))
        {
            return true;
        }
    }
    false
}

/// Canonicalize a path, stripping the Windows verbatim prefix (`\\?\`) unless it is a UNC path (`\\?\UNC\`).
/// Resolves symlinks and 8.3 short names (e.g. `RUNNER~1` -> `runneradmin`) while keeping clean paths.
pub(crate) fn canonicalize_clean(p: &Path) -> std::io::Result<PathBuf> {
    let canon = fs::canonicalize(p)?;
    #[cfg(windows)]
    {
        if let Some(s) = canon.to_str() {
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                let is_unc = rest
                    .get(..4)
                    .is_some_and(|h| h.eq_ignore_ascii_case(r"UNC\"));
                if !is_unc {
                    return Ok(PathBuf::from(rest));
                }
            }
        }
    }
    Ok(canon)
}

/// Normalize a path for use as an in-memory map/slot key.
/// Canonicalizes via `canonicalize_clean` if it exists; otherwise canonicalizes its existing parent
/// and joins `file_name` (falling back to `p.to_path_buf()`).
pub(crate) fn normalize_path_key(p: &Path) -> PathBuf {
    if let Ok(c) = canonicalize_clean(p) {
        return c;
    }
    if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
        if !parent.as_os_str().is_empty() {
            if let Ok(cparent) = canonicalize_clean(parent) {
                return cparent.join(name);
            }
        }
    }
    p.to_path_buf()
}

/// Walk up ancestors of `start` looking for a repository marker (`.git` or `.zincos/idx`).
pub(crate) fn find_repo_root_ancestry(start: &Path) -> Option<PathBuf> {
    let seed = canonicalize_clean(start).unwrap_or_else(|_| start.to_path_buf());
    let mut cur = if seed.is_file() {
        seed.parent()?
    } else {
        seed.as_path()
    };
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

/// Resolve the `(idx_path, repo_root)` pair for a repository directory.
/// Only selects `.git/zincos/idx` when `<rp>/.git` is an actual directory (or already exists),
/// preventing creation of fake `.git/zincos/` directories in non-git folders.
pub(crate) fn repo_idx_pair(rp: PathBuf) -> (PathBuf, PathBuf) {
    let git_idx = rp.join(".git/zincos/idx");
    if git_idx.exists() {
        return (git_idx, rp);
    }
    let dot_idx = rp.join(".zincos/idx");
    if dot_idx.exists() {
        return (dot_idx, rp);
    }
    if rp.join(".git").is_dir() {
        (git_idx, rp)
    } else {
        (dot_idx, rp)
    }
}

/// Format the `.mtimes` manifest header recording both schema version and canonical `repo_root`.
pub(crate) fn format_mtimes_header(root: &Path, schema_ver: &str) -> String {
    let canon = canonicalize_clean(root).unwrap_or_else(|_| root.to_path_buf());
    format!(
        "#zincos-schema={schema_ver}\n#zincos-root={}\n",
        canon.display()
    )
}

/// Read `#zincos-root=<canon_root>` from `<idx_path>.mtimes` header if present.
pub(crate) fn read_mtimes_repo_root(idx_path: &Path) -> Option<PathBuf> {
    let mt_path = PathBuf::from(format!("{}.mtimes", idx_path.display()));
    let file = File::open(&mt_path).ok()?;
    let reader = BufReader::new(file);
    for line in reader.lines().take(8).map_while(Result::ok) {
        if let Some(rest) = line.strip_prefix("#zincos-root=") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Some(PathBuf::from(trimmed));
            }
        }
        if !line.starts_with('#') {
            break;
        }
    }
    None
}

/// Infer repository root for an index path:
/// 1. Structural layout `<root>/.git/zincos/idx` or `<root>/.zincos/idx` (authoritative, cannot be hijacked by `.mtimes`)
/// 2. Fallback for external `-o /tmp/x.idx` indexes: `#zincos-root=` in `<idx>.mtimes`, canonicalized and validated against system dirs
pub(crate) fn infer_repo_root(idx_path: &Path) -> Option<PathBuf> {
    let non_empty_parent = |p: &Path| {
        p.parent().map(|parent| {
            if parent.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                parent.to_path_buf()
            }
        })
    };
    if let Some(p1) = idx_path.parent() {
        if p1.file_name().and_then(|s| s.to_str()) == Some("zincos") {
            if let Some(p2) = p1.parent() {
                if p2.file_name().and_then(|s| s.to_str()) == Some(".git") {
                    return non_empty_parent(p2);
                }
            }
        }
        if p1.file_name().and_then(|s| s.to_str()) == Some(".zincos") {
            return non_empty_parent(p1);
        }
    }
    if let Some(root) = read_mtimes_repo_root(idx_path) {
        if let Ok(canon) = canonicalize_clean(&root) {
            if canon.is_dir() && !is_forbidden_system_path(&canon) {
                return Some(canon);
            }
        }
    }
    None
}

pub(crate) fn infer_repo_root_or_cwd(idx_path: &Path) -> PathBuf {
    infer_repo_root(idx_path).unwrap_or_else(|| PathBuf::from("."))
}

pub(crate) fn is_parent_multi_repo_workspace(dir: &Path) -> bool {
    if dir.join(".git").exists() || dir.join(".zincos/idx").exists() {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() && (p.join(".git").exists() || p.join(".zincos/idx").exists()) {
            return true;
        }
    }
    false
}

/// Strict MCP repository root gate: rejects forbidden system dirs, multi-repo parent workspaces,
/// bare `/tmp`, and non-repo dirs outside `/tmp/<subdir>`.
pub(crate) fn validate_mcp_repo_dir(canon: &Path) -> Result<(), String> {
    if is_forbidden_system_path(canon) {
        return Err(format!(
            "repo root is not an allowed repository directory: {}",
            canon.display()
        ));
    }
    if canon.join(".git").exists() || canon.join(".zincos/idx").is_file() {
        return Ok(());
    }
    if is_parent_multi_repo_workspace(canon) {
        return Err(format!(
            "repo root '{}' is a multi-repo workspace, not a repository",
            canon.display()
        ));
    }
    let tmp =
        canonicalize_clean(std::env::temp_dir().as_path()).unwrap_or_else(|_| std::env::temp_dir());
    if canon != tmp && canon.starts_with(&tmp) {
        return Ok(());
    }
    Err(format!(
        "repo root is not a repository (missing .git or .zincos/idx): {}",
        canon.display()
    ))
}

/// Resolve an index-supplied relative path safely inside `repo_root` (rejecting traversal,
/// symlinks escaping `repo_root`, forbidden system dirs, `.git` internals, and secrets).
pub(crate) fn resolve_contained_index_path(repo_root: &Path, raw_rel: &str) -> Option<PathBuf> {
    let canon_root = canonicalize_clean(repo_root).ok()?;
    if is_forbidden_system_path(&canon_root) {
        return None;
    }
    resolve_contained_target(&canon_root, &canon_root, Path::new(raw_rel))
        .ok()
        .map(|(canon, _)| canon)
}

/// Resolve `raw_target` relative to `base_dir` (if relative), canonicalize it, and verify:
/// - not a forbidden system path
/// - stays strictly inside `canon_root` (no `../` or external symlink escapes)
/// - does not touch `.git` internals
/// - is not a sensitive secret file (neither by raw name nor canonical symlink target)
pub(crate) fn resolve_contained_target(
    canon_root: &Path,
    base_dir: &Path,
    raw_target: &Path,
) -> Result<(PathBuf, String), String> {
    let raw_fname = raw_target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if is_sensitive_secret_file(raw_fname) {
        return Err(format!(
            "access to sensitive secret file is excluded: {}",
            raw_target.display()
        ));
    }
    let raw_str = raw_target.to_string_lossy();
    if path_touches_git_internal(&raw_str) {
        return Err(format!(
            "access to .git internals is excluded: {}",
            raw_target.display()
        ));
    }
    let joined = if raw_target.is_absolute() {
        raw_target.to_path_buf()
    } else {
        base_dir.join(raw_target)
    };
    let canon = canonicalize_clean(&joined)
        .map_err(|_| format!("path not found: {}", raw_target.display()))?;
    if is_forbidden_system_path(&canon) {
        return Err(format!(
            "access to system directory is excluded: {}",
            raw_target.display()
        ));
    }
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
    if path_touches_git_internal(&rel) || canon_touches_git_internal(&canon) {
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

/// Resolve the canonical repository root for search commands (`f`, `g`) consistently across CLI and MCP,
/// rejecting forbidden system directories even when invoked outside a `.git` repository.
pub fn resolve_search_repo_root(
    explicit_repo: Option<&Path>,
    base_dir: &Path,
    targets: &[PathBuf],
) -> Result<PathBuf, String> {
    let resolved = if let Some(repo) = explicit_repo {
        let canon =
            canonicalize_clean(repo).map_err(|_| format!("path not found: {}", repo.display()))?;
        if is_forbidden_system_path(&canon) {
            return Err(format!(
                "access to system directory is excluded: {}",
                repo.display()
            ));
        }
        if canon.is_file() {
            canon
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("invalid repo root: {}", repo.display()))?
        } else {
            canon
        }
    } else if !targets.is_empty() && targets.iter().all(|t| t.is_absolute()) {
        let first = &targets[0];
        if let Some(found) = find_repo_root_ancestry(first) {
            canonicalize_clean(&found).unwrap_or(found)
        } else if let Some(cwd_repo) = find_repo_root_ancestry(base_dir) {
            // Keep caller's repo root so `resolve_contained_target` enforces containment.
            canonicalize_clean(&cwd_repo).unwrap_or(cwd_repo)
        } else if let Ok(canon_base) = canonicalize_clean(base_dir) {
            if targets.iter().all(|t| {
                canonicalize_clean(t)
                    .map(|c| !is_forbidden_system_path(&c) && c.starts_with(&canon_base))
                    .unwrap_or(false)
            }) {
                canon_base
            } else {
                let canon = canonicalize_clean(first)
                    .map_err(|_| format!("path not found: {}", first.display()))?;
                if is_forbidden_system_path(&canon) {
                    return Err(format!(
                        "access to system directory is excluded: {}",
                        first.display()
                    ));
                }
                if canon.is_file() {
                    canon
                        .parent()
                        .map(Path::to_path_buf)
                        .ok_or_else(|| format!("invalid path: {}", first.display()))?
                } else {
                    canon
                }
            }
        } else {
            let canon = canonicalize_clean(first)
                .map_err(|_| format!("path not found: {}", first.display()))?;
            if is_forbidden_system_path(&canon) {
                return Err(format!(
                    "access to system directory is excluded: {}",
                    first.display()
                ));
            }
            if canon.is_file() {
                canon
                    .parent()
                    .map(Path::to_path_buf)
                    .ok_or_else(|| format!("invalid path: {}", first.display()))?
            } else {
                canon
            }
        }
    } else if let Some(found) = find_repo_root_ancestry(base_dir) {
        canonicalize_clean(&found).unwrap_or(found)
    } else {
        canonicalize_clean(base_dir)
            .map_err(|_| format!("path not found: {}", base_dir.display()))?
    };

    if is_forbidden_system_path(&resolved) {
        return Err(format!(
            "access to system directory is excluded: {}",
            resolved.display()
        ));
    }
    Ok(resolved)
}

/// Unified CLI path validator (`sig`, `m`, `x`, `anchor`):
/// - Always blocks sensitive secret files (raw name and canonical symlink target)
/// - Always blocks `.git` internals
/// - Always blocks forbidden system directories (`/`, `/etc`, `/proc`, `/sys`, `/root`, `/var`, `/usr`, ...)
/// - When CWD is inside a repository, enforces strict repository containment (allowing explicit
///   absolute paths belonging to another repository).
/// - Outside any repository, permits ordinary user directories (e.g. `~/scratch`, `/tmp/...`).
pub fn validate_cli_path(cwd: &Path, raw_target: &Path) -> Result<PathBuf, String> {
    let fname = raw_target
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if is_sensitive_secret_file(fname) {
        return Err(format!(
            "access to sensitive secret file is excluded: {}",
            raw_target.display()
        ));
    }
    let rel_str = raw_target.to_string_lossy();
    if path_touches_git_internal(&rel_str) {
        return Err(format!(
            "access to .git internals is excluded: {}",
            raw_target.display()
        ));
    }
    let joined = if raw_target.is_absolute() {
        raw_target.to_path_buf()
    } else {
        cwd.join(raw_target)
    };
    let canon = canonicalize_clean(&joined)
        .map_err(|_| format!("path not found: {}", raw_target.display()))?;
    if is_forbidden_system_path(&canon) {
        return Err(format!(
            "access to system directory is excluded: {}",
            raw_target.display()
        ));
    }
    if canon_touches_git_internal(&canon) {
        return Err(format!(
            "access to .git internals is excluded: {}",
            raw_target.display()
        ));
    }
    if canon.is_file() {
        let canon_fname = canon.file_name().and_then(|s| s.to_str()).unwrap_or("");
        if is_sensitive_secret_file(canon_fname) {
            return Err(format!(
                "access to sensitive secret file is excluded: {}",
                raw_target.display()
            ));
        }
    }
    if let Some(repo_root) = find_repo_root_ancestry(cwd) {
        let canon_root = canonicalize_clean(&repo_root).unwrap_or(repo_root);
        let effective_root = if raw_target.is_absolute() {
            find_repo_root_ancestry(&canon)
                .map(|r| canonicalize_clean(&r).unwrap_or(r))
                .unwrap_or(canon_root)
        } else {
            canon_root
        };
        let (contained, _) = resolve_contained_target(&effective_root, cwd, raw_target)?;
        return Ok(contained);
    }
    Ok(canon)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn fresh_tmp(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("zincos_sec_{tag}_{}_{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn b01_cli_path_blocks_symlink_to_env_traversal_and_system_dirs_in_git_repo() {
        let parent = fresh_tmp("b01");
        let repo = parent.join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join(".env"), "SECRET=123\n").unwrap();
        fs::write(repo.join("src/ok.rs"), "pub fn ok() {}\n").unwrap();
        fs::write(parent.join("outside_secret.rs"), "const X: u8 = 1;\n").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(repo.join(".env"), repo.join("link_env.py")).unwrap();
            let err = validate_cli_path(&repo, Path::new("link_env.py")).unwrap_err();
            assert!(
                err.contains("sensitive secret"),
                "symlink to .env must be blocked: {err}"
            );
        }

        let err_trav = validate_cli_path(&repo, Path::new("../outside_secret.rs")).unwrap_err();
        assert!(
            err_trav.contains("escapes repository root"),
            "traversal outside repo must be blocked: {err_trav}"
        );

        #[cfg(unix)]
        let sys_dir = Path::new("/etc");
        #[cfg(windows)]
        let sys_dir = Path::new(r"C:\Windows");
        let err_etc = validate_cli_path(&repo, sys_dir).unwrap_err();
        assert!(
            err_etc.contains("system directory"),
            "{} must be blocked: {err_etc}",
            sys_dir.display()
        );

        assert!(validate_cli_path(&repo, Path::new("src/ok.rs")).is_ok());
        assert!(validate_cli_path(&repo, Path::new("src")).is_ok());

        let _ = fs::remove_dir_all(&parent);
    }

    #[test]
    fn b03_cli_option_a_blocks_system_paths_and_secrets_outside_git_but_allows_user_dirs() {
        let nongit = fresh_tmp("b03");
        fs::write(nongit.join("ok.rs"), "pub fn ok() {}\n").unwrap();
        fs::write(nongit.join(".env"), "TOKEN=abc\n").unwrap();

        #[cfg(unix)]
        let (sys_dir, sys_file) = (Path::new("/etc"), Path::new("/etc/passwd"));
        #[cfg(windows)]
        let (sys_dir, sys_file) = (
            Path::new(r"C:\Windows"),
            Path::new(r"C:\Windows\System32\drivers\etc\hosts"),
        );
        assert!(validate_cli_path(&nongit, sys_file).is_err());
        assert!(validate_cli_path(&nongit, sys_dir).is_err());
        assert!(validate_cli_path(&nongit, Path::new("/")).is_err());
        assert!(validate_cli_path(&nongit, Path::new(".env")).is_err());
        assert!(resolve_search_repo_root(None, &nongit, &[sys_file.to_path_buf()]).is_err());
        assert!(resolve_search_repo_root(None, &nongit, &[sys_dir.to_path_buf()]).is_err());

        // Option A: normal user directories without .git are permitted.
        assert!(validate_cli_path(&nongit, Path::new("ok.rs")).is_ok());
        assert!(validate_cli_path(&nongit, Path::new(".")).is_ok());
        assert!(resolve_search_repo_root(None, &nongit, &[PathBuf::from(".")]).is_ok());

        let _ = fs::remove_dir_all(&nongit);
    }

    #[test]
    fn b02_repo_idx_pair_never_picks_git_dir_when_not_a_git_repo() {
        let base = fresh_tmp("b02_pair");
        let nongit = base.join("plain");
        let gitrepo = base.join("gitrepo");
        fs::create_dir_all(&nongit).unwrap();
        fs::create_dir_all(gitrepo.join(".git")).unwrap();

        let (ng_idx, _) = repo_idx_pair(nongit.clone());
        assert_eq!(ng_idx, nongit.join(".zincos/idx"));

        let (g_idx, _) = repo_idx_pair(gitrepo.clone());
        assert_eq!(g_idx, gitrepo.join(".git/zincos/idx"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn b04_mtimes_persisted_root_resolves_external_index_without_cwd_contamination() {
        let base = fresh_tmp("b04");
        let repo = base.join("real_repo");
        let ext_dir = base.join("ext");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir_all(&ext_dir).unwrap();
        fs::write(
            repo.join("src/main.rs"),
            "pub fn real_repo_marker_fn() -> u32 { 777 }\n",
        )
        .unwrap();

        let ext_idx = ext_dir.join("custom.z2c");
        let inv_path = PathBuf::from(format!("{}.inv", ext_idx.display()));
        let g = crate::scan::scan_dir_with_inv(&repo, Some(&inv_path));
        g.save(&ext_idx).unwrap();
        let mt_path = PathBuf::from(format!("{}.mtimes", ext_idx.display()));
        let manifest = format!(
            "{}{}",
            format_mtimes_header(&repo, crate::INDEX_SCHEMA_VER),
            crate::intel::compute_manifest(&repo)
        );
        fs::write(&mt_path, manifest).unwrap();

        let canon_repo = canonicalize_clean(&repo).unwrap();
        assert_eq!(
            infer_repo_root(&ext_idx).as_deref(),
            Some(canon_repo.as_path())
        );

        let brief = crate::tools::cmd_brief(
            "real_repo_marker_fn",
            &ext_idx,
            &infer_repo_root_or_cwd(&ext_idx),
            3,
            800,
        )
        .unwrap();
        assert!(
            brief.contains("real_repo_marker_fn") && brief.contains("777"),
            "brief with external idx failed to read real repo: {brief}"
        );

        let ctx = crate::intel::cmd_ctx("real_repo_marker_fn", &ext_idx, 400).unwrap();
        assert!(
            ctx.contains("pub fn real_repo_marker_fn()"),
            "ctx with external idx failed to read real repo signature: {ctx}"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn r4_security_hardening_blocks_git_subdir_symlink_mtimes_hijack_bare_tmp_and_multi_ws() {
        let base = fresh_tmp("r4_hard");
        let repo = base.join("repo");
        fs::create_dir_all(repo.join(".git/hooks")).unwrap();
        fs::create_dir_all(repo.join(".git/zincos")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(
            repo.join(".git/hooks/pre-commit"),
            "#!/bin/sh\nSECRET_HOOK_TOKEN\n",
        )
        .unwrap();
        fs::write(repo.join("src/ok.rs"), "pub fn ok() {}\n").unwrap();

        // 1. Symlink to `.git/hooks` inside repo MUST NOT be traversed by grep, find, or map.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(repo.join(".git/hooks"), repo.join("evil_hooks")).unwrap();
            let g_res = crate::grep::cmd_grep_in_repo(
                &repo,
                &repo,
                "SECRET_HOOK_TOKEN",
                &[PathBuf::from(".")],
                &crate::grep::GrepOpts::default(),
            )
            .unwrap();
            assert_eq!(
                g_res.hits, 0,
                "grep traversed symlink into .git/hooks: {}",
                g_res.out
            );

            let f_res = crate::grep::cmd_find_in_repo_with_opts(
                &repo,
                &repo,
                "pre-commit",
                &[PathBuf::from(".")],
                &crate::grep::FindOpts {
                    hidden: true,
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(
                f_res.hits, 0,
                "find traversed symlink into .git/hooks: {}",
                f_res.out
            );
        }

        // 2. Crafted `#zincos-root=/etc` in external `.mtimes` MUST be ignored; in-repo `.git/zincos/idx` cannot be hijacked.
        let ext_idx = base.join("evil.idx");
        fs::write(
            base.join("evil.idx.mtimes"),
            "#zincos-schema=v1.6.2\n#zincos-root=/etc\n",
        )
        .unwrap();
        assert_eq!(
            infer_repo_root(&ext_idx),
            None,
            "#zincos-root=/etc must be rejected"
        );

        let in_repo_idx = repo.join(".git/zincos/idx");
        fs::write(
            repo.join(".git/zincos/idx.mtimes"),
            format!("#zincos-schema=v1.6.2\n#zincos-root={}\n", base.display()),
        )
        .unwrap();
        assert_eq!(
            infer_repo_root(&in_repo_idx).as_deref(),
            Some(repo.as_path()),
            "in-repo .git/zincos/idx layout must override .mtimes"
        );

        // 3. Bare /tmp and /tmp/<multi_repo_ws> MUST be rejected by validate_mcp_repo_dir.
        let canon_tmp = canonicalize_clean(std::env::temp_dir().as_path()).unwrap();
        assert!(
            validate_mcp_repo_dir(&canon_tmp).is_err(),
            "bare /tmp must be rejected"
        );
        let canon_base = canonicalize_clean(&base).unwrap();
        assert!(
            validate_mcp_repo_dir(&canon_base).is_err(),
            "/tmp multi-repo workspace must be rejected"
        );

        // 4. Crafted index paths escaping root or pointing to secrets are rejected.
        assert!(resolve_contained_index_path(&repo, "../../../etc/passwd").is_none());
        assert!(resolve_contained_index_path(&repo, ".env").is_none());
        assert!(resolve_contained_index_path(&repo, ".git/hooks/pre-commit").is_none());
        assert!(resolve_contained_index_path(&repo, "src/ok.rs").is_some());

        let _ = fs::remove_dir_all(&base);
    }
}
