mod delta;
mod envelope;

#[allow(unused_imports)]
pub(super) use delta::{apply_delta_brief, apply_delta_ctx, apply_delta_loc, stage_delta_entry};
#[allow(unused_imports)]
pub(super) use envelope::{
    build_scoped_inputs_and_envelope, parse_envelope_args, parse_extract_selector, EnvelopeArgs,
    ExtractChunk, ParsedExtractSelector,
};

use super::bundle::{RamIndex, RamStore};
use super::mcp_repo::{collect_output_paths, infer_repo_root, rebuild_mcp_idx};
use crate::planner::{assess_uncertainty, ConfidenceLevel};
use crate::session::{file_mtime_ns, DeltaStatus, IndexState, SessionState};
use crate::tools::{self, LocOpts};
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn ensure_ram_loaded<S: RamStore>(
    ram: &mut S,
    session: &mut SessionState,
    target_idx: &Path,
    repo_key: &str,
) -> Result<bool, String> {
    let existed = ram.active(target_idx).is_some();
    if !existed && !target_idx.exists() {
        return Ok(false);
    }
    let initial_gen = session.repo_generation(repo_key).max(1);
    match ram.get_or_load(target_idx, initial_gen) {
        Ok(r) => {
            if existed {
                if let Err(e) = r.check_reload() {
                    ram.drop_slot(target_idx);
                    session.set_index_failed(format!("reload: {e}"));
                    session.mark_resync_required(repo_key);
                    return Err(format!("Index reload failed: {e}"));
                }
            }
            sync_session_from_ram(session, r);
            Ok(true)
        }
        Err(e) => {
            session.mark_resync_required(repo_key);
            Err(e)
        }
    }
}

pub(super) fn ram_loc_with_rebuild_opts<S: RamStore>(
    ram: &mut S,
    session: &mut SessionState,
    target_idx: &Path,
    repo_key: &str,
    q: &str,
    n: usize,
    (coarse, conf, exact): (bool, bool, bool),
) -> Result<String, String> {
    let Some(r) = ram.active(target_idx) else {
        return Err("RamIndex not loaded".to_string());
    };
    let loc_opts = LocOpts {
        conf,
        exact,
        ..Default::default()
    };
    let first = r.loc_with_opts(q, n, coarse, &loc_opts);
    let cur_gen = r.generation;
    let loc_res = match first {
        Ok(ref out) if out.trim() == "0hit" || out.contains("-- low conf") => {
            let old_idx = fs::read(target_idx).unwrap_or_default();
            let old_inv = fs::read(format!("{}.inv", target_idx.display())).unwrap_or_default();
            let next_gen = cur_gen.max(session.repo_generation(repo_key)) + 1;
            if rebuild_mcp_idx(target_idx).is_ok() {
                let new_idx = fs::read(target_idx).unwrap_or_default();
                let new_inv = fs::read(format!("{}.inv", target_idx.display())).unwrap_or_default();
                if new_idx != old_idx || new_inv != old_inv {
                    match RamIndex::load_with_generation(target_idx, next_gen) {
                        Ok(fresh) => {
                            ram.replace_slot(target_idx, fresh);
                            ram.active(target_idx)
                                .unwrap()
                                .loc_with_opts(q, n, coarse, &loc_opts)
                        }
                        Err(_) => {
                            session.mark_resync_required(repo_key);
                            first
                        }
                    }
                } else {
                    if let Some(r_mut) = ram.active(target_idx) {
                        r_mut.mtime = r_mut.current_mtime();
                    }
                    first
                }
            } else {
                first
            }
        }
        Err(e) => {
            ram.drop_slot(target_idx);
            session.set_index_failed(format!("reload: {e}"));
            session.mark_resync_required(repo_key);
            return Err(e);
        }
        other => other,
    };
    if loc_res.is_err() {
        session.mark_resync_required(repo_key);
    } else if let Some(active_ram) = ram.active(target_idx) {
        sync_session_from_ram(session, active_ram);
    }
    // Decorate only after the rebuild decision above, which compares `out.trim()`.
    loc_res.map(|o| crate::tools::with_zero_hit_hint(o, q))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_prefetch<S: RamStore>(
    ram: &mut S,
    session: &mut SessionState,
    target_idx: &Path,
    repo_root: &Path,
    repo_key: &str,
    tool: &str,
    raw_out: &str,
    out: &mut String,
) -> Option<String> {
    let seeds = collect_output_paths(tool, raw_out);
    let cands = if !seeds.is_empty() {
        let seed_refs: Vec<&str> = seeds.iter().map(String::as_str).collect();
        if ensure_ram_loaded(ram, session, target_idx, repo_key).unwrap_or(false) {
            if let Some(r) = ram.active(target_idx) {
                if let Some(fg) = r.fast_loc() {
                    let hist = r.hist_str();
                    crate::predict::prefetch_candidates(
                        fg,
                        hist,
                        &seed_refs,
                        &|p| session.ledger.has_path(repo_key, p),
                        3,
                    )
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let current_gen = session.repo_generation(repo_key);
    for cand in cands.iter().take(2) {
        if session
            .comp_cache
            .get_if_fresh(repo_key, "sig", &cand.path, current_gen, repo_root)
            .is_none()
        {
            let abs = resolve_repo_path(repo_root, &cand.path);
            if let Ok(sig) = tools::cmd_sig_opts(&abs, true) {
                let mtime = file_mtime_ns(&abs);
                session.comp_cache.insert(
                    repo_key,
                    "sig",
                    cand.path.clone(),
                    sig,
                    current_gen,
                    vec![(cand.path.clone(), mtime)],
                );
            }
        }
    }

    let top_path = cands.first().map(|c| c.path.clone());
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if cands.is_empty() {
        out.push_str("[prefetch: none]\n");
    } else {
        let items: Vec<String> = cands
            .iter()
            .map(|c| format!("{} ({:.2}, {})", c.path, c.score, c.reason))
            .collect();
        out.push_str(&format!("[prefetch: {}]\n", items.join(", ")));
    }
    top_path
}

pub(super) fn append_plan_diagnostics(
    session: &mut SessionState,
    out: &mut String,
    raw_out: &str,
    query: &str,
    top_prefetch: Option<&str>,
) {
    let ledger_entries = session.ledger.summary().entries;
    let plan_info =
        crate::predict::adapt_plan(query, ledger_entries, session.low_conf_streak, top_prefetch);
    let zconf_line = raw_out
        .lines()
        .find(|l| l.trim_start().starts_with("zconf="));
    let report = assess_uncertainty(raw_out, zconf_line);
    let is_low = matches!(report.level, ConfidenceLevel::Low | ConfidenceLevel::Empty);
    session.record_confidence(is_low);
    let _diag_fields = (
        plan_info.normalized_key.len(),
        plan_info.reason.len(),
        report.gaps.len(),
    );
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!(
        "[plan={:?} next={} delta={}]\n{}\n",
        plan_info.strategy,
        plan_info.recommended_tool,
        plan_info.use_delta,
        report.format_line()
    ));
}

#[derive(Default)]
pub(super) struct DeltaStats {
    pub(super) new: usize,
    pub(super) cached: usize,
    pub(super) stale: usize,
    pub(super) saved: usize,
}

impl DeltaStats {
    fn record(&mut self, status: DeltaStatus, bytes: usize) -> bool {
        match status {
            DeltaStatus::New => {
                self.new += 1;
                true
            }
            DeltaStatus::StaleIndexGen | DeltaStatus::StaleFileMtime => {
                self.stale += 1;
                true
            }
            DeltaStatus::Cached => {
                self.cached += 1;
                self.saved = self.saved.saturating_add(bytes);
                false
            }
        }
    }

    pub(super) fn footer(&self, gen: u64) -> String {
        format!(
            "[delta: {} new, {} cached, {} stale | gen={gen} | saved={}B]",
            self.new, self.cached, self.stale, self.saved
        )
    }
}

pub(super) fn repo_key_str(repo_root: &Path) -> String {
    if repo_root.as_os_str().is_empty() {
        ".".to_string()
    } else {
        repo_root.to_string_lossy().into_owned()
    }
}

pub(super) fn resolve_repo_path(repo_root: &Path, path: &str) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() || (p.is_file() && repo_root.as_os_str().is_empty()) {
        p.to_path_buf()
    } else {
        let joined = repo_root.join(p);
        if joined.exists() || !p.exists() {
            joined
        } else {
            p.to_path_buf()
        }
    }
}

pub(super) fn sync_session_from_ram(session: &mut SessionState, ram: &RamIndex) {
    let repo_root = infer_repo_root(&ram.idx_path).unwrap_or_else(|| PathBuf::from("."));
    let repo_key = repo_key_str(&repo_root);
    let next_gen = session.repo_generation(&repo_key).max(ram.generation);
    session.invalidate_if_identity_changed(&repo_key, next_gen, ram.fingerprint);
    session.set_repo_identity(&repo_key, next_gen, ram.fingerprint);
    session.generation = next_gen;
    session.set_index_ready(&ram.idx_path);
}

pub(super) fn snapshot_idx_bytes(idx_path: &Path) -> Option<(Vec<u8>, Vec<u8>)> {
    let idx_b = fs::read(idx_path).ok()?;
    let inv_b = fs::read(format!("{}.inv", idx_path.display())).unwrap_or_default();
    Some((idx_b, inv_b))
}

pub(super) fn sync_session_after_cmd<S: RamStore>(
    ram: &mut S,
    session: &mut SessionState,
    idx_path: &Path,
    mtime_before: Option<u128>,
    bytes_before: Option<(Vec<u8>, Vec<u8>)>,
) -> Result<(), String> {
    if let Some(r) = ram.active(idx_path) {
        if let (Some(prev), Some(curr)) = (&bytes_before, snapshot_idx_bytes(idx_path)) {
            if *prev == curr {
                r.mtime = r.current_mtime();
                sync_session_from_ram(session, r);
                return Ok(());
            }
        }
        if let Err(e) = r.check_reload() {
            let repo_root = infer_repo_root(idx_path).unwrap_or_else(|| PathBuf::from("."));
            let repo_key = repo_key_str(&repo_root);
            ram.drop_slot(idx_path);
            session.set_index_failed(format!("reload: {e}"));
            session.mark_resync_required(&repo_key);
            return Err(format!("Index reload failed: {e}"));
        }
        sync_session_from_ram(session, r);
        return Ok(());
    }
    if !idx_path.exists() {
        return Ok(());
    }
    let mtime_after = file_mtime_ns(idx_path);
    let same_ready = matches!(
        &session.index_state,
        IndexState::Ready { idx_path: prev, .. } if prev == idx_path
    );
    let content_changed = match (&bytes_before, snapshot_idx_bytes(idx_path)) {
        (Some(prev), Some(curr)) => *prev != curr,
        _ => mtime_after != mtime_before,
    };
    let repo_root = infer_repo_root(idx_path).unwrap_or_else(|| PathBuf::from("."));
    let repo_key = repo_key_str(&repo_root);
    let cur_gen = session.repo_generation(&repo_key);
    if !same_ready || content_changed || cur_gen == 0 {
        let next_gen = cur_gen + 1;
        session.set_repo_generation(&repo_key, next_gen);
        session.generation = next_gen;
    } else {
        session.generation = cur_gen;
    }
    session.set_index_ready(idx_path);
    Ok(())
}
