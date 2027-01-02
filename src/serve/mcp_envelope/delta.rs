use super::{repo_key_str, resolve_repo_path, DeltaStats};
use crate::planner::normalized_cache_key;
use crate::session::{
    file_content_revision, file_mtime_ns, fnv1a64_bytes, PendingEvidence, SessionState,
};
use std::path::Path;

#[allow(clippy::too_many_arguments)]
pub(crate) fn stage_delta_entry(
    session: &SessionState,
    stats: &mut DeltaStats,
    repo_root: &Path,
    path: &str,
    symbol: Option<&str>,
    line_range: Option<(usize, usize)>,
    bytes: usize,
    fallback_content: &[u8],
) -> (bool, PendingEvidence) {
    let abs = resolve_repo_path(repo_root, path);
    let mtime = file_mtime_ns(&abs);
    let content_rev =
        file_content_revision(&abs).unwrap_or_else(|| fnv1a64_bytes(&[fallback_content]));
    let repo_key = repo_key_str(repo_root);
    let gen = session.repo_generation(&repo_key);
    let (status, item) = session.ledger.inspect_delta(
        &repo_key,
        path,
        symbol,
        line_range,
        mtime,
        content_rev,
        gen,
        bytes,
    );
    (stats.record(status, bytes), item)
}

pub(crate) fn filter_loc_lines<'a>(
    session: &SessionState,
    stats: &mut DeltaStats,
    pending: &mut Vec<PendingEvidence>,
    repo_root: &Path,
    symbol_tag: Option<&str>,
    lines: impl Iterator<Item = &'a str>,
    kept: &mut Vec<&'a str>,
) {
    let mut low_conf_lines: Vec<&'a str> = Vec::new();
    let mut file_kept = 0usize;
    let cached_before = stats.cached;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "0hit" || trimmed.starts_with("zconf=") {
            kept.push(line);
            continue;
        }
        if trimmed.starts_with("-- ") {
            low_conf_lines.push(line);
            continue;
        }
        let path = trimmed
            .split_once(" -> ")
            .map(|(p, _)| p.trim())
            .unwrap_or(trimmed);
        let bytes = line.len() + 1;
        let (emit, item) = stage_delta_entry(
            session,
            stats,
            repo_root,
            path,
            symbol_tag,
            None,
            bytes,
            line.as_bytes(),
        );
        pending.push(item);
        if emit {
            kept.push(line);
            file_kept += 1;
        }
    }
    if file_kept > 0 || stats.cached == cached_before {
        kept.extend(low_conf_lines);
    }
}

pub(crate) fn apply_delta_loc(
    session: &mut SessionState,
    repo_root: &Path,
    query: &str,
    out: &str,
) -> String {
    let mut stats = DeltaStats::default();
    let mut pending = Vec::new();
    let mut kept = Vec::new();
    let loc_scope = format!("loc:{}", normalized_cache_key(query));
    filter_loc_lines(
        session,
        &mut stats,
        &mut pending,
        repo_root,
        Some(&loc_scope),
        out.lines(),
        &mut kept,
    );
    let mut res = if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    };
    res.push_str(&stats.footer(session.generation));
    res.push('\n');
    session.ledger.commit_delivered(pending);
    res
}

pub(crate) fn apply_delta_ctx(
    session: &mut SessionState,
    repo_root: &Path,
    _repo_key: &str,
    out: &str,
) -> String {
    let mut stats = DeltaStats::default();
    let mut pending = Vec::new();
    let mut res = String::new();
    let lines: Vec<&str> = out.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        if let Some(path) = line.strip_prefix("@ ") {
            let path = path.trim();
            let start = i;
            i += 1;
            while i < lines.len() && lines[i].starts_with("  ") {
                i += 1;
            }
            let block = lines[start..i].join("\n");
            let bytes = block.len() + 1;
            let (emit, item) = stage_delta_entry(
                session,
                &mut stats,
                repo_root,
                path,
                Some("__ctx__"),
                None,
                bytes,
                block.as_bytes(),
            );
            pending.push(item);
            if emit {
                res.push_str(&block);
                res.push('\n');
            }
        } else {
            res.push_str(line);
            res.push('\n');
            i += 1;
        }
    }
    res.push_str(&stats.footer(session.generation));
    res.push('\n');
    session.ledger.commit_delivered(pending);
    res
}

pub(crate) fn apply_delta_brief(
    session: &mut SessionState,
    repo_root: &Path,
    _repo_key: &str,
    out: &str,
) -> String {
    let mut stats = DeltaStats::default();
    let mut pending = Vec::new();
    let mut res = String::new();
    let lines: Vec<&str> = out.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        if line == "LOC:" {
            i += 1;
            let start = i;
            while i < lines.len()
                && !lines[i].starts_with("SLICE (")
                && !lines[i].starts_with("SIG (")
            {
                i += 1;
            }
            let mut kept = Vec::new();
            filter_loc_lines(
                session,
                &mut stats,
                &mut pending,
                repo_root,
                Some("__brief_loc__"),
                lines[start..i].iter().copied(),
                &mut kept,
            );
            if !kept.is_empty() {
                res.push_str("LOC:\n");
                res.push_str(&kept.join("\n"));
                res.push('\n');
            }
        } else if let Some(inner) = line
            .strip_prefix("SLICE (")
            .and_then(|s| s.strip_suffix("):"))
        {
            let (file_s, range) = match inner.rsplit_once(':') {
                Some((f, ln_s)) => (
                    f.trim(),
                    ln_s.trim().parse::<usize>().ok().map(|ln| (ln, ln)),
                ),
                None => (inner.trim(), None),
            };
            let start = i;
            i += 1;
            while i < lines.len() && !lines[i].starts_with("SIG (") {
                i += 1;
            }
            let mut end = i;
            while end > start + 1 && lines[end - 1].is_empty() {
                end -= 1;
            }
            let section = lines[start..end].join("\n");
            let bytes = section.len() + 1;
            let (emit, item) = stage_delta_entry(
                session,
                &mut stats,
                repo_root,
                file_s,
                Some("__brief_slice__"),
                range,
                bytes,
                section.as_bytes(),
            );
            pending.push(item);
            if emit {
                if !res.is_empty() {
                    res.push('\n');
                }
                res.push_str(&section);
                res.push('\n');
            }
        } else if let Some(file_s) = line
            .strip_prefix("SIG (")
            .and_then(|s| s.strip_suffix("):"))
        {
            let start = i;
            i = lines.len();
            let mut end = i;
            while end > start + 1 && lines[end - 1].is_empty() {
                end -= 1;
            }
            let section = lines[start..end].join("\n");
            let bytes = section.len() + 1;
            let (emit, item) = stage_delta_entry(
                session,
                &mut stats,
                repo_root,
                file_s.trim(),
                Some("__brief_sig__"),
                None,
                bytes,
                section.as_bytes(),
            );
            pending.push(item);
            if emit {
                if !res.is_empty() {
                    res.push('\n');
                }
                res.push_str(&section);
                res.push('\n');
            }
        } else {
            res.push_str(line);
            res.push('\n');
            i += 1;
        }
    }
    res.push_str(&stats.footer(session.generation));
    res.push('\n');
    session.ledger.commit_delivered(pending);
    res
}
