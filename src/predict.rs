#![allow(dead_code)]

//! Predictive code intelligence: context prefetch, counterfactual graph simulation,
//! temporal structural profiling, and adaptive retrieval planning.

use crate::graph::{FxHashMap, FxHashSet, Graph, Kind, OwnedFastLoc};
use crate::planner::{plan_retrieval, QueryStrategy, RetrievalPlan};
use std::cmp::Ordering;
use std::collections::VecDeque;
use std::path::Path;
use std::process::Command;

const MAX_BFS_VISITED: usize = 256;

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
    fn as_str(self) -> &'static str {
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
    pub risk: RiskLevel,
}

/// Historical and co-change structural profile for a repository file.
#[derive(Debug, Clone)]
pub struct TemporalProfile {
    pub path: String,
    pub cochange_peers: Vec<(String, f32)>,
    pub hist_tokens: Vec<String>,
    pub recent_commits: Vec<String>,
}

fn normalize_rel(p: &str) -> &str {
    p.trim().trim_start_matches("./")
}

fn path_matches_suffix(candidate: &str, query: &str) -> bool {
    let c = normalize_rel(candidate);
    let q = normalize_rel(query);
    if q.is_empty() {
        return false;
    }
    c == q || (c.len() > q.len() && c.ends_with(q) && c.as_bytes()[c.len() - q.len() - 1] == b'/')
}

fn is_test_path(path: &str) -> bool {
    let low = path.to_ascii_lowercase();
    low.contains("test") || low.contains(".spec.")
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

fn match_target_nodes(fg: &OwnedFastLoc, target: &str) -> (Vec<usize>, FxHashSet<usize>) {
    let t = normalize_rel(target);
    if t.is_empty() || fg.n_nodes() == 0 {
        return (Vec::new(), FxHashSet::default());
    }

    let heading_kind = Kind::Heading.as_char() as u8;
    let mut matched_pids = FxHashSet::default();

    // 1. Exact path match
    if let Some(&pid) = fg.pid_of.get(target) {
        matched_pids.insert(pid);
    } else if let Some(&pid) = fg.pid_of.get(t) {
        matched_pids.insert(pid);
    }

    // 2. Suffix path match
    if matched_pids.is_empty() {
        for (pid, p) in fg.paths.iter().enumerate() {
            if path_matches_suffix(p, t) {
                matched_pids.insert(pid);
            }
        }
    }

    // 3. Substring path match
    if matched_pids.is_empty() {
        for (pid, p) in fg.paths.iter().enumerate() {
            if p.contains(t) {
                matched_pids.insert(pid);
            }
        }
    }

    if !matched_pids.is_empty() {
        let mut nodes = Vec::new();
        for u in 0..fg.n_nodes() {
            if fg.kinds[u] != heading_kind && matched_pids.contains(&(fg.path_ids[u] as usize)) {
                nodes.push(u);
            }
        }
        return (nodes, matched_pids);
    }

    // 4. Symbol name match (supports qualified `Type::method` / `mod::Type::method`, exact then substring)
    let (qual_opt, sym_query) = if let Some((q, s)) = t.rsplit_once("::") {
        let q_last = q.rsplit("::").next().unwrap_or(q).trim();
        (if q_last.is_empty() { None } else { Some(q_last) }, s.trim())
    } else {
        (None, t)
    };
    let target_bytes = sym_query.as_bytes();
    let mut exact_nodes = Vec::new();
    let mut sub_nodes = Vec::new();
    for u in 0..fg.n_nodes() {
        if fg.kinds[u] == heading_kind {
            continue;
        }
        let name = &fg.names[u];
        if name == target_bytes {
            exact_nodes.push(u);
        } else if let Ok(ns) = std::str::from_utf8(name) {
            if !sym_query.is_empty() && ns.contains(sym_query) {
                sub_nodes.push(u);
            }
        }
    }

    let mut nodes = if !exact_nodes.is_empty() {
        exact_nodes
    } else {
        sub_nodes
    };
    if let Some(qual) = qual_opt {
        if nodes.len() > 1 {
            let qual_bytes = qual.as_bytes();
            let qual_pids: FxHashSet<usize> = (0..fg.n_nodes())
                .filter(|&u| fg.kinds[u] != heading_kind && fg.names[u] == qual_bytes)
                .map(|u| fg.path_ids[u] as usize)
                .collect();
            let narrowed: Vec<usize> = nodes
                .iter()
                .copied()
                .filter(|&u| qual_pids.contains(&(fg.path_ids[u] as usize)))
                .collect();
            if !narrowed.is_empty() {
                nodes = narrowed;
            }
        }
    }
    let mut pids = FxHashSet::default();
    for &u in &nodes {
        pids.insert(fg.path_ids[u] as usize);
    }
    (nodes, pids)
}

/// Simulates reverse-dependency impact for a file or symbol up to `max_depth.clamp(1, 4)`.
pub fn simulate_counterfactual(
    fg: &OwnedFastLoc,
    hist: Option<&str>,
    target: &str,
    max_depth: usize,
) -> CounterfactualReport {
    let depth_cap = max_depth.clamp(1, 4);
    let (seed_nodes, seed_pids) = match_target_nodes(fg, target);
    let matched_files = seed_pids.len();

    let n = fg.n_nodes();
    let heading_kind = Kind::Heading.as_char() as u8;
    let mut visited = vec![false; n];
    let mut queue: VecDeque<(usize, usize)> = VecDeque::new();
    let mut visited_count = 0usize;

    for u in seed_nodes {
        if u < n && !visited[u] && visited_count < MAX_BFS_VISITED {
            visited[u] = true;
            visited_count += 1;
            queue.push_back((u, 0));
        }
    }

    let mut direct_set: FxHashSet<String> = FxHashSet::default();
    let mut trans_set: FxHashSet<String> = FxHashSet::default();
    let mut test_set: FxHashSet<String> = FxHashSet::default();

    while let Some((u, d)) = queue.pop_front() {
        if d >= depth_cap {
            continue;
        }
        let next_d = d + 1;
        let in_s = fg.in_off[u] as usize;
        let in_e = fg.in_off[u + 1] as usize;
        for &caller in &fg.in_dst[in_s..in_e] {
            let v = caller as usize;
            if v >= n || visited[v] || fg.kinds[v] == heading_kind {
                continue;
            }
            if visited_count >= MAX_BFS_VISITED {
                break;
            }
            visited[v] = true;
            visited_count += 1;

            let vpid = fg.path_ids[v] as usize;
            if !seed_pids.contains(&vpid) {
                if let Some(path) = fg.paths.get(vpid) {
                    if is_test_path(path) {
                        test_set.insert(path.clone());
                    } else if next_d == 1 {
                        direct_set.insert(path.clone());
                    } else {
                        trans_set.insert(path.clone());
                    }
                }
            }

            if next_d < depth_cap {
                queue.push_back((v, next_d));
            }
        }
        if visited_count >= MAX_BFS_VISITED {
            break;
        }
    }

    for d in &direct_set {
        trans_set.remove(d);
    }

    let mut direct_callers: Vec<String> = direct_set.into_iter().collect();
    let mut transitive_callers: Vec<String> = trans_set.into_iter().collect();
    let mut tests: Vec<String> = test_set.into_iter().collect();
    direct_callers.sort();
    transitive_callers.sort();
    tests.sort();

    let cochange_peers = if let Some(h) = hist {
        let seed_paths: Vec<&str> = seed_pids
            .iter()
            .filter_map(|&pid| fg.paths.get(pid).map(String::as_str))
            .collect();
        parse_hist_cochanges(h, &seed_paths)
    } else {
        Vec::new()
    };

    let direct = direct_callers.len();
    let transitive = transitive_callers.len();
    let risk = if direct >= 8 || transitive >= 15 {
        RiskLevel::Critical
    } else if direct >= 4 || (direct >= 2 && tests.is_empty()) {
        RiskLevel::High
    } else if direct >= 1 || !cochange_peers.is_empty() {
        RiskLevel::Medium
    } else {
        RiskLevel::Low
    };

    CounterfactualReport {
        target: target.to_string(),
        matched_files,
        direct_callers,
        transitive_callers,
        tests,
        cochange_peers,
        risk,
    }
}

impl CounterfactualReport {
    /// Formats a compact, deterministic multi-line summary of the counterfactual blast radius.
    pub fn format_report(&self) -> String {
        let join_or_none = |items: &[String]| -> String {
            if items.is_empty() {
                "none".to_string()
            } else {
                items.join(", ")
            }
        };

        let co_str = if self.cochange_peers.is_empty() {
            "none".to_string()
        } else {
            self.cochange_peers
                .iter()
                .map(|(p, w)| format!("{p}:{w:.2}"))
                .collect::<Vec<_>>()
                .join(", ")
        };

        let mut blind_spots = Vec::new();
        if self.matched_files == 0 {
            blind_spots.push("target_not_in_graph".to_string());
        } else if (!self.direct_callers.is_empty() || !self.transitive_callers.is_empty())
            && self.tests.is_empty()
        {
            blind_spots.push("no_covering_tests".to_string());
        }
        for (peer, _) in &self.cochange_peers {
            if !self.direct_callers.contains(peer)
                && !self.transitive_callers.contains(peer)
                && !self.tests.contains(peer)
            {
                blind_spots.push(format!("unlinked_cochange:{peer}"));
            }
        }
        let blind_str = if blind_spots.is_empty() {
            "none".to_string()
        } else {
            blind_spots.join(", ")
        };

        format!(
            "CF_TARGET: {} (matched_files={})\nRISK: {}\nDIRECT ({}): {}\nTRANSITIVE ({}): {}\nTESTS ({}): {}\nCOCHANGE ({}): {}\nBLIND_SPOTS: {}",
            self.target,
            self.matched_files,
            self.risk.as_str(),
            self.direct_callers.len(),
            join_or_none(&self.direct_callers),
            self.transitive_callers.len(),
            join_or_none(&self.transitive_callers),
            self.tests.len(),
            join_or_none(&self.tests),
            self.cochange_peers.len(),
            co_str,
            blind_str
        )
    }
}

/// Builds a temporal structural profile combining `.hist` co-changes/tokens and bounded `git log`.
pub fn temporal_profile(
    repo_root: &Path,
    hist: Option<&str>,
    path: &str,
    commit_limit: usize,
) -> TemporalProfile {
    let mut cochange_peers = Vec::new();
    let mut hist_tokens = Vec::new();
    let mut seen_toks = FxHashSet::default();

    if let Some(h) = hist {
        cochange_peers = parse_hist_cochanges(h, &[path]);
        for line in h.lines() {
            let Some(rest) = line.strip_prefix("MSG\t") else {
                continue;
            };
            let mut parts = rest.split('\t');
            let (Some(file), Some(toks_s)) = (parts.next(), parts.next()) else {
                continue;
            };
            if path_matches_suffix(file, path) {
                for tok in toks_s.split_whitespace() {
                    if seen_toks.insert(tok.to_string()) {
                        hist_tokens.push(tok.to_string());
                    }
                }
            }
        }
    }

    let mut recent_commits = Vec::new();
    let clean_path = normalize_rel(path);
    if !clean_path.is_empty() && repo_root.join(".git").exists() {
        let limit_s = commit_limit.clamp(1, 20).to_string();
        if let Ok(out) = Command::new("git")
            .arg("-C")
            .arg(repo_root)
            .args(["log", "-n", &limit_s, "--oneline", "--follow", "--", clean_path])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                recent_commits = text
                    .lines()
                    .map(str::trim_end)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect();
            }
        }
    }

    TemporalProfile {
        path: path.to_string(),
        cochange_peers,
        hist_tokens,
        recent_commits,
    }
}

impl TemporalProfile {
    /// Formats a compact, deterministic multi-line summary of the temporal profile.
    pub fn format_profile(&self) -> String {
        let co_str = if self.cochange_peers.is_empty() {
            "none".to_string()
        } else {
            self.cochange_peers
                .iter()
                .map(|(p, w)| format!("{p}:{w:.2}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let tok_str = if self.hist_tokens.is_empty() {
            "none".to_string()
        } else {
            self.hist_tokens.join(" ")
        };
        let commit_str = if self.recent_commits.is_empty() {
            "none".to_string()
        } else {
            self.recent_commits.join(" | ")
        };

        format!(
            "TEMPORAL: {}\nCOCHANGE ({}): {}\nHIST_TOKENS ({}): {}\nRECENT_COMMITS ({}): {}",
            self.path,
            self.cochange_peers.len(),
            co_str,
            self.hist_tokens.len(),
            tok_str,
            self.recent_commits.len(),
            commit_str
        )
    }
}

/// Adapts a retrieval plan based on consecutive low-confidence streaks and prefetch hints.
pub fn adapt_plan(
    query: &str,
    ledger_entries: usize,
    low_conf_streak: u32,
    top_prefetch: Option<&str>,
) -> RetrievalPlan {
    let mut plan = plan_retrieval(query, ledger_entries, low_conf_streak > 0);
    if low_conf_streak >= 2 {
        plan.strategy = QueryStrategy::FallbackGrep;
        plan.recommended_tool = "zincos_grep";
        plan.use_delta = false;
        plan.reason = "adaptive: repeated low_conf -> fallback grep";
        return plan;
    }
    if top_prefetch.is_some()
        && plan.strategy == QueryStrategy::BroadConceptual
        && ledger_entries > 0
    {
        plan.use_delta = true;
        plan.reason = "adaptive: broad query with ledger + prefetch hint";
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{Graph, Kind, Op};
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(prefix: &str) -> std::path::PathBuf {
        let id = TEST_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
        let dir = std::env::temp_dir().join(format!("zincos_{prefix}_{}_{}", std::process::id(), id));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn build_fast_loc(build: impl FnOnce(&mut Graph)) -> OwnedFastLoc {
        let mut g = Graph::default();
        build(&mut g);
        let dir = temp_dir("predict_fg");
        let idx = dir.join("idx");
        g.save(&idx).unwrap();
        let bytes = fs::read(&idx).unwrap();
        let _ = fs::remove_dir_all(&dir);
        OwnedFastLoc::from_bytes(&bytes).expect("OwnedFastLoc roundtrip")
    }

    #[test]
    fn parse_hist_cochanges_aggregates_and_sorts() {
        let hist = "\
CO\tsrc/a.rs\tsrc/b.rs\t1.200
CO\tsrc/c.rs\tsrc/a.rs\t0.800
CO\tsrc/d.rs\tsrc/b.rs\t2.500
CO\tsrc/a.rs\tsrc/d.rs\t0.500
MSG\tsrc/a.rs\tauth token
BAD\tline
CO\tsrc/a.rs\tsrc/x.rs\tnot_a_float
";
        let res = parse_hist_cochanges(hist, &["src/a.rs", "src/d.rs"]);
        // b: 1.2 + 2.5 = 3.7, c: 0.8; a and d excluded because both are seeds
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].0, "src/b.rs");
        assert!((res[0].1 - 3.7).abs() < 1e-4);
        assert_eq!(res[1].0, "src/c.rs");
        assert!((res[1].1 - 0.8).abs() < 1e-4);
    }

    #[test]
    fn prefetch_candidates_combines_graph_and_hist_with_filters() {
        let fg = build_fast_loc(|g| {
            let core = g.add_node(Kind::Fn, "core".into(), "src/core.rs".into(), 1);
            let caller = g.add_node(Kind::Fn, "api".into(), "src/api.rs".into(), 1);
            let callee = g.add_node(Kind::Fn, "store".into(), "src/store.rs".into(), 1);
            let seen = g.add_node(Kind::Fn, "seen".into(), "src/seen.rs".into(), 1);
            let test_n = g.add_node(Kind::Fn, "t".into(), "tests/core_test.rs".into(), 1);

            g.add_edge(caller, Op::Call, core);
            g.add_edge(core, Op::Call, callee);
            g.add_edge(seen, Op::Call, core);
            g.add_edge(test_n, Op::Call, core);
        });

        let hist = "CO\tsrc/core.rs\tsrc/api.rs\t1.500\nCO\tsrc/core.rs\tsrc/config.rs\t0.750\n";
        let cands = prefetch_candidates(
            &fg,
            Some(hist),
            &["src/core.rs"],
            &|p| p == "src/seen.rs",
            10,
        );

        let paths: Vec<&str> = cands.iter().map(|c| c.path.as_str()).collect();
        assert!(!paths.contains(&"src/core.rs"));
        assert!(!paths.contains(&"src/seen.rs"));
        assert!(!paths.contains(&"tests/core_test.rs"));
        assert_eq!(cands[0].path, "src/api.rs");
        assert_eq!(cands[0].reason, "graph+hist");
        assert!(paths.contains(&"src/store.rs"));
        assert!(paths.contains(&"src/config.rs"));

        let limited = prefetch_candidates(&fg, Some(hist), &["src/core.rs"], &|_| false, 1);
        assert_eq!(limited.len(), 1);
    }

    #[test]
    fn counterfactual_simulation_depths_risk_and_format() {
        let fg = build_fast_loc(|g| {
            let target = g.add_node(Kind::Fn, "target_fn".into(), "src/target.rs".into(), 1);
            let d1 = g.add_node(Kind::Fn, "d1".into(), "src/d1.rs".into(), 1);
            let d2 = g.add_node(Kind::Fn, "d2".into(), "src/d2.rs".into(), 1);
            let t1 = g.add_node(Kind::Fn, "t1".into(), "src/d1_test.rs".into(), 1);
            let trans = g.add_node(Kind::Fn, "tr".into(), "src/trans.rs".into(), 1);

            g.add_edge(d1, Op::Call, target);
            g.add_edge(d2, Op::Call, target);
            g.add_edge(t1, Op::Call, target);
            g.add_edge(trans, Op::Call, d1);
        });

        let hist = "CO\tsrc/target.rs\tsrc/schema.rs\t1.100\n";
        let rep = simulate_counterfactual(&fg, Some(hist), "target_fn", 3);
        assert_eq!(rep.matched_files, 1);
        assert_eq!(rep.direct_callers, vec!["src/d1.rs", "src/d2.rs"]);
        assert_eq!(rep.transitive_callers, vec!["src/trans.rs"]);
        assert_eq!(rep.tests, vec!["src/d1_test.rs"]);
        assert_eq!(rep.risk, RiskLevel::Medium);

        let text = rep.format_report();
        assert!(text.contains("CF_TARGET: target_fn (matched_files=1)"));
        assert!(text.contains("RISK: Medium"));
        assert!(text.contains("DIRECT (2): src/d1.rs, src/d2.rs"));
        assert!(text.contains("TRANSITIVE (1): src/trans.rs"));
        assert!(text.contains("TESTS (1): src/d1_test.rs"));
        assert!(text.contains("COCHANGE (1): src/schema.rs:1.10"));
        assert!(text.contains("BLIND_SPOTS: unlinked_cochange:src/schema.rs"));

        // High risk when >= 2 direct callers and no tests
        let fg_untested = build_fast_loc(|g| {
            let target = g.add_node(Kind::Fn, "core".into(), "src/core.rs".into(), 1);
            let c1 = g.add_node(Kind::Fn, "c1".into(), "src/c1.rs".into(), 1);
            let c2 = g.add_node(Kind::Fn, "c2".into(), "src/c2.rs".into(), 1);
            g.add_edge(c1, Op::Call, target);
            g.add_edge(c2, Op::Call, target);
        });
        let high_rep = simulate_counterfactual(&fg_untested, None, "src/core.rs", 2);
        assert_eq!(high_rep.risk, RiskLevel::High);
        assert!(high_rep.format_report().contains("no_covering_tests"));

        // Critical risk when >= 8 direct callers
        let fg_crit = build_fast_loc(|g| {
            let target = g.add_node(Kind::Fn, "hub".into(), "src/hub.rs".into(), 1);
            for i in 0..8 {
                let c = g.add_node(Kind::Fn, format!("c{i}"), format!("src/c{i}.rs"), 1);
                g.add_edge(c, Op::Call, target);
            }
        });
        let crit_rep = simulate_counterfactual(&fg_crit, None, "hub.rs", 1);
        assert_eq!(crit_rep.risk, RiskLevel::Critical);
    }

    #[test]
    fn temporal_profile_handles_non_git_and_real_git_repo() {
        let hist = "CO\tsrc/auth.rs\tsrc/session.rs\t1.800\nMSG\tsrc/auth.rs\ttoken verify expiry\n";

        // Non-git temp dir should gracefully return empty recent_commits
        let non_git = temp_dir("predict_nongit");
        let prof_ng = temporal_profile(&non_git, Some(hist), "src/auth.rs", 5);
        assert_eq!(prof_ng.cochange_peers.len(), 1);
        assert_eq!(prof_ng.hist_tokens, vec!["token", "verify", "expiry"]);
        assert!(prof_ng.recent_commits.is_empty());
        let formatted = prof_ng.format_profile();
        assert!(formatted.contains("TEMPORAL: src/auth.rs"));
        assert!(formatted.contains("COCHANGE (1): src/session.rs:1.80"));
        assert!(formatted.contains("HIST_TOKENS (3): token verify expiry"));
        assert!(formatted.contains("RECENT_COMMITS (0): none"));
        let _ = fs::remove_dir_all(&non_git);

        // Real git repo temp dir
        let git_dir = temp_dir("predict_git");
        let ok_init = Command::new("git")
            .arg("-C")
            .arg(&git_dir)
            .args(["init", "-q"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok_init {
            let _ = Command::new("git")
                .arg("-C")
                .arg(&git_dir)
                .args(["config", "user.email", "test@example.com"])
                .status();
            let _ = Command::new("git")
                .arg("-C")
                .arg(&git_dir)
                .args(["config", "user.name", "Test"])
                .status();
            fs::create_dir_all(git_dir.join("src")).unwrap();
            fs::write(git_dir.join("src/auth.rs"), "pub fn auth() {}\n").unwrap();
            let _ = Command::new("git")
                .arg("-C")
                .arg(&git_dir)
                .args(["add", "src/auth.rs"])
                .status();
            let committed = Command::new("git")
                .arg("-C")
                .arg(&git_dir)
                .args(["commit", "-q", "-m", "feat: add auth"])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if committed {
                let prof_g = temporal_profile(&git_dir, Some(hist), "src/auth.rs", 5);
                assert_eq!(prof_g.recent_commits.len(), 1);
                assert!(prof_g.recent_commits[0].contains("feat: add auth"));
            }
        }
        let _ = fs::remove_dir_all(&git_dir);
    }

    #[test]
    fn adapt_plan_handles_streaks_and_prefetch_hints() {
        let fallback = adapt_plan("authentication flow", 3, 2, Some("src/auth.rs"));
        assert_eq!(fallback.strategy, QueryStrategy::FallbackGrep);
        assert_eq!(fallback.recommended_tool, "zincos_grep");
        assert!(!fallback.use_delta);
        assert_eq!(fallback.reason, "adaptive: repeated low_conf -> fallback grep");

        let single_low = adapt_plan("authentication flow", 3, 1, None);
        assert_eq!(single_low.strategy, QueryStrategy::FallbackGrep);

        let broad_hint = adapt_plan("how does token validation work", 2, 0, Some("src/auth.rs"));
        assert_eq!(broad_hint.strategy, QueryStrategy::BroadConceptual);
        assert!(broad_hint.use_delta);
        assert_eq!(
            broad_hint.reason,
            "adaptive: broad query with ledger + prefetch hint"
        );

        let broad_no_ledger = adapt_plan("how does token validation work", 0, 0, Some("src/auth.rs"));
        assert_eq!(broad_no_ledger.strategy, QueryStrategy::BroadConceptual);
        assert!(!broad_no_ledger.use_delta);
    }

    #[test]
    fn counterfactual_edge_cases_low_depth_clamp_and_transitive_critical() {
        let fg = build_fast_loc(|g| {
            let t = g.add_node(Kind::Fn, "leaf".into(), "src/leaf.rs".into(), 1);
            let d = g.add_node(Kind::Fn, "d".into(), "src/d.rs".into(), 1);
            g.add_edge(d, Op::Call, t);
            // Chain of depth 5 beyond d: d <- n2 <- n3 <- n4 <- n5
            let mut prev = d;
            for depth in 2..=5 {
                let n = g.add_node(
                    Kind::Fn,
                    format!("n{depth}"),
                    format!("src/n{depth}.rs"),
                    1,
                );
                g.add_edge(n, Op::Call, prev);
                prev = n;
            }
            // Add 15 depth-2 transitive callers via d to trigger transitive >= 15 -> Critical
            for i in 0..15 {
                let m = g.add_node(Kind::Fn, format!("m{i}"), format!("src/m{i}.rs"), 1);
                g.add_edge(m, Op::Call, d);
            }
        });

        // Unmatched target -> Low + target_not_in_graph
        let miss = simulate_counterfactual(&fg, None, "nonexistent", 2);
        assert_eq!(miss.matched_files, 0);
        assert_eq!(miss.risk, RiskLevel::Low);
        assert!(miss.format_report().contains("target_not_in_graph"));

        // max_depth=0 clamps to 1 -> only direct caller src/d.rs, no transitive
        let d0 = simulate_counterfactual(&fg, None, "src/leaf.rs", 0);
        assert_eq!(d0.direct_callers, vec!["src/d.rs"]);
        assert!(d0.transitive_callers.is_empty());

        // max_depth=99 clamps to 4 -> n5 (depth 5) is excluded, transitive >= 15 -> Critical
        let d99 = simulate_counterfactual(&fg, None, "src/leaf.rs", 99);
        assert!(!d99.transitive_callers.contains(&"src/n5.rs".to_string()));
        assert!(d99.transitive_callers.len() >= 15);
        assert_eq!(d99.risk, RiskLevel::Critical);
    }
}
