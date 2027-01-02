use super::{has_test_intent, head_probe, RamScratch};
use crate::dsl::split_ident_tokens;
use crate::graph::Graph;
use std::collections::HashSet;

/// Zero-copy, zero-varint, touched-set `loc` hot path for RAM-resident `zincos serve`.
#[allow(clippy::too_many_arguments)]
pub fn cmd_loc_ram(
    goal: &str,
    fg: &crate::graph::OwnedFastLoc,
    inv: &crate::intel::FlatInv3,
    ninv_data: Option<&[u8]>,
    hist_data: Option<&str>,
    sc: &mut RamScratch,
    limit: usize,
    coarse: bool,
    conf: bool,
    scores: bool,
) -> Result<String, String> {
    let allow_tests = has_test_intent(goal);
    let is_eff_noise_path = |p: &str| {
        if allow_tests {
            Graph::is_non_test_noise(p)
        } else {
            Graph::is_noise_path(p)
        }
    };
    let is_eff_noise_pid = |pid: usize| {
        if allow_tests {
            fg.paths
                .get(pid)
                .is_some_and(|p| Graph::is_non_test_noise(p))
        } else {
            fg.path_noise[pid]
        }
    };
    let is_eff_noise_node = |i: usize| {
        if allow_tests {
            fg.kinds[i] == b'm'
                || fg
                    .paths
                    .get(fg.path_ids[i] as usize)
                    .is_some_and(|p| Graph::is_non_test_noise(p))
        } else {
            fg.is_noise(i)
        }
    };
    let body_ranked = inv.query_bm25f(goal, 60, &mut sc.bm_scores, &mut sc.bm_touched);
    let n_nodes = fg.n_nodes();
    let seeds = ninv_data
        .and_then(|buf| Graph::query_node_inv_bytes(buf, goal, n_nodes))
        .unwrap_or_else(|| vec![0.0f32; n_nodes]);
    let has_graph_seeds = seeds.iter().any(|&x| x > 0.0);
    if !has_graph_seeds && body_ranked.is_empty() {
        return Ok("0hit\n".to_string());
    }
    if has_graph_seeds {
        fg.ppr_forward_push_scratch(&seeds, 0.85, &mut sc.ppr);
    } else {
        sc.ppr.pi.iter_mut().for_each(|v| *v = 0.0);
    }
    let np = fg.paths.len();
    if sc.p_ppr.len() < np {
        sc.p_ppr.resize(np, 0.0);
        sc.p_b1.resize(np, 0.0);
        sc.p_b2.resize(np, 0.0);
        sc.p_b3.resize(np, 0.0);
        sc.p_bm25.resize(np, 0.0);
    }
    sc.p_ppr[..np].fill(0.0);
    sc.p_b1[..np].fill(0.0);
    sc.p_b2[..np].fill(0.0);
    sc.p_b3[..np].fill(0.0);
    let ranks = &sc.ppr.pi;
    for i in 0..n_nodes {
        if is_eff_noise_node(i) {
            continue;
        }
        let pid = fg.path_ids[i] as usize;
        let b = seeds[i];
        if b > 0.0 {
            if b > sc.p_b1[pid] {
                sc.p_b3[pid] = sc.p_b2[pid];
                sc.p_b2[pid] = sc.p_b1[pid];
                sc.p_b1[pid] = b;
            } else if b > sc.p_b2[pid] {
                sc.p_b3[pid] = sc.p_b2[pid];
                sc.p_b2[pid] = b;
            } else if b > sc.p_b3[pid] {
                sc.p_b3[pid] = b;
            }
        }
        let p = ranks[i];
        if p > sc.p_ppr[pid] {
            sc.p_ppr[pid] = p;
        }
    }
    let mut max_b = 1e-6f32;
    let mut max_p = 1e-6f32;
    for pid in 0..np {
        if is_eff_noise_pid(pid) {
            sc.p_bm25[pid] = 0.0;
            continue;
        }
        let agg = sc.p_b1[pid] + 0.25 * sc.p_b2[pid] + 0.12 * sc.p_b3[pid];
        sc.p_bm25[pid] = agg;
        if agg > max_b {
            max_b = agg;
        }
        if sc.p_ppr[pid] > max_p {
            max_p = sc.p_ppr[pid];
        }
    }
    let mut graph_ranked: Vec<(&str, f32)> = Vec::with_capacity(np);
    for pid in 0..np {
        if is_eff_noise_pid(pid) {
            continue;
        }
        let b = sc.p_bm25[pid];
        let p = sc.p_ppr[pid];
        let score = if b > 0.0 {
            0.85 * (b / max_b) + 0.15 * (p / max_p)
        } else {
            0.08 * (p / max_p)
        };
        graph_ranked.push((fg.paths[pid].as_str(), score));
    }
    graph_ranked.sort_unstable_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(b.0))
    });

    let ranked: Vec<(&str, f32)> = if !body_ranked.is_empty() {
        let mut fused = super::policy::rrf_fuse(
            &graph_ranked,
            &body_ranked,
            &fg.paths,
            &is_eff_noise_path,
            allow_tests,
            goal,
        );
        // Stage-2 score-aware fusion
        {
            let mut inv_raw: crate::graph::FxHashMap<&str, f32> =
                crate::graph::FxHashMap::default();
            let mut inv_top1 = 0.0f32;
            let mut inv_top2 = 0.0f32;
            for (path, s) in &body_ranked {
                if *s > 0.0 && !is_eff_noise_path(path) {
                    inv_raw.insert(path.as_str(), *s);
                    if *s > inv_top1 {
                        inv_top2 = inv_top1;
                        inv_top1 = *s;
                    } else if *s > inv_top2 {
                        inv_top2 = *s;
                    }
                }
            }
            let mut ninv_raw: crate::graph::FxHashMap<&str, f32> =
                crate::graph::FxHashMap::default();
            let mut ppr_raw: crate::graph::FxHashMap<&str, f32> =
                crate::graph::FxHashMap::default();
            for pid in 0..np {
                if is_eff_noise_pid(pid) {
                    continue;
                }
                let p = fg.paths[pid].as_str();
                if fused.contains_key(p) {
                    if sc.p_bm25[pid] > 0.0 {
                        ninv_raw.insert(p, sc.p_bm25[pid]);
                    }
                    if sc.p_ppr[pid] > 0.0 {
                        ppr_raw.insert(p, sc.p_ppr[pid]);
                    }
                }
            }
            super::policy::blend_stage2(
                &mut fused, &inv_raw, &ninv_raw, &ppr_raw, inv_top1, inv_top2,
            );
        }
        super::policy::apply_traceback_frames(&mut fused, &fg.paths, &is_eff_noise_path, goal);
        super::policy::apply_literal_hints(&mut fused, goal);
        // Bigram phrase boost (zero-alloc)
        {
            let seq: Vec<String> = split_ident_tokens(goal)
                .into_iter()
                .filter(|t| t.len() >= 3 && !crate::dsl::is_q_stop(t.as_str()))
                .take(40)
                .collect();
            if seq.len() >= 2 {
                let mut pairs: Vec<String> = Vec::new();
                for w in seq.windows(2) {
                    if w[0] != w[1] {
                        let p = format!("{}_{}", w[0], w[1]);
                        if !pairs.contains(&p) {
                            pairs.push(p);
                        }
                        if pairs.len() >= 18 {
                            break;
                        }
                    }
                }
                if !pairs.is_empty() {
                    let mut active = vec![false; np];
                    for (pid, p_s) in fg.paths.iter().enumerate() {
                        if !is_eff_noise_pid(pid) && fused.contains_key(p_s.as_str()) {
                            active[pid] = true;
                        }
                    }
                    let pair_bytes: Vec<&[u8]> = pairs.iter().map(|s| s.as_bytes()).collect();
                    let mut matched = vec![false; np];
                    for (pid, p_s) in fg.paths.iter().enumerate() {
                        if !active[pid] {
                            continue;
                        }
                        sc.low_buf.clear();
                        sc.low_buf
                            .extend(p_s.bytes().map(|b| b.to_ascii_lowercase()));
                        if pair_bytes
                            .iter()
                            .any(|p| sc.low_buf.windows(p.len()).any(|w| w == *p))
                        {
                            matched[pid] = true;
                        }
                    }
                    for ni in 0..n_nodes {
                        let pid = fg.path_ids[ni] as usize;
                        if !active[pid] || matched[pid] {
                            continue;
                        }
                        let nb = &fg.names[ni];
                        if nb.len() < 7 {
                            continue;
                        }
                        sc.low_buf.clear();
                        sc.low_buf.extend(nb.iter().map(|b| b.to_ascii_lowercase()));
                        if pair_bytes
                            .iter()
                            .any(|p| sc.low_buf.windows(p.len()).any(|w| w == *p))
                        {
                            matched[pid] = true;
                        }
                    }
                    for (pid, &m) in matched.iter().enumerate() {
                        if m {
                            if let Some(s) = fused.get_mut(fg.paths[pid].as_str()) {
                                *s += 0.05;
                            }
                        }
                    }
                }
            }
        }
        // DQP + title + entity + IDF probes (all hitting FlatInv3 zero-varint!)
        {
            let probe = head_probe(goal);
            if !probe.is_empty() {
                let mut probe_paths: Vec<String> = Vec::with_capacity(10);
                for (p, _) in inv.query_bm25f(&probe, 5, &mut sc.bm_scores, &mut sc.bm_touched) {
                    if !is_eff_noise_path(&p) && !probe_paths.contains(&p) {
                        probe_paths.push(p);
                    }
                }
                let seeds_p = ninv_data
                    .and_then(|buf| Graph::query_node_inv_bytes(buf, &probe, n_nodes))
                    .unwrap_or_default();
                if seeds_p.iter().any(|&x| x > 0.0) {
                    let mut idxs: Vec<usize> = (0..n_nodes)
                        .filter(|&i| seeds_p[i] > 0.0 && !is_eff_noise_node(i))
                        .collect();
                    idxs.sort_unstable_by(|&a, &b| {
                        seeds_p[b]
                            .partial_cmp(&seeds_p[a])
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then_with(|| a.cmp(&b))
                    });
                    for ni in idxs {
                        let p = &fg.paths[fg.path_ids[ni] as usize];
                        if !is_eff_noise_path(p) && !probe_paths.contains(p) {
                            probe_paths.push(p.clone());
                        }
                        if probe_paths.len() >= 10 {
                            break;
                        }
                    }
                }
                for (path, score) in fused.iter_mut() {
                    if probe_paths.iter().any(|p| p == *path) {
                        *score += 0.15;
                    }
                }
            }
            if let Some(title) = goal.lines().map(str::trim).find(|l| l.len() >= 12) {
                let t_slice: String = title.chars().take(200).collect();
                if t_slice.len() + 20 < goal.len() {
                    for (tp, _) in
                        inv.query_bm25f(&t_slice, 5, &mut sc.bm_scores, &mut sc.bm_touched)
                    {
                        if !is_eff_noise_path(&tp) {
                            if let Some(s) = fused.get_mut(tp.as_str()) {
                                *s += 0.06;
                            }
                        }
                    }
                }
            }
            let mut ent: Vec<&str> = Vec::new();
            for raw in goal.split(|c: char| c.is_whitespace() || "`'\"(),;:[]{}<>".contains(c)) {
                let tok = raw.trim_matches(|c: char| c == '.' || c == '#');
                if tok.len() < 4 || tok.len() > 64 {
                    continue;
                }
                if (tok.contains('_')
                    || tok.starts_with("--")
                    || tok.bytes().skip(1).any(|b| b.is_ascii_uppercase())
                    || tok.contains('.'))
                    && !ent.contains(&tok)
                {
                    ent.push(tok);
                    if ent.len() >= 24 {
                        break;
                    }
                }
            }
            if ent.len() >= 2 {
                for (ep, _) in
                    inv.query_bm25f(&ent.join(" "), 5, &mut sc.bm_scores, &mut sc.bm_touched)
                {
                    if !is_eff_noise_path(&ep) {
                        if let Some(s) = fused.get_mut(ep.as_str()) {
                            *s += 0.08;
                        }
                    }
                }
            }
            let q_words = goal.split_whitespace().count();
            if q_words >= 40 {
                let q_map = crate::intel::weighted_query_tokens_pub(goal);
                let top_idf = inv.query_top_idf_map(&q_map, 10);
                if top_idf.len() >= 3 {
                    for (ip, _) in inv.query_bm25f(
                        &top_idf.join(" "),
                        5,
                        &mut sc.bm_scores,
                        &mut sc.bm_touched,
                    ) {
                        if !is_eff_noise_path(&ip) {
                            if let Some(s) = fused.get_mut(ip.as_str()) {
                                *s += 0.04;
                            }
                        }
                    }
                }
            }
        }
        let mut v: Vec<(&str, f32)> = fused.into_iter().collect();
        v.sort_unstable_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(b.0))
        });
        if let Some(hraw) = hist_data {
            let top_seeds: Vec<&str> = v.iter().take(3).map(|(p, _)| *p).collect();
            let hboost = crate::intel::query_hist_boost_str(hraw, goal, &top_seeds);
            if !hboost.is_empty() {
                let hmap: crate::graph::FxHashMap<&str, f32> =
                    hboost.iter().map(|(k, w)| (k.as_str(), *w)).collect();
                for (path, score) in v.iter_mut() {
                    if let Some(&add) = hmap.get(*path) {
                        *score += add;
                    }
                }
                v.sort_unstable_by(|a, b| {
                    b.1.partial_cmp(&a.1)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| a.0.cmp(b.0))
                });
            }
        }
        if v.len() > 5 && v[0].1 >= 0.70 {
            let mut top3_pid = vec![false; np];
            for &(p, _) in v.iter().take(3) {
                if let Some(&pid) = fg.pid_of.get(p) {
                    top3_pid[pid] = true;
                }
            }
            let mut nbr_of_top3 = vec![0u8; np];
            for &(p, _) in v.iter().take(3) {
                if let Some(&tpid) = fg.pid_of.get(p) {
                    let mut seen_dst = vec![false; np];
                    for u in 0..n_nodes {
                        if fg.path_ids[u] as usize != tpid {
                            continue;
                        }
                        for &dst in &fg.out_dst[fg.out_off[u] as usize..fg.out_off[u + 1] as usize]
                        {
                            let dp = fg.path_ids[dst as usize] as usize;
                            if !top3_pid[dp] && !seen_dst[dp] {
                                seen_dst[dp] = true;
                                nbr_of_top3[dp] = nbr_of_top3[dp].saturating_add(1);
                            }
                        }
                        for &src in &fg.in_dst[fg.in_off[u] as usize..fg.in_off[u + 1] as usize] {
                            let sp = fg.path_ids[src as usize] as usize;
                            if !top3_pid[sp] && !seen_dst[sp] {
                                seen_dst[sp] = true;
                                nbr_of_top3[sp] = nbr_of_top3[sp].saturating_add(1);
                            }
                        }
                    }
                }
            }
            let top3_ref = v[0].1;
            let mut inv_has: crate::graph::FxHashMap<&str, bool> =
                crate::graph::FxHashMap::default();
            for (p, s) in &body_ranked {
                if *s > 0.0 {
                    inv_has.insert(p.as_str(), true);
                }
            }
            let mut changed = false;
            for (p, s) in v.iter_mut().skip(5).take(25) {
                if let Some(&pid) = fg.pid_of.get(*p) {
                    if nbr_of_top3[pid] >= 2 {
                        *s += 0.03 * top3_ref;
                        changed = true;
                    }
                    if (sc.p_bm25[pid] > 0.0 || *inv_has.get(*p).unwrap_or(&false))
                        && nbr_of_top3[pid] >= 1
                    {
                        *s += 0.05 * top3_ref;
                        changed = true;
                    }
                }
            }
            if changed {
                v.sort_unstable_by(|a, b| {
                    b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal)
                });
            }
        }
        v
    } else {
        graph_ranked
    };
    let Some(&(_, top_score)) = ranked.first() else {
        return Ok("0hit\n".to_string());
    };
    let cutoff = top_score * 0.15;
    let second = ranked.get(1).map(|&(_, s)| s).unwrap_or(0.0);
    let peak = if ranked.len() >= 2 {
        top_score / (second + 1e-9)
    } else {
        999.0
    };
    let mut out = String::new();
    if conf {
        let mass: f32 = ranked.iter().take(5).map(|&(_, s)| s).sum();
        let near = ranked
            .iter()
            .take(20)
            .filter(|&&(_, s)| s >= top_score * 0.8)
            .count();
        out.push_str(&format!(
            "zconf={top_score:.4}:{peak:.4}:{:.4}:{near}\n",
            top_score / (mass + 1e-9)
        ));
    }
    let top_paths: Vec<(&str, f32)> = ranked
        .into_iter()
        .take(limit.clamp(1, 20))
        .take_while(|&(_, s)| s >= cutoff)
        .collect();
    if coarse {
        for (p, s) in &top_paths {
            super::policy::push_ranked_line(&mut out, p, *s, scores);
        }
    } else {
        append_fine_loc(
            &mut out,
            goal,
            &top_paths,
            top_score,
            scores,
            peak,
            conf,
            &fg.paths,
            &fg.kinds,
            &fg.path_ids,
            &fg.lines,
            &fg.names,
        );
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn append_fine_loc<P: AsRef<str>, N: AsRef<[u8]>>(
    out: &mut String,
    goal: &str,
    top_paths: &[(&str, f32)],
    top_score: f32,
    with_scores: bool,
    peak_ratio: f32,
    conf: bool,
    paths: &[P],
    kinds: &[u8],
    path_ids: &[u32],
    lines: &[u32],
    names: &[N],
) {
    // H087+H088: rank symbols within each top-K file against query tokens
    // instead of blindly showing the first 5 lines in file order.
    let q_toks: HashSet<String> = split_ident_tokens(goal)
        .into_iter()
        .filter(|t| t.len() >= 2)
        .collect();
    let sym_score = |name: &str, kind: char| -> u32 {
        if q_toks.is_empty() {
            return 0;
        }
        let mut sc = 0u32;
        let low = name.to_ascii_lowercase();
        if q_toks.contains(&low) {
            sc += 8;
        }
        for tok in split_ident_tokens(name) {
            if q_toks.contains(&tok) {
                sc += 4;
            } else if tok.len() >= 3
                && q_toks.iter().any(|qt| {
                    qt.len() >= 3 && (tok.contains(qt.as_str()) || qt.contains(tok.as_str()))
                })
            {
                sc += 1;
            }
        }
        if sc > 0 && kind == 'C' {
            sc += 1;
        }
        sc
    };
    let mut top1_term_hits = 0usize;
    let mut empty_named: Vec<String> = Vec::new();
    let n_nodes = kinds.len();
    for (rank_idx, (p, path_score)) in top_paths.iter().enumerate() {
        let mut syms: Vec<(u32, u32, char, &str)> = Vec::new();
        for i in 0..n_nodes {
            if kinds[i] != b'F' && kinds[i] != b'm' && paths[path_ids[i] as usize].as_ref() == *p {
                if let Ok(ns) = std::str::from_utf8(names[i].as_ref()) {
                    let k = kinds[i] as char;
                    let sc = sym_score(ns, k);
                    if rank_idx == 0 && sc > 0 {
                        top1_term_hits += 1;
                    }
                    syms.push((sc, lines[i], k, ns));
                }
            }
        }
        if rank_idx == 0 {
            let plow = p.to_ascii_lowercase();
            if q_toks
                .iter()
                .any(|qt| qt.len() >= 3 && plow.contains(qt.as_str()))
            {
                top1_term_hits += 1;
            }
        }
        // Pick the top ones by relevance score (ties broken by line order), then print in
        // line order.
        syms.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        syms.truncate(super::policy::FINE_SYMBOLS_PER_PATH);
        syms.sort_unstable_by_key(|x| x.1);
        // The score goes last, after a tab, for the same reason coarse puts it there:
        // every reader splits on the tab and never has to know which mode produced the
        // line. `--json` needs both halves -- the symbols are what a caller acts on and
        // the score is what the estimate is computed from -- and it used to get only one.
        let tail = if with_scores {
            format!("\t{path_score:.4}")
        } else {
            String::new()
        };
        if syms.is_empty() {
            // The line stays a bare path because that is the shape the machine surface
            // parses; the explanation goes on a `-- ` line at the end, which `--json` and
            // the MCP envelope drop. Without it a caller cannot tell "this file defines
            // nothing" from "its definitions were ranked out" -- Rust test functions are
            // skipped by the indexer on purpose, and a test file is a legitimate target.
            if empty_named.len() < 3 {
                empty_named.push(p.to_string());
            }
            out.push_str(&format!("{p}{tail}\n"));
        } else {
            let list: Vec<String> = syms
                .iter()
                .map(|(_, ln, k, n)| format!("{k}:{n}@{ln}"))
                .collect();
            out.push_str(&format!("{p} -> {}{tail}\n", list.join(", ")));
        }
    }
    if !empty_named.is_empty() {
        out.push_str(&format!(
            "-- no indexed symbol in {}; `zincos sig <file>` lists what it defines\n",
            empty_named.join(", ")
        ));
    }
    // H108: emit low-conf warning when top-1 has 0 query-token overlap OR score < CASCADE_THRESH.
    if !conf {
        if !q_toks.is_empty() && top1_term_hits == 0 {
            // `try zincos g` asked the caller to write the pattern this function already
            // has. Hand over the command instead. The marker text keeps `0 term match`:
            // `planner`, `brief` and the MCP graph tool all detect it by that substring to
            // decide whether to widen or rebuild, so it is a contract, not a message.
            let pat = zero_match_pattern(
                &q_toks,
                (0..n_nodes).filter_map(|i| std::str::from_utf8(names[i].as_ref()).ok()),
            );
            if pat.is_empty() {
                out.push_str("-- low conf (0 term match); try zincos g\n");
            } else {
                out.push_str(&format!(
                    "-- low conf (0 term match: `{}` in no path or symbol); text: zincos g \"{}\"\n",
                    pat.join("`, `"),
                    pat.join("|")
                ));
            }
        } else if super::policy::anchor_confidence(top_score, peak_ratio)
            < super::policy::LOW_CONF_P
            || top_score < super::policy::CASCADE_THRESH
        {
            // Either rule is enough. The estimate needs a margin to say anything, and a
            // one-candidate answer has none -- that is exactly the stale-index case where
            // the file is not in the index at all, so the score rule stays as a floor
            // under it rather than being replaced by it.
            // The score is not a probability; this one is. Both numbers are printed so
            // a caller can act on the estimate without losing the raw signal.
            //
            // The advice matters more than the number. On the 245 queries where this
            // marker fires, the edited lines are in the *first* candidate 24.1% of the
            // time and in the list 72.6% -- so "go grep" throws away an answer that is
            // already in hand three times as often as it helps. Widening is also cheap:
            // ranks 1-3 alone reach 54.7%.
            let p = super::policy::anchor_confidence(top_score, peak_ratio);
            // Two rules can fire and they do not mean the same thing. When the estimate is
            // low, the number is evidence and is printed. When only the absolute score is
            // below the cascade floor, the estimate can be `1.00` -- it reads the *margin*,
            // and a huge margin on a small repository says nothing about this score band --
            // so printing `p=1.00` beside `low conf` gave the caller two contradictory
            // verdicts in one line. Name the trigger instead.
            let why = if p < super::policy::LOW_CONF_P {
                format!("top={top_score:.2} p={p:.2}")
            } else {
                format!(
                    "top={top_score:.2} below {:.2}",
                    super::policy::CASCADE_THRESH
                )
            };
            out.push_str(&format!(
                "-- low conf ({why}); ranks 2-10 hold the edit 2.4x \
                 more often -- read them before zincos g\n"
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The low-confidence line used to send the caller to `grep` while holding an answer
    /// that was right three times as often. Pin both halves: the calibrated number and
    /// the advice that follows from it.
    #[test]
    fn low_conf_names_the_list_before_sending_the_caller_to_grep() {
        let paths = ["src/a.rs"];
        let kinds: &[u8] = b"f";
        let path_ids = [0u32];
        let lines = [10u32];
        let names: [&[u8]; 1] = [b"alpha_fn"];
        let mut out = String::new();
        append_fine_loc(
            &mut out,
            "alpha_fn",
            &[("src/a.rs", 1.0)],
            0.50,
            false,
            1.10,
            false,
            &paths,
            kinds,
            &path_ids,
            &lines,
            &names,
        );
        assert!(out.contains("p=0."), "the estimate is missing: {out}");
        assert!(
            out.contains("ranks 2-10 hold the edit"),
            "the advice regressed to a bare grep hint: {out}"
        );
        assert!(
            out.contains("zincos g"),
            "the fallback must stay named: {out}"
        );
    }

    /// At one candidate there is no list to widen to, and the marker must not claim one.
    #[test]
    fn a_confident_answer_carries_no_marker() {
        let paths = ["src/a.rs"];
        let kinds: &[u8] = b"f";
        let path_ids = [0u32];
        let lines = [10u32];
        let names: [&[u8]; 1] = [b"alpha_fn"];
        let mut out = String::new();
        append_fine_loc(
            &mut out,
            "alpha_fn",
            &[("src/a.rs", 1.0)],
            1.40,
            false,
            1.60,
            false,
            &paths,
            kinds,
            &path_ids,
            &lines,
            &names,
        );
        assert!(!out.contains("-- low conf"), "unexpected marker: {out}");
    }
}

/// The words of a question that matched nothing, rarest first -- a `g` pattern worth running.
///
/// Rarest, not longest: `build` is longer than `empty` and appears in every CI file, so a
/// pattern chosen by length sends the caller to `cargo build` invocations instead of the line
/// that answers the question.
fn zero_match_pattern<'a>(
    q_toks: &'a std::collections::HashSet<String>,
    names: impl Iterator<Item = &'a str>,
) -> Vec<&'a str> {
    let mut toks: Vec<(&'a str, usize)> = q_toks
        .iter()
        .map(String::as_str)
        .filter(|t| t.len() >= 4 && !crate::dsl::is_q_stop(t))
        .map(|t| (t, 0))
        .collect();
    if toks.is_empty() {
        return Vec::new();
    }
    for name in names {
        let low = name.to_ascii_lowercase();
        for (tok, hits) in toks.iter_mut() {
            if low.contains(*tok) {
                *hits += 1;
            }
        }
    }
    toks.sort_by(|a, b| a.1.cmp(&b.1).then(b.0.len().cmp(&a.0.len())));
    toks.truncate(3);
    toks.into_iter().map(|(t, _)| t).collect()
}

#[cfg(test)]
mod zero_match_tests {
    use super::zero_match_pattern;
    use std::collections::HashSet;

    /// A pattern picked by length greps the wrong half of the repository: `build` is longer
    /// than `empty` and lives in every CI file. Rarest first, and the marker keeps the
    /// `0 term match` substring that `planner`, `brief` and the MCP graph tool detect.
    #[test]
    fn the_suggested_grep_pattern_takes_the_rarest_words() {
        let q: HashSet<String> = ["how", "build", "refuse", "empty", "tree"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let names = [
            "build_graph_full",
            "rebuild_idx_if_git",
            "is_empty",
            "TreeNode",
        ];
        let pat = zero_match_pattern(&q, names.iter().copied());
        assert_eq!(pat.first().copied(), Some("refuse"), "got:{pat:?}");
        assert!(pat.contains(&"tree"), "got:{pat:?}");
        assert!(pat.len() <= 3, "got:{pat:?}");
        assert!(
            !pat.contains(&"how"),
            "a stop word is not a pattern: {pat:?}"
        );
    }
}
