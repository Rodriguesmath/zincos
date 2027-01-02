//! `zincos doctor`: the one command that answers "is this installation able to answer".
//!
//! Every other surface assumes a working index and a fresh schema; when one of those is
//! wrong the answer is `0hit` or `E:load:bad index header`, which reads like "your
//! question found nothing" rather than "your index is from another version". A model that
//! gets a wrong-but-plausible answer has no reason to run a diagnostic, so the diagnostic
//! has to be one call, name the failing piece, and end on the command that fixes it.
//!
//! Output is a check per line (`[ok]` / `[warn]` / `[fail]`) and a closing verdict. Exit
//! code is `0` when nothing failed and `1` when any check did, so a CI step or an agent can
//! branch on it without parsing the text.

use crate::graph::Graph;
use crate::security;
use std::fs;
use std::path::{Path, PathBuf};

/// What a check found, in the three levels the closing verdict counts.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Ok,
    Warn,
    Fail,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Ok => "ok",
            Level::Warn => "warn",
            Level::Fail => "fail",
        }
    }
}

/// The `#zincos-schema=` line of an index's `.mtimes` sidecar, if present.
fn idx_schema(idx: &Path) -> Option<String> {
    let mt = PathBuf::from(format!("{}.mtimes", idx.display()));
    let raw = fs::read_to_string(mt).ok()?;
    raw.lines()
        .next()?
        .trim()
        .strip_prefix("#zincos-schema=")
        .map(str::to_string)
}

/// Whether an agent instruction file in this tree already carries the zincos block.
fn agent_snippet_state(root: &Path) -> Option<&'static str> {
    const CANDIDATES: [&str; 4] = [
        "AGENTS.md",
        "CLAUDE.md",
        "GEMINI.md",
        ".github/copilot-instructions.md",
    ];
    for rel in CANDIDATES {
        let p = root.join(rel);
        if let Ok(raw) = fs::read_to_string(&p) {
            if raw.contains("<!-- zincos") {
                return Some(rel);
            }
        }
    }
    None
}

/// Human-sized age of an index, from its mtime, in the coarsest unit that fits.
fn age_of(idx: &Path) -> Option<String> {
    let secs = fs::metadata(idx)
        .ok()?
        .modified()
        .ok()?
        .elapsed()
        .ok()?
        .as_secs();
    Some(match secs {
        0..=90 => format!("{secs}s ago"),
        91..=5400 => format!("{}m ago", secs / 60),
        5401..=172_800 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
    })
}

/// Run every check for `idx` (already resolved) and return the report plus whether any
/// check failed.
pub(crate) fn cmd_doctor(idx: &Path, as_json: bool) -> (String, bool) {
    let mut rows: Vec<(Level, String, String)> = Vec::new();
    let mut push =
        |level: Level, name: &str, detail: String| rows.push((level, name.to_string(), detail));

    push(
        Level::Ok,
        "version",
        format!(
            "{} (index schema {})",
            env!("CARGO_PKG_VERSION"),
            crate::INDEX_SCHEMA_VER
        ),
    );

    let root = security::read_mtimes_repo_root(idx)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));

    match Graph::load(idx) {
        Ok(g) => {
            let bytes = fs::metadata(idx).map(|m| m.len()).unwrap_or(0);
            push(
                Level::Ok,
                "index",
                format!(
                    "{} -> N{} E{} F{}, {}B{}",
                    idx.display(),
                    g.nodes.len(),
                    g.edges.len(),
                    g.files,
                    bytes,
                    age_of(idx).map(|a| format!(", {a}")).unwrap_or_default()
                ),
            );
        }
        Err(e) => push(Level::Fail, "index", format!("{} -> {e}", idx.display())),
    }

    match (idx_schema(idx), idx.is_file()) {
        (Some(v), _) if v == crate::INDEX_SCHEMA_VER => {
            push(Level::Ok, "schema", format!("{v} matches the binary"))
        }
        (Some(v), _) => push(
            Level::Fail,
            "schema",
            format!(
                "index is {v}, binary is {} -- rebuild with `zincos b . -f`",
                crate::INDEX_SCHEMA_VER
            ),
        ),
        (None, true) => push(
            Level::Warn,
            "schema",
            "no `.mtimes` sidecar: freshness and root cannot be checked, and incremental \
             rebuild will be a full scan"
                .to_string(),
        ),
        // No index at all: the `index` check already failed and named the build command.
        // Reporting the same absence twice inflates the fail count a caller reads.
        (None, false) => {}
    }

    let dir = idx.parent().unwrap_or(Path::new("."));
    let dir_state = fs::metadata(dir);
    match dir_state {
        Ok(m) if m.permissions().readonly() => push(
            Level::Fail,
            "writable",
            format!("{} is read-only: a rebuild cannot write", dir.display()),
        ),
        Ok(_) => push(
            Level::Ok,
            "writable",
            format!("{} is writable", dir.display()),
        ),
        Err(_) => push(
            Level::Warn,
            "writable",
            format!(
                "{} does not exist yet (created by the first build)",
                dir.display()
            ),
        ),
    }

    if root.join(".git").exists() {
        push(
            Level::Ok,
            "git",
            format!(
                "{} is a git tree, so `impact`, `temporal` and co-change history work",
                root.display()
            ),
        );
    } else {
        push(
            Level::Warn,
            "git",
            format!(
                "{} is not a git tree: `impact`, `d` and `temporal` answer nothing here",
                root.display()
            ),
        );
    }

    match agent_snippet_state(&root) {
        Some(rel) => push(
            Level::Ok,
            "agent",
            format!("{rel} carries the zincos block"),
        ),
        None => push(
            Level::Warn,
            "agent",
            "no agent instruction file carries the zincos block -- `zincos init claude` \
             (or agents/vibe/cursor/copilot) writes it"
                .to_string(),
        ),
    }

    let tools = crate::serve::mcp_tool_count();
    push(
        Level::Ok,
        "mcp",
        format!("{tools} tools behind `zincos mcp` (`tools/list`)"),
    );

    let failed = rows.iter().filter(|(l, _, _)| *l == Level::Fail).count();
    let warned = rows.iter().filter(|(l, _, _)| *l == Level::Warn).count();

    if as_json {
        let mut body = String::from("{\"checks\":[");
        for (i, (level, name, detail)) in rows.iter().enumerate() {
            if i > 0 {
                body.push(',');
            }
            body.push_str(&format!(
                "{{\"level\":\"{}\",\"check\":\"{}\",\"detail\":\"{}\"}}",
                level.tag(),
                crate::cli::json_esc(name),
                crate::cli::json_esc(detail)
            ));
        }
        body.push_str(&format!(
            "],\"failed\":{failed},\"warned\":{warned},\"ok\":{}}}",
            rows.len().saturating_sub(failed + warned)
        ));
        return (body, failed == 0);
    }

    let mut out = String::from("DOCTOR\n");
    for (level, name, detail) in &rows {
        out.push_str(&format!("[{:<4}] {name:<8} {detail}\n", level.tag()));
    }
    out.push_str(&format!(
        "verdict: {} ok, {warned} warn, {failed} fail\n",
        rows.len().saturating_sub(failed + warned)
    ));
    if failed > 0 {
        out.push_str("next: fix the [fail] lines above; the [warn] ones cost turns, not answers\n");
    } else if warned > 0 {
        out.push_str(
            "next: usable now -- `zincos m` for the repo map; the [warn] lines are what a \
             first turn pays for\n",
        );
    } else {
        out.push_str(
            "next: `zincos m` for the repo map, `zincos loc \"<task>\"` for the first question\n",
        );
    }
    (out, failed == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree with no index must fail on the missing index and name the build command,
    /// because that is the state every fresh clone is in.
    #[test]
    fn doctor_fails_on_a_missing_index_and_says_how_to_build() {
        let tmp = std::env::temp_dir().join(format!("zincos_doctor_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let idx = tmp.join("idx");

        let (report, ok) = cmd_doctor(&idx, false);
        assert!(!ok, "a missing index is not a passing doctor: {report}");
        assert!(report.contains("[fail] index"), "{report}");
        assert!(report.contains("zincos b"), "{report}");
        assert!(!report.contains("0 fail"), "{report}");
        assert!(report.contains("verdict:"), "{report}");

        let (json, ok) = cmd_doctor(&idx, true);
        assert!(!ok);
        assert!(json.starts_with("{\"checks\":["), "{json}");
        assert!(json.contains("\"failed\":1"), "{json}");

        let _ = fs::remove_dir_all(&tmp);
    }

    /// A real index in a git tree passes and points at the first command worth running.
    #[test]
    fn doctor_passes_on_a_built_index() {
        let tmp = std::env::temp_dir().join(format!("zincos_doctor_ok_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::create_dir_all(tmp.join(".git")).unwrap();
        fs::write(tmp.join("src/a.rs"), "pub fn alpha() -> u32 { 1 }\n").unwrap();
        let idx = tmp.join("idx");
        let g = crate::scan::scan_dir_with_inv(&tmp, None);
        g.save(&idx).unwrap();
        fs::write(
            format!("{}.mtimes", idx.display()),
            security::format_mtimes_header(&tmp, crate::INDEX_SCHEMA_VER),
        )
        .unwrap();

        let (report, ok) = cmd_doctor(&idx, false);
        assert!(ok, "a built index must pass: {report}");
        assert!(report.contains("[ok  ] index"), "{report}");
        assert!(report.contains("zincos m"), "{report}");

        // A schema from another version is a fail, not a warning: the answers would be
        // plausible and wrong.
        fs::write(
            format!("{}.mtimes", idx.display()),
            security::format_mtimes_header(&tmp, "v0.0.1"),
        )
        .unwrap();
        let (report, ok) = cmd_doctor(&idx, false);
        assert!(!ok, "stale schema must fail: {report}");
        assert!(report.contains("schema"), "{report}");
        assert!(report.contains("v0.0.1"), "{report}");

        let _ = fs::remove_dir_all(&tmp);
    }
}
