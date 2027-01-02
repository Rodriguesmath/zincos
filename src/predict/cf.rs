use super::{
    is_test_path, normalize_rel, parse_hist_cochanges, path_matches_suffix, CounterfactualReport,
    RiskLevel, MAX_BFS_VISITED,
};
use crate::graph::{FxHashMap, FxHashSet, Kind, OwnedFastLoc};
use std::collections::VecDeque;
use std::path::Path;

/// Detects inline Rust unit tests (`#[cfg(test)]` / `#[test]` / `#[tokio::test...]`) inside a `.rs` file.
pub(crate) fn has_inline_rust_tests(path: &Path) -> bool {
    if path.extension().and_then(|e| e.to_str()) != Some("rs") {
        return false;
    }
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    raw.lines().any(|line| {
        let t = line.trim();
        t.starts_with("#[cfg(test)]")
            || t.starts_with("#[test]")
            || t.starts_with("#[tokio::test")
            || t.starts_with("#[async_std::test")
    })
}

fn match_target_nodes(fg: &OwnedFastLoc, target: &str) -> (Vec<usize>, FxHashSet<usize>) {
    let t = normalize_rel(target);
    if t.is_empty() || fg.n_nodes() == 0 {
        return (Vec::new(), FxHashSet::default());
    }

    let heading_kind = Kind::Heading.as_char() as u8;
    let mut matched_pids = FxHashSet::default();

    // 0. Explicit `file:symbol` target (single `:`, not `::`)
    let mut file_scope_pids: Option<FxHashSet<usize>> = None;
    let mut sym_part_from_file_spec: Option<&str> = None;
    if !t.contains("::") {
        if let Some((f_part, s_part)) = t.rsplit_once(':') {
            let f_norm = normalize_rel(f_part);
            let s_norm = s_part.trim();
            if !f_norm.is_empty() && !s_norm.is_empty() {
                let mut fpids = FxHashSet::default();
                if let Some(&pid) = fg.pid_of.get(f_part) {
                    fpids.insert(pid);
                } else if let Some(&pid) = fg.pid_of.get(f_norm) {
                    fpids.insert(pid);
                } else {
                    for (pid, p) in fg.paths.iter().enumerate() {
                        if path_matches_suffix(p, f_norm) {
                            fpids.insert(pid);
                        }
                    }
                }
                if !fpids.is_empty() {
                    file_scope_pids = Some(fpids);
                    sym_part_from_file_spec = Some(s_norm);
                }
            }
        }
    }

    if file_scope_pids.is_none() {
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
                if fg.kinds[u] != heading_kind && matched_pids.contains(&(fg.path_ids[u] as usize))
                {
                    nodes.push(u);
                }
            }
            return (nodes, matched_pids);
        }
    }

    // 4. Symbol name match (supports `Type::method`, `Class.method`, and `file:symbol`, exact then substring)
    let raw_sym = sym_part_from_file_spec.unwrap_or(t);
    let (qual_opt, sym_query) = if let Some((q, s)) = raw_sym.rsplit_once("::") {
        let q_last = q.rsplit("::").next().unwrap_or(q).trim();
        (
            if q_last.is_empty() {
                None
            } else {
                Some(q_last)
            },
            s.trim(),
        )
    } else if !raw_sym.contains('/') {
        if let Some((q, s)) = raw_sym.rsplit_once('.') {
            let q_last = q.rsplit('.').next().unwrap_or(q).trim();
            if !q_last.is_empty() && !s.trim().is_empty() {
                (Some(q_last), s.trim())
            } else {
                (None, raw_sym)
            }
        } else {
            (None, raw_sym)
        }
    } else {
        (None, raw_sym)
    };
    let target_bytes = sym_query.as_bytes();
    let mut exact_nodes = Vec::new();
    let mut sub_nodes = Vec::new();
    for u in 0..fg.n_nodes() {
        if fg.kinds[u] == heading_kind {
            continue;
        }
        if let Some(ref fpids) = file_scope_pids {
            if !fpids.contains(&(fg.path_ids[u] as usize)) {
                continue;
            }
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
    simulate_counterfactual_in_repo(fg, hist, None, target, max_depth)
}

/// Repository-aware counterfactual simulation that also recognizes inline Rust `#[cfg(test)]` tests.
pub fn simulate_counterfactual_in_repo(
    fg: &OwnedFastLoc,
    hist: Option<&str>,
    repo_root: Option<&Path>,
    target: &str,
    max_depth: usize,
) -> CounterfactualReport {
    let depth_cap = max_depth.clamp(1, 4);
    let (seed_nodes, seed_pids) = match_target_nodes(fg, target);
    let matched_files = seed_pids.len();

    let n = fg.n_nodes();
    let heading_kind = Kind::Heading.as_char() as u8;
    // 0-1 BFS: intra-seed hops (e.g. Symbol <- File via Define) cost 0 so direct importers
    // of the defining file are classified as DIRECT (distance 1), not TRANSITIVE (distance 2).
    let mut dist = vec![usize::MAX; n];
    let mut queue: VecDeque<usize> = VecDeque::new();
    let mut visited_count = 0usize;

    for u in &seed_nodes {
        let u = *u;
        if u < n && dist[u] == usize::MAX && visited_count < MAX_BFS_VISITED {
            dist[u] = 0;
            visited_count += 1;
            queue.push_back(u);
        }
    }

    while let Some(u) = queue.pop_front() {
        let d = dist[u];
        if d >= depth_cap {
            continue;
        }
        let u_in_seed = seed_pids.contains(&(fg.path_ids[u] as usize));
        let in_s = fg.in_off[u] as usize;
        let in_e = fg.in_off[u + 1] as usize;
        for &caller in &fg.in_dst[in_s..in_e] {
            let v = caller as usize;
            if v >= n || fg.kinds[v] == heading_kind {
                continue;
            }
            let vpid = fg.path_ids[v] as usize;
            let v_in_seed = seed_pids.contains(&vpid);
            let step = if u_in_seed && v_in_seed { 0 } else { 1 };
            let next_d = d + step;
            if next_d > depth_cap || next_d >= dist[v] {
                continue;
            }
            if dist[v] == usize::MAX {
                if visited_count >= MAX_BFS_VISITED {
                    break;
                }
                visited_count += 1;
            }
            dist[v] = next_d;
            if step == 0 {
                queue.push_front(v);
            } else if next_d < depth_cap {
                queue.push_back(v);
            }
        }
        if visited_count >= MAX_BFS_VISITED {
            break;
        }
    }

    let mut file_min_dist: FxHashMap<String, usize> = FxHashMap::default();
    let mut test_set: FxHashSet<String> = FxHashSet::default();
    for (v, &d) in dist.iter().enumerate() {
        if d == usize::MAX || d == 0 {
            continue;
        }
        let vpid = fg.path_ids[v] as usize;
        if seed_pids.contains(&vpid) {
            continue;
        }
        if let Some(path) = fg.paths.get(vpid) {
            if is_test_path(path) {
                test_set.insert(path.clone());
            } else {
                file_min_dist
                    .entry(path.clone())
                    .and_modify(|cur| {
                        if d < *cur {
                            *cur = d;
                        }
                    })
                    .or_insert(d);
            }
        }
    }

    let mut direct_callers: Vec<String> = Vec::new();
    let mut transitive_callers: Vec<String> = Vec::new();
    for (path, d) in file_min_dist {
        if d == 1 {
            direct_callers.push(path);
        } else {
            transitive_callers.push(path);
        }
    }
    let mut tests: Vec<String> = test_set.into_iter().collect();
    direct_callers.sort();
    transitive_callers.sort();
    tests.sort();

    // Detect hidden indirect callers when a symbol (e.g. static helper / function-pointer callback)
    // has 0 direct/transitive callers, yet sibling symbols in its defining file ARE called externally.
    let mut indirect_module_callers: Vec<String> = Vec::new();
    if matched_files > 0 && direct_callers.is_empty() && transitive_callers.is_empty() {
        let mut ind_set: FxHashSet<String> = FxHashSet::default();
        for u in 0..n {
            if fg.kinds[u] == heading_kind {
                continue;
            }
            if !seed_pids.contains(&(fg.path_ids[u] as usize)) {
                continue;
            }
            let in_s = fg.in_off[u] as usize;
            let in_e = fg.in_off[u + 1] as usize;
            for &caller in &fg.in_dst[in_s..in_e] {
                let v = caller as usize;
                if v >= n || fg.kinds[v] == heading_kind {
                    continue;
                }
                let vpid = fg.path_ids[v] as usize;
                if seed_pids.contains(&vpid) {
                    continue;
                }
                if let Some(path) = fg.paths.get(vpid) {
                    if is_test_path(path) {
                        if !tests.contains(path) {
                            tests.push(path.clone());
                        }
                    } else {
                        ind_set.insert(path.clone());
                    }
                }
            }
        }
        tests.sort();
        indirect_module_callers = ind_set.into_iter().collect();
        indirect_module_callers.sort();
        indirect_module_callers.truncate(5);
    }

    if let Some(root) = repo_root {
        let mut inline_added = false;
        for &pid in &seed_pids {
            if let Some(rel) = fg.paths.get(pid) {
                if has_inline_rust_tests(&root.join(rel)) {
                    let entry = format!("{rel} (inline #[cfg(test)])");
                    if !tests.contains(&entry) {
                        tests.push(entry);
                        inline_added = true;
                    }
                }
            }
        }
        if inline_added {
            tests.sort();
        }
    }

    let seed_paths: Vec<&str> = seed_pids
        .iter()
        .filter_map(|&pid| fg.paths.get(pid).map(String::as_str))
        .collect();
    let has_sem_lang_target = seed_paths.is_empty()
        || seed_paths.iter().any(|p| {
            let low = p.to_ascii_lowercase();
            [
                ".rs", ".c", ".h", ".cc", ".cpp", ".cxx", ".hpp", ".hh", ".hxx", ".py", ".pyi",
                ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".go", ".java", ".cs", ".kt", ".kts",
                ".php", ".rb", ".swift",
            ]
            .iter()
            .any(|ext| low.ends_with(ext))
        });
    let cochange_peers = if let Some(h) = hist {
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
        indirect_module_callers,
        risk,
        has_sem_lang_target,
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
        for peer in &self.indirect_module_callers {
            blind_spots.push(format!("indirect_via_module:{peer}"));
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

    pub fn format_report_with_hint(&self, has_sem_index: bool) -> String {
        let mut out = self.format_report();
        if self.has_sem_lang_target
            && (has_sem_index
                || (self.direct_callers.is_empty() && self.transitive_callers.is_empty()))
        {
            out.push_str(&format!(
                "\nSEMANTIC_HINT: run `zincos sem-impact {}` for dyn Trait / C fn-ptr edges",
                self.target
            ));
        }
        out
    }
}
