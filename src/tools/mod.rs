#[cfg(test)]
use crate::graph::Kind;
#[cfg(test)]
use crate::scan::Lang;
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

pub(super) const MAX_EXTRACT_LINES: usize = 120;

fn gain_path() -> Option<std::path::PathBuf> {
    if env::var_os("ZINCOS_NO_GAIN").is_some() {
        return None;
    }
    let home = env::var_os("HOME")?;
    Some(Path::new(&home).join(".zincos").join("gain.tsv"))
}

pub fn log_gain(op: &str, raw_bytes: usize, out_bytes: usize) {
    if raw_bytes <= out_bytes || out_bytes == 0 {
        return;
    }
    let Some(path) = gain_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{op}\t{raw_bytes}\t{out_bytes}");
    }
}

/// Per-command savings, grouped by how trustworthy the baseline is:
/// - READ: baseline = size of the whole file(s) a plain `Read` would have loaded (m on a file, sig, x).
/// - RAW:  baseline = the unfiltered output of the same command (d = full git diff, log = raw log).
/// - EST:  g only. Baseline is an estimate of `rg -n` output (every matching line, uncapped);
///   g is case-insensitive and rg is not, so it is NOT equivalent. Reported apart, never in TOT.
/// - loc/ctx/q/sim/impact: no equivalent baseline, not measured.
///
/// `m <dir>` is no longer logged (its old baseline was the size of every scanned file).
pub fn show_gain() -> String {
    let Some(path) = gain_path() else {
        return "gain:disabled\n".to_string();
    };
    let Ok(raw) = fs::read_to_string(path) else {
        return "gain:empty\n".to_string();
    };
    let mut ops: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
    for line in raw.lines() {
        let mut parts = line.split('\t');
        let (Some(op), Some(r), Some(o)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if let (Ok(rb), Ok(ob)) = (r.parse::<u64>(), o.parse::<u64>()) {
            let e = ops.entry(op.to_string()).or_insert((0, 0, 0));
            e.0 += 1;
            e.1 += rb;
            e.2 += ob;
        }
    }
    if ops.is_empty() {
        return "gain:empty\n".to_string();
    }
    let row = |op: &str, (n, r, o): (u64, u64, u64)| {
        let p = 100.0 * (r as f64 - o as f64) / r.max(1) as f64;
        format!("  {op} n={n} {r}->{o}B -{p:.1}%\n")
    };
    let mut out = String::new();
    let mut tot = (0u64, 0u64);
    for (title, group) in [
        ("READ (vs whole-file Read; upper bound, offset/limit would cost less)", &["m", "sig", "x"][..]),
        ("RAW (vs unfiltered output of the same command)", &["d", "log"][..]),
    ] {
        let rows: Vec<_> = group.iter().filter_map(|op| ops.get(*op).map(|v| (*op, *v))).collect();
        if rows.is_empty() {
            continue;
        }
        out.push_str(&format!("{title}\n"));
        for (op, v) in rows {
            tot.0 += v.1;
            tot.1 += v.2;
            out.push_str(&row(op, v));
        }
    }
    if tot.0 > 0 {
        let pct = 100.0 * (tot.0 as f64 - tot.1 as f64) / tot.0 as f64;
        out.push_str(&format!(
            "TOT (READ+RAW) raw={}B out={}B saved={:.1}% (~{} tok)\n",
            tot.0,
            tot.1,
            pct,
            tot.0.saturating_sub(tot.1) / 4
        ));
    }
    if let Some(v) = ops.get("g") {
        out.push_str("SEARCH g: ESTIMATE ONLY, no equivalent baseline (not in TOT)\n");
        out.push_str(&row("g~", *v));
        out.push_str("  baseline = est. `rg -n` output, uncapped; dominated by a few broad patterns\n");
    }
    out.push_str("loc/ctx/q/sim/impact: not measured (no equivalent baseline)\n");
    out
}


mod brief;
mod extract;
mod loc;
mod sig;
mod spec;
#[cfg(test)]
mod tests;

pub use brief::{
    cmd_brief, cmd_brief_from_loc_opts, cmd_impact, cmd_impact_from_bytes, cmd_map,
};
#[cfg(test)]
pub use brief::cmd_brief_from_loc;
pub use extract::cmd_extract;
pub use loc::{cmd_loc, cmd_loc_mem, cmd_loc_ram, LocOpts, RamScratch};
#[cfg(test)]
pub use loc::head_probe;
pub use sig::cmd_sig_opts;
#[cfg(test)]
pub use sig::cmd_sig;
#[allow(unused_imports)]
pub(crate) use spec::{
    collect_file_symbols, compute_symbol_span, escape_target_spec, parse_selector_str,
    parse_target_spec, resolve_file_symbol, FileSymbol, ParsedTargetSpec, SymbolSpan,
    TargetSelector,
};
#[cfg(test)]
use brief::{pick_best_brief_sym, reorder_sig_by_targets};
#[cfg(test)]
use extract::{hint_filter_lines, slice_lines};
#[cfg(test)]
use loc::{extract_traceback_frames, has_test_intent};
#[cfg(test)]
use sig::compact_sig_line;

pub use crate::grep::{
    cmd_diff, cmd_find_in_repo_with_opts, cmd_grep_in_repo, resolve_search_repo_root, FindOpts,
    GrepOpts,
};

/// Enforce secret-file exclusion and (when inside a git repo) repository containment for CLI file targets (`x`, `anchor`).
pub fn validate_cli_file_path(cwd: &Path, raw_target: &Path) -> Result<(), String> {
    let fname = raw_target.file_name().and_then(|s| s.to_str()).unwrap_or("");
    if crate::grep::is_sensitive_secret_file(fname) {
        return Err(format!(
            "access to sensitive secret file is excluded: {}",
            raw_target.display()
        ));
    }
    let rel_str = raw_target.to_string_lossy().replace('\\', "/");
    if crate::grep::path_touches_git_internal(&rel_str) {
        return Err(format!(
            "access to .git internals is excluded: {}",
            raw_target.display()
        ));
    }
    if let Some(repo_root) = crate::grep::find_repo_root_ancestry(cwd) {
        let canon_root = fs::canonicalize(&repo_root).unwrap_or(repo_root);
        // Allow explicit absolute paths belonging to another git repo (e.g. `zincos x /other/repo/f.rs:sym`),
        // while enforcing strict containment for relative escapes (`../../../etc/passwd`) and non-repo system files.
        let effective_root = if raw_target.is_absolute() {
            crate::grep::find_repo_root_ancestry(raw_target)
                .map(|r| fs::canonicalize(&r).unwrap_or(r))
                .unwrap_or(canon_root)
        } else {
            canon_root
        };
        crate::grep::resolve_contained_target(&effective_root, cwd, raw_target)?;
    }
    Ok(())
}
#[cfg(test)]
pub use crate::grep::{cmd_find, cmd_find_in_repo, cmd_grep, cmd_grep_opts};

