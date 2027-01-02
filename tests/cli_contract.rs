//! CLI contract tests for failure paths that used to report success.
//!
//! An agent that trusts exit codes must not read "0chg" / an empty profile as a
//! valid answer when the underlying query never ran or the path does not exist.

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_zincos")
}

fn build_index(root: &Path, scratch: &Path) -> PathBuf {
    let idx = scratch.join("idx");
    let out = Command::new(bin())
        .arg("b")
        .arg(root)
        .arg("-o")
        .arg(&idx)
        .current_dir(root)
        .output()
        .expect("spawn zincos b");
    assert!(
        out.status.success(),
        "index build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    idx
}

fn run(root: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .args(args)
        .current_dir(root)
        .output()
        .expect("spawn zincos");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn unresolved_queries_exit_nonzero_instead_of_reporting_no_change() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_cli_contract_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = build_index(&root, &scratch);
    let idx_s = idx.to_string_lossy().to_string();

    // A pathspec git cannot resolve must surface git's failure, not `0chg`.
    let (code, stdout, stderr) = run(
        &root,
        &["impact", "zzz_no_such_rev_zzz", "-i", idx_s.as_str()],
    );
    assert_ne!(
        code, 0,
        "expected failure, got stdout={stdout} stderr={stderr}"
    );
    assert!(
        stderr.contains("git:"),
        "expected the git reason in stderr, got: {stderr}"
    );
    assert!(!stdout.contains("0chg"), "must not claim 0chg: {stdout}");

    // A temporal profile for a path that is neither on disk nor in `.hist` is empty
    // by accident, not by fact.
    let (code, stdout, stderr) = run(
        &root,
        &["temporal", "zzz_no_such_file.rs", "-i", idx_s.as_str()],
    );
    assert_ne!(
        code, 0,
        "expected failure, got stdout={stdout} stderr={stderr}"
    );
    assert!(
        stderr.contains("path not found"),
        "expected a path error, got: {stderr}"
    );

    // Controls: the happy paths still succeed and still answer.
    // `0chg` is the correct report for a clean tree; what matters is that git ran.
    let (code, stdout, stderr) = run(&root, &["impact", "-i", idx_s.as_str()]);
    assert_eq!(code, 0, "impact without pathspec must succeed: {stderr}");
    assert!(
        stdout.contains("CHG:") || stdout.contains("0chg"),
        "expected a change report: {stdout}"
    );

    let (code, stdout, stderr) = run(&root, &["temporal", "src/main.rs", "-i", idx_s.as_str()]);
    assert_eq!(code, 0, "temporal on a real file must succeed: {stderr}");
    assert!(
        stdout.contains("TEMPORAL: src/main.rs"),
        "expected a temporal profile: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&scratch);
}

/// Tracebacks and pytest print a suffix, not a path. A model that pastes
/// `cse_main.py:cse` back must not need a `find` turn to learn the prefix -- and the
/// resolver must never guess between two files that share the suffix.
#[test]
fn a_bare_basename_resolves_through_the_index_not_the_cwd() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_suffix_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = build_index(&root, &scratch);
    let idx_s = idx.to_string_lossy().to_string();

    // `main.rs` lives at the repository root, so the suffix and the path coincide; the
    // interesting case is the one under `src/`.
    let (code, stdout, stderr) = run(&root, &["x", "brief.rs:cmd_brief", "-i", idx_s.as_str()]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.starts_with("src/tools/brief.rs#"),
        "expected the resolved path on the banner, got: {stdout}"
    );

    // A suffix shared by many files is a question, not a guess.
    let (code, _stdout, stderr) = run(&root, &["x", "mod.rs:nothing", "-i", idx_s.as_str()]);
    assert_ne!(code, 0);
    assert!(stderr.contains("ambiguous path"), "got: {stderr}");
    assert!(stderr.contains("add the prefix"), "got: {stderr}");
    let _ = std::fs::remove_dir_all(&scratch);
}

/// Every other command accepts an index that lives outside the working directory (`-i
/// /tmp/x.idx`); the semantic family demanded it live under the cwd, which made it
/// unusable in a bench or CI that keeps the index elsewhere. The file still has to pass
/// the secret/.git/system checks, anchored on itself.
#[test]
fn an_index_outside_the_cwd_is_still_an_index() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_idx_out_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = build_index(&root, &scratch);
    let idx_s = idx.to_string_lossy().to_string();
    assert!(
        !idx_s.starts_with(root.to_string_lossy().as_ref()),
        "the fixture must sit outside the repo: {idx_s}"
    );

    let (code, stdout, stderr) = run(&root, &["relations", "cmd_diff", "-i", idx_s.as_str()]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(!stdout.is_empty(), "relations answered nothing");

    // The boundary that matters is unchanged: a traversal in `-i` is still refused.
    let (code, _out, stderr) = run(&root, &["relations", "x", "-i", "../../etc/passwd"]);
    assert_ne!(code, 0);
    assert!(stderr.contains("traversal"), "got: {stderr}");
    let _ = std::fs::remove_dir_all(&scratch);
}
