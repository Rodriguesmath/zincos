use super::MAX_DIFF_LINES;
use crate::tools::log_gain;
use std::process::Command;

/// `zincos d [git-diff-args...]` — ultra-compact git diff (-U1, stripped boilerplate headers).
pub fn cmd_diff(extra_args: &[String]) -> Result<String, String> {
    let mut raw_cmd = Command::new("git");
    raw_cmd.arg("diff").arg("--no-color").args(extra_args);
    let raw_out = raw_cmd.output().map_err(|e| format!("git:{e}"))?;
    let raw_str = String::from_utf8_lossy(&raw_out.stdout);

    let mut cmp_cmd = Command::new("git");
    cmp_cmd
        .arg("diff")
        .arg("-U1")
        .arg("--no-color")
        .args(extra_args);
    let cmp_out = cmp_cmd.output().map_err(|e| format!("git:{e}"))?;
    let cmp_str = String::from_utf8_lossy(&cmp_out.stdout);

    let mut out = String::new();
    let mut lines_emitted = 0usize;
    let mut skipped = 0usize;
    for line in cmp_str.lines() {
        if line.starts_with("index ")
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("old mode")
            || line.starts_with("new mode")
        {
            continue;
        }
        let cleaned = if let Some(rest) = line.strip_prefix("diff --git ") {
            // Keep only destination path (b/...)
            match rest.rsplit_once(" b/") {
                Some((_, b)) => format!("@ {b}"),
                None => format!("@ {rest}"),
            }
        } else if line.starts_with("@@ ") {
            // Keep only new-file hunk line
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 {
                format!("@@ {}", parts[2])
            } else {
                line.to_string()
            }
        } else {
            line.to_string()
        };
        if lines_emitted < MAX_DIFF_LINES {
            out.push_str(&cleaned);
            out.push('\n');
            lines_emitted += 1;
        } else {
            skipped += 1;
        }
    }
    if skipped > 0 {
        out.push_str(&format!("+{skipped}L\n"));
    }
    if out.trim().is_empty() {
        // An empty stdout is indistinguishable from a command that did nothing. It also
        // hides the case an agent hits most: new files, which `git diff` does not track.
        let untracked = Command::new("git")
            .args(["ls-files", "--others", "--exclude-standard"])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).lines().count())
            .unwrap_or(0);
        out = match untracked {
            0 => "0chg\n".to_string(),
            n => format!("0chg ({n} untracked file(s) are not in a diff; `zincos f` lists them)\n"),
        };
    }
    log_gain("d", raw_str.len(), out.len());
    Ok(out)
}
