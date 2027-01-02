#![allow(dead_code)]

//! Predictive code intelligence: context prefetch, counterfactual graph simulation,
//! temporal structural profiling, and adaptive retrieval planning.

use crate::graph::{FxHashMap, FxHashSet, Graph, Kind, OwnedFastLoc};
use std::cmp::Ordering;

pub(super) const MAX_BFS_VISITED: usize = 256;

/// Candidate file suggested prior to or alongside retrieval.
#[derive(Debug, Clone)]
pub struct PrefetchCandidate {
    pub path: String,
    pub score: f32,
    pub reason: &'static str,
}

/// Risk tier estimated by reverse-dependency counterfactual simulation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RiskLevel {
    Low,
    Medium,
    High,
    Critical,
}

impl RiskLevel {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            RiskLevel::Low => "Low",
            RiskLevel::Medium => "Medium",
            RiskLevel::High => "High",
            RiskLevel::Critical => "Critical",
        }
    }
}

/// Blast-radius report produced by simulating a change to a target file or symbol.
#[derive(Debug, Clone)]
pub struct CounterfactualReport {
    pub target: String,
    pub matched_files: usize,
    pub direct_callers: Vec<String>,
    pub transitive_callers: Vec<String>,
    pub tests: Vec<String>,
    pub cochange_peers: Vec<(String, f32)>,
    pub indirect_module_callers: Vec<String>,
    pub risk: RiskLevel,
    pub has_sem_lang_target: bool,
}

/// Historical and co-change structural profile for a repository file.
#[derive(Debug, Clone)]
pub struct TemporalProfile {
    pub path: String,
    pub cochange_peers: Vec<(String, f32)>,
    pub hist_tokens: Vec<String>,
    pub recent_commits: Vec<String>,
}

pub(super) fn normalize_rel(p: &str) -> &str {
    p.trim().trim_start_matches("./")
}

pub(super) fn path_matches_suffix(candidate: &str, query: &str) -> bool {
    let c = normalize_rel(candidate);
    let q = normalize_rel(query);
    if q.is_empty() {
        return false;
    }
    c == q || (c.len() > q.len() && c.ends_with(q) && c.as_bytes()[c.len() - q.len() - 1] == b'/')
}

pub(super) fn is_test_path(path: &str) -> bool {
    let low = path.to_ascii_lowercase();
    low.contains("test") || low.contains(".spec.")
}

/// True when `path` is referenced by the `.hist` index (co-change or message lines).
/// Renamed and deleted files still appear there, so callers can distinguish a real
/// empty profile from a path that was never part of the repository.
pub fn path_seen_in_history(hist: Option<&str>, path: &str) -> bool {
    let Some(h) = hist else { return false };
    h.lines().any(|line| {
        let mut cols = line.split('\t');
        match cols.next() {
            Some("CO") => {
                let a = cols.next().is_some_and(|c| path_matches_suffix(c, path));
                let b = cols.next().is_some_and(|c| path_matches_suffix(c, path));
                a || b
            }
            Some("MSG") => cols.next().is_some_and(|c| path_matches_suffix(c, path)),
            _ => false,
        }
    })
}

fn sort_scored_desc(items: &mut [(String, f32)]) {
    items.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
}

/// Parses `CO\t<a>\t<b>\t<w>` lines from `.hist` and returns matching co-change peers
/// for `seed_paths`, aggregated and sorted by weight descending.
pub fn parse_hist_cochanges(hist: &str, seed_paths: &[&str]) -> Vec<(String, f32)> {
    if hist.is_empty() || seed_paths.is_empty() {
        return Vec::new();
    }
    let mut agg: FxHashMap<String, f32> = FxHashMap::default();
    for line in hist.lines() {
        let Some(rest) = line.strip_prefix("CO\t") else {
            continue;
        };
        let mut parts = rest.split('\t');
        let (Some(a), Some(b), Some(ws)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let Ok(w) = ws.parse::<f32>() else {
            continue;
        };
        if !w.is_finite() || w <= 0.0 {
            continue;
        }
        let a_seed = seed_paths.iter().any(|s| path_matches_suffix(a, s));
        let b_seed = seed_paths.iter().any(|s| path_matches_suffix(b, s));
        if a_seed && !b_seed {
            *agg.entry(b.to_string()).or_insert(0.0) += w;
        } else if b_seed && !a_seed {
            *agg.entry(a.to_string()).or_insert(0.0) += w;
        }
    }
    let mut out: Vec<(String, f32)> = agg.into_iter().collect();
    sort_scored_desc(&mut out);
    out
}

fn resolve_seed_pids(fg: &OwnedFastLoc, seed_paths: &[&str]) -> FxHashSet<usize> {
    let mut pids = FxHashSet::default();
    for &seed in seed_paths {
        let norm = normalize_rel(seed);
        if norm.is_empty() {
            continue;
        }
        if let Some(&pid) = fg.pid_of.get(seed) {
            pids.insert(pid);
        } else if let Some(&pid) = fg.pid_of.get(norm) {
            pids.insert(pid);
        } else {
            for (pid, p) in fg.paths.iter().enumerate() {
                if path_matches_suffix(p, norm) {
                    pids.insert(pid);
                }
            }
        }
    }
    pids
}

/// Suggests prefetch candidates from direct graph callers/callees and `.hist` co-changes.
pub fn prefetch_candidates(
    fg: &OwnedFastLoc,
    hist: Option<&str>,
    seed_paths: &[&str],
    already_seen: &dyn Fn(&str) -> bool,
    limit: usize,
) -> Vec<PrefetchCandidate> {
    if limit == 0 || seed_paths.is_empty() {
        return Vec::new();
    }

    let heading_kind = Kind::Heading.as_char() as u8;
    let seed_pids = resolve_seed_pids(fg, seed_paths);

    #[derive(Default)]
    struct Acc {
        score: f32,
        has_in: bool,
        has_out: bool,
        has_hist: bool,
    }

    let mut acc: FxHashMap<String, Acc> = FxHashMap::default();
    let is_excluded = |path: &str, pid_opt: Option<usize>| -> bool {
        if let Some(pid) = pid_opt {
            if seed_pids.contains(&pid) {
                return true;
            }
        }
        seed_paths.iter().any(|s| path_matches_suffix(path, s))
            || already_seen(path)
            || Graph::is_noise_path(path)
    };

    if !seed_pids.is_empty() {
        let n = fg.n_nodes();
        for u in 0..n {
            if fg.kinds[u] == heading_kind {
                continue;
            }
            let upid = fg.path_ids[u] as usize;
            if !seed_pids.contains(&upid) {
                continue;
            }

            let in_s = fg.in_off[u] as usize;
            let in_e = fg.in_off[u + 1] as usize;
            for &dst in &fg.in_dst[in_s..in_e] {
                let v = dst as usize;
                if v >= n || fg.kinds[v] == heading_kind {
                    continue;
                }
                let vpid = fg.path_ids[v] as usize;
                let Some(path) = fg.paths.get(vpid) else {
                    continue;
                };
                if is_excluded(path, Some(vpid)) {
                    continue;
                }
                let e = acc.entry(path.clone()).or_default();
                e.score += 1.0;
                e.has_in = true;
            }

            let out_s = fg.out_off[u] as usize;
            let out_e = fg.out_off[u + 1] as usize;
            for &dst in &fg.out_dst[out_s..out_e] {
                let v = dst as usize;
                if v >= n || fg.kinds[v] == heading_kind {
                    continue;
                }
                let vpid = fg.path_ids[v] as usize;
                let Some(path) = fg.paths.get(vpid) else {
                    continue;
                };
                if is_excluded(path, Some(vpid)) {
                    continue;
                }
                let e = acc.entry(path.clone()).or_default();
                e.score += 0.9;
                e.has_out = true;
            }
        }
    }

    if let Some(h) = hist {
        for (peer, w) in parse_hist_cochanges(h, seed_paths) {
            let pid_opt = fg.pid_of.get(&peer).copied();
            if is_excluded(&peer, pid_opt) {
                continue;
            }
            let e = acc.entry(peer).or_default();
            e.score += w;
            e.has_hist = true;
        }
    }

    let mut out: Vec<PrefetchCandidate> = acc
        .into_iter()
        .map(|(path, a)| {
            let reason = match (a.has_in, a.has_out, a.has_hist) {
                (true, _, true) | (_, true, true) => "graph+hist",
                (true, true, false) => "graph_neighbor",
                (true, false, false) => "graph_caller",
                (false, true, false) => "graph_callee",
                (false, false, true) => "hist_cochange",
                (false, false, false) => "graph_neighbor",
            };
            PrefetchCandidate {
                path,
                score: a.score,
                reason,
            }
        })
        .collect();

    out.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.path.cmp(&b.path))
    });
    out.truncate(limit);
    out
}


mod cf;
mod temporal;
#[cfg(test)]
mod tests;

pub(crate) use cf::has_inline_rust_tests;
#[cfg(test)]
pub use cf::simulate_counterfactual;
pub use cf::simulate_counterfactual_in_repo;
pub use temporal::{adapt_plan, temporal_profile};
#[cfg(test)]
use crate::planner::QueryStrategy;
#[cfg(test)]
use std::process::Command;
