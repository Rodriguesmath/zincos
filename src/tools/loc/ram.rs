use super::{
    code_token_density, extract_traceback_frames, has_test_intent, head_probe, literal_hints,
    RamScratch,
};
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
        const RRF_K: f32 = 25.0;
        let density = code_token_density(goal);
        let q_words = goal.split_whitespace().count();
        let (len_g, len_b) = if q_words <= 25 {
            (0.12f32, -0.08f32)
        } else if q_words >= 150 {
            (-0.08f32, 0.12f32)
        } else {
            (0.0, 0.0)
        };
        let w_graph = (0.90 + 0.30 * density + len_g).max(0.60);
        let w_body = (1.10 - 0.25 * density + len_b).max(0.60);
        let mut fused: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
        for (i, &(path, s)) in graph_ranked.iter().take(60).enumerate() {
            if s > 0.0 {
                *fused.entry(path).or_insert(0.0) += w_graph / (RRF_K + (i as f32) + 1.0);
            }
        }
        for (i, (path, _)) in body_ranked.iter().enumerate() {
            if !is_eff_noise_path(path) {
                *fused.entry(path.as_str()).or_insert(0.0) += w_body / (RRF_K + (i as f32) + 1.0);
            }
        }
        // H163 test -> prod
        if !allow_tests {
            let mut prod_votes: Vec<String> = Vec::new();
            for (path, _) in body_ranked.iter().take(20) {
                if !Graph::is_noise_path(path) {
                    continue;
                }
                let fname = path.rsplit('/').next().unwrap_or(path.as_str());
                let low = fname.to_ascii_lowercase();
                let stem = if let Some(r) = low.strip_prefix("test_") {
                    r.split('.').next().unwrap_or("")
                } else if let Some(r) = low.strip_suffix("_test.go") {
                    r
                } else if let Some(r) = low.strip_suffix("_test.rs") {
                    r
                } else {
                    continue;
                };
                if stem.len() >= 4 && !prod_votes.iter().any(|s| s == stem) {
                    prod_votes.push(stem.to_string());
                }
            }
            if !prod_votes.is_empty() {
                for p_s in &fg.paths {
                    let p_str = p_s.as_str();
                    if Graph::is_noise_path(p_str) {
                        continue;
                    }
                    let fname = p_str.rsplit('/').next().unwrap_or(p_str);
                    let pstem = fname
                        .split('.')
                        .next()
                        .unwrap_or(fname)
                        .to_ascii_lowercase();
                    if prod_votes.iter().any(|s| s == &pstem) {
                        *fused.entry(p_str).or_insert(0.0) += 0.04;
                    }
                }
            }
        }
        // Stage-2 score-aware fusion
        {
            const ALPHA: f32 = 0.30;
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
            fn norm_cz<'a>(
                m: &crate::graph::FxHashMap<&'a str, f32>,
            ) -> crate::graph::FxHashMap<&'a str, f32> {
                let mut out: crate::graph::FxHashMap<&'a str, f32> =
                    crate::graph::FxHashMap::default();
                if m.is_empty() {
                    return out;
                }
                let cnt = m.len() as f32;
                let mean = m.values().copied().sum::<f32>() / cnt;
                let sigma =
                    (m.values().map(|&v| (v - mean) * (v - mean)).sum::<f32>() / cnt).sqrt();
                if sigma < 1e-9 {
                    return out;
                }
                let mut mx = 0.0f32;
                for (&k, &v) in m {
                    let z = ((v - mean) / (sigma + 1e-9)).max(0.0);
                    if z > mx {
                        mx = z;
                    }
                    out.insert(k, z);
                }
                if mx > 0.0 {
                    for v in out.values_mut() {
                        *v /= mx;
                    }
                }
                out
            }
            let inv_n = norm_cz(&inv_raw);
            let ninv_n = norm_cz(&ninv_raw);
            let ppr_n = norm_cz(&ppr_raw);
            let (wi, wn, wp) = if inv_top2 > 0.0 && (inv_top1 / inv_top2) >= 1.5 {
                (0.65, 0.25, 0.10)
            } else {
                (0.50, 0.35, 0.15)
            };
            let max_rrf = fused.values().copied().fold(0.0f32, f32::max);
            if max_rrf > 0.0 {
                for (&path, score) in fused.iter_mut() {
                    let chan = wi * *inv_n.get(path).unwrap_or(&0.0)
                        + wn * *ninv_n.get(path).unwrap_or(&0.0)
                        + wp * *ppr_n.get(path).unwrap_or(&0.0);
                    *score = ALPHA * (*score / max_rrf) + (1.0 - ALPHA) * chan;
                }
            }
        }
        // Post Stage-2 traceback boost
        let tb_frames = extract_traceback_frames(goal);
        if !tb_frames.is_empty() {
            for p_s in &fg.paths {
                let p_str = p_s.as_str();
                if is_eff_noise_path(p_str) {
                    continue;
                }
                let low = p_str.to_lowercase();
                for (fp, w) in &tb_frames {
                    if fp.ends_with(low.as_str()) || low.ends_with(fp.as_str()) {
                        *fused.entry(p_str).or_insert(0.0) += *w;
                        break;
                    }
                }
            }
        }
        let hints = literal_hints(goal);
        if !hints.is_empty() {
            for (path, score) in fused.iter_mut() {
                let low = path.to_lowercase();
                let (parent, fname) = low.rsplit_once('/').unwrap_or(("", low.as_str()));
                let stem = fname.split('.').next().unwrap_or(fname);
                let eff_stem = if stem == "__init__" || stem == "index" || stem == "mod" {
                    parent.rsplit('/').next().unwrap_or(parent)
                } else {
                    stem
                };
                let exact = hints.iter().any(|h| {
                    (h.contains('/') && low.ends_with(h.as_str()))
                        || (h.contains('.') && fname == h.as_str())
                        || (eff_stem.len() >= 5 && eff_stem == h.as_str())
                });
                if exact {
                    *score += 0.18;
                } else if eff_stem.len() >= 5 && eff_stem.is_ascii() {
                    let sb = eff_stem.as_bytes();
                    let s_n = sb.len() - 3;
                    let hit4 = hints.iter().any(|h| {
                        if h.len() < 6 || !h.is_ascii() || h.contains('/') || h.contains('.') {
                            return false;
                        }
                        let hb = h.as_bytes();
                        let h_n = hb.len() - 3;
                        let mut inter = 0usize;
                        for i in 0..s_n {
                            if hb.windows(4).any(|w| w == &sb[i..i + 4]) {
                                inter += 1;
                            }
                        }
                        let union = s_n + h_n - inter.min(s_n.min(h_n));
                        union > 0 && (inter as f32 / union as f32) >= 0.45
                    });
                    if hit4 {
                        *score += 0.04;
                    } else if eff_stem.len() >= 5 && eff_stem.is_ascii() {
                        let sub_hit = hints.iter().any(|h| {
                            h.len() >= 6
                                && !h.contains('/')
                                && !h.contains('.')
                                && (eff_stem.contains(h.as_str()) || h.contains(eff_stem))
                        });
                        if sub_hit {
                            *score += 0.04;
                        }
                    }
                }
            }
        }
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
    let mut out = String::new();
    if conf {
        let second = ranked.get(1).map(|&(_, s)| s).unwrap_or(0.0);
        let peak = if ranked.len() >= 2 {
            top_score / (second + 1e-9)
        } else {
            999.0
        };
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
    let top_paths: Vec<&str> = ranked
        .into_iter()
        .take(limit.clamp(1, 20))
        .take_while(|&(_, s)| s >= cutoff)
        .map(|(p, _)| p)
        .collect();
    if coarse {
        for p in top_paths {
            out.push_str(p);
            out.push('\n');
        }
    } else {
        append_fine_loc(
            &mut out,
            goal,
            &top_paths,
            top_score,
            conf,
            0.96,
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
    top_paths: &[&str],
    top_score: f32,
    conf: bool,
    cascade_thresh: f32,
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
    let n_nodes = kinds.len();
    for (rank_idx, p) in top_paths.iter().enumerate() {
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
        // Pick top-5 by relevance score (ties broken by line order), then print in line order.
        syms.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        syms.truncate(5);
        syms.sort_unstable_by_key(|x| x.1);
        if syms.is_empty() {
            out.push_str(&format!("{p}\n"));
        } else {
            let list: Vec<String> = syms
                .iter()
                .map(|(_, ln, k, n)| format!("{k}:{n}@{ln}"))
                .collect();
            out.push_str(&format!("{p} -> {}\n", list.join(", ")));
        }
    }
    // H108: emit low-conf warning when top-1 has 0 query-token overlap OR score < CASCADE_THRESH.
    if !conf {
        if !q_toks.is_empty() && top1_term_hits == 0 {
            out.push_str("-- low conf (0 term match); try zincos g\n");
        } else if top_score < cascade_thresh {
            out.push_str(&format!("-- low conf (top={top_score:.2}); try zincos g\n"));
        }
    }
}
