use super::ram::append_fine_loc;
use super::{
    bm25_fast_loc, code_token_density, extract_traceback_frames, has_test_intent, head_probe,
    literal_hints, LocOpts,
};
use crate::dsl::{bm25_scores, split_ident_tokens};
use crate::graph::{Graph, Kind};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::Path;

/// Zero-IO entry point used by `RamIndex` (`zincos serve`) with all buffers resident in RAM.
#[allow(clippy::too_many_arguments)]
pub fn cmd_loc_mem(
    goal: &str,
    raw_idx: &[u8],
    inv_data: Option<&[u8]>,
    ninv_data: Option<&[u8]>,
    hist_data: Option<&str>,
    limit: usize,
    coarse: bool,
    opts: &LocOpts,
) -> Result<String, String> {
    cmd_loc_inner(
        goal,
        Path::new("<ram>"),
        raw_idx,
        inv_data,
        ninv_data,
        hist_data,
        limit,
        coarse,
        opts,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cmd_loc_inner(
    goal: &str,
    idx_path: &Path,
    raw_idx: &[u8],
    inv_data: Option<&[u8]>,
    ninv_data: Option<&[u8]>,
    hist_data: Option<&str>,
    limit: usize,
    coarse: bool,
    opts: &LocOpts,
) -> Result<String, String> {
    let allow_tests = has_test_intent(goal);
    let is_eff_noise_path = |p: &str| {
        if allow_tests {
            Graph::is_non_test_noise(p)
        } else {
            Graph::is_noise_path(p)
        }
    };
    let body_ranked = match inv_data {
        Some(buf) => crate::intel::query_inv_bm25_bytes(buf, goal, 60),
        None => Vec::new(),
    };

    if let Some(inv_buf) = inv_data {
        if inv_buf.len() >= 6
            && !inv_buf.starts_with(b"ZINV3\0")
            && !inv_buf.starts_with(b"ZINV2\0")
        {
            eprintln!(
                "W:stale inv schema at {}.inv (run `zincos b` to rebuild)",
                idx_path.display()
            );
        }
    }
    if raw_idx.len() >= 4 && !raw_idx.starts_with(b"Z2C\0") && !raw_idx.starts_with(b"Z2B\0") {
        eprintln!(
            "W:stale idx schema at {} (run `zincos b` to rebuild)",
            idx_path.display()
        );
    }
    // Fast SoA + CSR path for Z2C/Z2B binary indexes (zero per-node String/Vec allocs)
    if let Some(fg) = Graph::load_fast_loc(raw_idx) {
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
        if let Some(nb) = ninv_data {
            if nb.len() >= 6 && !nb.starts_with(b"NINV1\0") {
                eprintln!(
                    "W:stale ninv schema at {}.ninv (run `zincos b` to rebuild)",
                    idx_path.display()
                );
            }
        }
        let seeds = ninv_data
            .and_then(|buf| Graph::query_node_inv_bytes(buf, goal, fg.n_nodes()))
            .unwrap_or_else(|| bm25_fast_loc(&fg, goal));
        let has_graph_seeds = seeds.iter().any(|&x| x > 0.0);
        let exact_pids: Vec<usize> = if opts.exact {
            let exact_toks: Vec<&str> = goal
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|t| t.len() >= 2)
                .collect();
            if exact_toks.is_empty() {
                Vec::new()
            } else {
                let mut seen_pid = vec![false; fg.paths.len()];
                let mut pids = Vec::new();
                for i in 0..fg.n_nodes() {
                    if fg.kinds[i] == b'm' || fg.kinds[i] == b'F' {
                        continue;
                    }
                    if let Ok(name) = std::str::from_utf8(fg.names[i]) {
                        if exact_toks.iter().any(|t| name.eq_ignore_ascii_case(t)) {
                            let pid = fg.path_ids[i] as usize;
                            if !seen_pid[pid] {
                                seen_pid[pid] = true;
                                pids.push(pid);
                            }
                        }
                    }
                }
                pids
            }
        } else {
            Vec::new()
        };
        if !has_graph_seeds && body_ranked.is_empty() && exact_pids.is_empty() {
            return Ok("0hit\n".to_string());
        }
        let ranks = if has_graph_seeds {
            fg.ppr_forward_push(&seeds, 0.85)
        } else {
            vec![0.0f32; fg.n_nodes()]
        };
        let np = fg.paths.len();
        let mut p_ppr = vec![0.0f32; np];
        // Track top-3 BM25 scores per file directly in fixed arrays (zero Vec allocs!)
        let mut p_b1 = vec![0.0f32; np];
        let mut p_b2 = vec![0.0f32; np];
        let mut p_b3 = vec![0.0f32; np];
        for i in 0..fg.n_nodes() {
            if is_eff_noise_node(i) {
                continue;
            }
            let pid = fg.path_ids[i] as usize;
            let b = seeds[i];
            if b > 0.0 {
                if b > p_b1[pid] {
                    p_b3[pid] = p_b2[pid];
                    p_b2[pid] = p_b1[pid];
                    p_b1[pid] = b;
                } else if b > p_b2[pid] {
                    p_b3[pid] = p_b2[pid];
                    p_b2[pid] = b;
                } else if b > p_b3[pid] {
                    p_b3[pid] = b;
                }
            }
            let p = ranks[i];
            if p > p_ppr[pid] {
                p_ppr[pid] = p;
            }
        }
        let mut max_b = 1e-6f32;
        let mut max_p = 1e-6f32;
        let mut p_bm25 = vec![0.0f32; np];
        for pid in 0..np {
            if is_eff_noise_pid(pid) {
                continue;
            }
            let agg = p_b1[pid] + 0.25 * p_b2[pid] + 0.12 * p_b3[pid];
            p_bm25[pid] = agg;
            if agg > max_b {
                max_b = agg;
            }
            if p_ppr[pid] > max_p {
                max_p = p_ppr[pid];
            }
        }
        let mut graph_ranked: Vec<(&str, f32)> = Vec::with_capacity(np);
        for pid in 0..np {
            if is_eff_noise_pid(pid) {
                continue;
            }
            let b = p_bm25[pid];
            let p = p_ppr[pid];
            let score = if b > 0.0 {
                0.85 * (b / max_b) + 0.15 * (p / max_p)
            } else {
                0.08 * (p / max_p)
            };
            graph_ranked.push((fg.paths[pid], score));
        }
        graph_ranked.sort_unstable_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(b.0))
        });

        let ranked: Vec<(&str, f32)> = if !body_ranked.is_empty() {
            const RRF_K: f32 = 25.0;
            // H033: Query-length adaptive fusion + code-token density
            let density = code_token_density(goal);
            let q_words = goal.split_whitespace().count();
            let (len_g, len_b) = if q_words <= 25 {
                (0.12f32, -0.08f32)
            } else if q_words >= 150 {
                (-0.08f32, 0.12f32)
            } else {
                (0.0f32, 0.0f32)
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
                    *fused.entry(path.as_str()).or_insert(0.0) +=
                        w_body / (RRF_K + (i as f32) + 1.0);
                }
            }
            // H163 (LARGER, 2026): test -> production link transfer.
            // If `.inv` matches a test file (e.g. test_foo.py / bar_test.go), softly vote its prod peer.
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
                    for &p_str in &fg.paths {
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
            // Stage-2 score-aware fusion (clamped z-norm, alpha=0.65): preserves sharp .inv/.ninv/PPR
            // confidence peaks that pure rank-based RRF compresses, with zero extra I/O.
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
                    let p = fg.paths[pid];
                    if fused.contains_key(p) {
                        if p_bm25[pid] > 0.0 {
                            ninv_raw.insert(p, p_bm25[pid]);
                        }
                        if p_ppr[pid] > 0.0 {
                            ppr_raw.insert(p, p_ppr[pid]);
                        }
                    }
                }

                fn norm_clamped_z<'a>(
                    m: &crate::graph::FxHashMap<&'a str, f32>,
                ) -> crate::graph::FxHashMap<&'a str, f32> {
                    let mut out: crate::graph::FxHashMap<&'a str, f32> =
                        crate::graph::FxHashMap::default();
                    if m.is_empty() {
                        return out;
                    }
                    let cnt = m.len() as f32;
                    let mean = m.values().copied().sum::<f32>() / cnt;
                    let var = m.values().map(|&v| (v - mean) * (v - mean)).sum::<f32>() / cnt;
                    let sigma = var.sqrt();
                    if sigma < 1e-9 {
                        return out;
                    }
                    let mut max_z = 0.0f32;
                    for (&k, &v) in m {
                        let z = ((v - mean) / (sigma + 1e-9)).max(0.0);
                        if z > max_z {
                            max_z = z;
                        }
                        out.insert(k, z);
                    }
                    if max_z > 0.0 {
                        for v in out.values_mut() {
                            *v /= max_z;
                        }
                    }
                    out
                }

                let inv_n = norm_clamped_z(&inv_raw);
                let ninv_n = norm_clamped_z(&ninv_raw);
                let ppr_n = norm_clamped_z(&ppr_raw);

                let sharp_peak = inv_top2 > 0.0 && (inv_top1 / inv_top2) >= 1.5;
                let (w_inv, w_ninv, w_ppr) = if sharp_peak {
                    (0.65f32, 0.25f32, 0.10f32)
                } else {
                    (0.50f32, 0.35f32, 0.15f32)
                };

                let max_rrf = fused.values().copied().fold(0.0f32, f32::max);
                if max_rrf > 0.0 {
                    for (&path, score) in fused.iter_mut() {
                        let rrf_norm = *score / max_rrf;
                        let s_inv = *inv_n.get(path).unwrap_or(&0.0);
                        let s_ninv = *ninv_n.get(path).unwrap_or(&0.0);
                        let s_ppr = *ppr_n.get(path).unwrap_or(&0.0);
                        let chan = w_inv * s_inv + w_ninv * s_ninv + w_ppr * s_ppr;
                        *score = ALPHA * rrf_norm + (1.0 - ALPHA) * chan;
                    }
                }
            }
            // Traceback frames applied POST Stage-2 z-norm so innermost repo frame beats god-files.
            let tb_frames = extract_traceback_frames(goal);
            if !tb_frames.is_empty() {
                for &p_str in &fg.paths {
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
                        // H171 (Luxical-style): lightweight char 4-gram Jaccard vs basename for typos/stems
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
                                let g = &sb[i..i + 4];
                                if hb.windows(4).any(|w| w == g) {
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
            // H011/H012: adjacent bigram / phrase boost over paths & FastLocGraph symbol names (0 extra I/O)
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
                        // Zero-alloc fast bigram check: precompute active pid mask (~60 hits) and reuse byte buffer.
                        let mut active = vec![false; np];
                        for (pid, &path) in fg.paths.iter().enumerate() {
                            if !is_eff_noise_pid(pid) && fused.contains_key(path) {
                                active[pid] = true;
                            }
                        }
                        let pair_bytes: Vec<&[u8]> = pairs.iter().map(|s| s.as_bytes()).collect();
                        let mut matched = vec![false; np];
                        let mut low_buf: Vec<u8> = Vec::with_capacity(128);
                        for (pid, &path) in fg.paths.iter().enumerate() {
                            if !active[pid] {
                                continue;
                            }
                            low_buf.clear();
                            low_buf.extend(path.bytes().map(|b| b.to_ascii_lowercase()));
                            if pair_bytes
                                .iter()
                                .any(|p| low_buf.windows(p.len()).any(|w| w == *p))
                            {
                                matched[pid] = true;
                            }
                        }
                        for ni in 0..fg.n_nodes() {
                            let pid = fg.path_ids[ni] as usize;
                            if !active[pid] || matched[pid] {
                                continue;
                            }
                            let nb = fg.names[ni];
                            if nb.len() < 7 {
                                continue;
                            }
                            low_buf.clear();
                            low_buf.extend(nb.iter().map(|b| b.to_ascii_lowercase()));
                            if pair_bytes
                                .iter()
                                .any(|p| low_buf.windows(p.len()).any(|w| w == *p))
                            {
                                matched[pid] = true;
                            }
                        }
                        for (pid, &m) in matched.iter().enumerate() {
                            if m {
                                if let Some(sc) = fused.get_mut(fg.paths[pid]) {
                                    *sc += 0.05;
                                }
                            }
                        }
                    }
                }
            }
            // DQP consensus boost: files ranked top-5 by the compact head probe
            // (24 word tokens) in .inv/.ninv get a small boost — restores the
            // sharp top-1 of curated short queries on top of full-text recall.
            {
                const PROBE_W: f32 = 0.15;
                const PROBE_TOP: usize = 5;
                let probe = head_probe(goal);
                if !probe.is_empty() {
                    let mut probe_paths: Vec<&str> = Vec::with_capacity(2 * PROBE_TOP);
                    let body_probe = match inv_data {
                        Some(buf) => crate::intel::query_inv_bm25_bytes(buf, &probe, PROBE_TOP),
                        None => Vec::new(),
                    };
                    for (p, _) in body_probe.iter() {
                        if !is_eff_noise_path(p) && !probe_paths.contains(&p.as_str()) {
                            probe_paths.push(p.as_str());
                        }
                    }
                    let seeds_p = ninv_data
                        .and_then(|buf| Graph::query_node_inv_bytes(buf, &probe, fg.n_nodes()))
                        .unwrap_or_else(|| bm25_fast_loc(&fg, &probe));
                    if seeds_p.iter().any(|&x| x > 0.0) {
                        let mut idxs: Vec<usize> = (0..fg.n_nodes())
                            .filter(|&i| seeds_p[i] > 0.0 && !is_eff_noise_node(i))
                            .collect();
                        idxs.sort_unstable_by(|&a, &b| {
                            seeds_p[b]
                                .partial_cmp(&seeds_p[a])
                                .unwrap_or(std::cmp::Ordering::Equal)
                                .then_with(|| a.cmp(&b))
                        });
                        for &ni in idxs.iter() {
                            if seeds_p[ni] <= 0.0 || is_eff_noise_node(ni) {
                                continue;
                            }
                            let p = fg.paths[fg.path_ids[ni] as usize];
                            if !is_eff_noise_path(p) && !probe_paths.contains(&p) {
                                probe_paths.push(p);
                            }
                            if probe_paths.len() >= 2 * PROBE_TOP {
                                break;
                            }
                        }
                    }
                    for (path, score) in fused.iter_mut() {
                        if probe_paths.contains(path) {
                            *score += PROBE_W;
                        }
                    }
                }
                // H027: Title-anchored probe (first non-empty line, max 200 bytes) adds +0.04 consensus
                // when distinct from head_probe on multi-line issues/PRs.
                if let Some(title) = goal.lines().map(str::trim).find(|l| l.len() >= 12) {
                    let t_slice: String = title.chars().take(200).collect();
                    if t_slice.len() + 20 < goal.len() {
                        if let Some(buf) = inv_data {
                            let title_hits = crate::intel::query_inv_bm25_bytes(buf, &t_slice, 5);
                            for (tp, _) in title_hits {
                                if !is_eff_noise_path(&tp) {
                                    if let Some(sc) = fused.get_mut(tp.as_str()) {
                                        *sc += 0.06;
                                    }
                                }
                            }
                        }
                    }
                }
                // H168 (BoatSE): Entity-only probe — code identifiers/flags/backticks separated from prose (+0.05).
                if let Some(buf) = inv_data {
                    let mut ent: Vec<&str> = Vec::new();
                    for raw in
                        goal.split(|c: char| c.is_whitespace() || "`'\"(),;:[]{}<>".contains(c))
                    {
                        let tok = raw.trim_matches(|c: char| c == '.' || c == '#');
                        if tok.len() < 4 || tok.len() > 64 {
                            continue;
                        }
                        let has_upper_mid = tok.bytes().skip(1).any(|b| b.is_ascii_uppercase());
                        if (tok.contains('_')
                            || tok.starts_with("--")
                            || has_upper_mid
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
                        let ent_q = ent.join(" ");
                        for (ep, _) in crate::intel::query_inv_bm25_bytes(buf, &ent_q, 5) {
                            if !is_eff_noise_path(&ep) {
                                if let Some(sc) = fused.get_mut(ep.as_str()) {
                                    *sc += 0.08;
                                }
                            }
                        }
                    }
                    // H167 (IQLoc) + H172: reuse single tokenized goal map for top-10 IDF query reduction.
                    if goal.split_whitespace().count() >= 40 {
                        let q_map = crate::intel::weighted_query_tokens_pub(goal);
                        let top_idf = crate::intel::query_top_idf_terms_map(buf, &q_map, 10);
                        if top_idf.len() >= 3 {
                            let idf_q = top_idf.join(" ");
                            for (ip, _) in crate::intel::query_inv_bm25_bytes(buf, &idf_q, 5) {
                                if !is_eff_noise_path(&ip) {
                                    if let Some(sc) = fused.get_mut(ip.as_str()) {
                                        *sc += 0.04;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            for &pid in &exact_pids {
                *fused.entry(fg.paths[pid]).or_insert(0.0) += 2.0;
            }
            let mut v: Vec<(&str, f32)> = fused.into_iter().collect();
            v.sort_unstable_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(b.0))
            });
            // H073+H076+H084: subtle co-change & commit-message boost from cached `idx.hist`.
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
            // Stage-3 soft 1-hop CSR boost with H162 LARGER active-set confidence gating:
            // only expand neighborhood when top anchor confidence is strong (>= 0.70).
            const HOP_W: f32 = 0.05;
            if v.len() > 5 && v[0].1 >= 0.70 {
                let mut pid_of: crate::graph::FxHashMap<&str, usize> =
                    crate::graph::FxHashMap::default();
                for (pid, &p) in fg.paths.iter().enumerate() {
                    pid_of.insert(p, pid);
                }
                let mut top3_pid = vec![false; np];
                for &(p, _) in v.iter().take(3) {
                    if let Some(&pid) = pid_of.get(p) {
                        top3_pid[pid] = true;
                    }
                }
                let mut nbr_of_top3 = vec![0u8; np];
                for &(p, _) in v.iter().take(3) {
                    if let Some(&tpid) = pid_of.get(p) {
                        let mut seen_dst = vec![false; np];
                        for u in 0..fg.n_nodes() {
                            if fg.path_ids[u] as usize != tpid {
                                continue;
                            }
                            let os = fg.out_off[u] as usize;
                            let oe = fg.out_off[u + 1] as usize;
                            for &dst in &fg.out_dst[os..oe] {
                                let dp = fg.path_ids[dst as usize] as usize;
                                if !top3_pid[dp] && !seen_dst[dp] {
                                    seen_dst[dp] = true;
                                    nbr_of_top3[dp] = nbr_of_top3[dp].saturating_add(1);
                                }
                            }
                            let is = fg.in_off[u] as usize;
                            let ie = fg.in_off[u + 1] as usize;
                            for &src in &fg.in_dst[is..ie] {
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
                for (p, sc) in v.iter_mut().skip(5).take(25) {
                    if let Some(&pid) = pid_of.get(*p) {
                        let has_lex = p_bm25[pid] > 0.0 || *inv_has.get(*p).unwrap_or(&false);
                        // H034: co-import/co-neighbor consensus (>=2 of top-3 link to this candidate).
                        if nbr_of_top3[pid] >= 2 {
                            *sc += 0.03 * top3_ref;
                            changed = true;
                        }
                        if has_lex && nbr_of_top3[pid] >= 1 {
                            *sc += HOP_W * top3_ref;
                            changed = true;
                        }
                    }
                }
                if changed {
                    v.sort_unstable_by(|a, b| {
                        b.1.partial_cmp(&a.1)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then_with(|| a.0.cmp(b.0))
                    });
                }
            }
            v
        } else if !exact_pids.is_empty() {
            let mut gmap: crate::graph::FxHashMap<&str, f32> = graph_ranked.into_iter().collect();
            for &pid in &exact_pids {
                *gmap.entry(fg.paths[pid]).or_insert(0.0) += 2.0;
            }
            let mut v: Vec<(&str, f32)> = gmap.into_iter().collect();
            v.sort_unstable_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(b.0))
            });
            v
        } else {
            graph_ranked
        };
        let Some(&(_, top_score)) = ranked.first() else {
            return Ok("0hit\n".to_string());
        };
        // Cascade confidence — intrinsic signals from the final score
        // distribution (no gold knowledge): top score, peak ratio (top1/top2),
        // top-1 share of top-5 mass, and near-peak crowd count (within 80%).
        let second_score = ranked.get(1).map(|&(_, s)| s).unwrap_or(0.0);
        let peak_ratio = if ranked.len() >= 2 {
            top_score / (second_score + 1e-9)
        } else {
            999.0
        };
        let top5_mass: f32 = ranked.iter().take(5).map(|&(_, s)| s).sum();
        let share = top_score / (top5_mass + 1e-9);
        let near = ranked
            .iter()
            .take(20)
            .filter(|&&(_, s)| s >= top_score * 0.8)
            .count();
        let cascade_thresh = opts.casc_thresh.unwrap_or(0.96);
        let cascaded = opts.cascade.is_some() && top_score < cascade_thresh;
        let eff_limit = if cascaded {
            opts.cascade.unwrap()
        } else {
            limit
        };
        let cap = opts.cascade.map_or(20, |k2| k2.max(20)).min(200);
        let conf_line = if opts.conf {
            format!("zconf={top_score:.4}:{peak_ratio:.4}:{share:.4}:{near}\n")
        } else {
            String::new()
        };
        let mut seen_set: HashSet<String> = HashSet::new();
        if let Some(ref sp) = opts.seen_path {
            if let Ok(raw) = fs::read_to_string(sp) {
                for l in raw.lines() {
                    let t = l.trim();
                    if !t.is_empty() {
                        seen_set.insert(t.to_string());
                    }
                }
            }
        }
        let cutoff = top_score * if opts.exact { 0.05 } else { 0.15 };
        let top_paths: Vec<&str> = ranked
            .into_iter()
            .filter(|(p, _)| !seen_set.contains(*p))
            .take(eff_limit.clamp(1, cap))
            .take_while(|&(_, s)| s >= cutoff)
            .map(|(p, _)| p)
            .collect();
        if let Some(ref sp) = opts.seen_path {
            for p in &top_paths {
                seen_set.insert((*p).to_string());
            }
            let mut all: Vec<String> = seen_set.into_iter().collect();
            all.sort();
            let _ = fs::write(sp, all.join("\n"));
        }
        let mut out = String::new();
        out.push_str(&conf_line);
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
                opts.conf,
                cascade_thresh,
                &fg.paths,
                &fg.kinds,
                &fg.path_ids,
                &fg.lines,
                &fg.names,
            );
        }
        return Ok(out);
    }

    // Legacy Z2 text format fallback
    let g = Graph::load(idx_path).map_err(|e| format!("load:{e}"))?;
    let seeds = bm25_scores(&g, goal);
    let has_graph_seeds = seeds.iter().any(|&x| x > 0.0);
    if !has_graph_seeds && body_ranked.is_empty() {
        return Ok("0hit\n".to_string());
    }
    let ranks = if has_graph_seeds {
        g.pagerank_seeded(16, 0.85, Some(&seeds))
    } else {
        vec![0.0f32; g.nodes.len()]
    };
    let mut file_b_scores: crate::graph::FxHashMap<&str, Vec<f32>> =
        crate::graph::FxHashMap::default();
    let mut file_ppr: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
    let mut file_syms: BTreeMap<&str, Vec<(u32, char, &str)>> = BTreeMap::new();
    for node in &g.nodes {
        let node_noise = if allow_tests {
            node.kind == Kind::Heading || Graph::is_non_test_noise(&node.path)
        } else {
            g.is_noise_node(node.id)
        };
        if node_noise {
            continue;
        }
        let p_str = node.path.as_str();
        let b = seeds[node.id as usize];
        if b > 0.0 {
            file_b_scores.entry(p_str).or_default().push(b);
        }
        let p = ranks[node.id as usize];
        if let Some(ep) = file_ppr.get_mut(p_str) {
            if p > *ep {
                *ep = p;
            }
        } else {
            file_ppr.insert(p_str, p);
        }
        if !coarse && node.kind != Kind::File {
            file_syms.entry(p_str).or_default().push((
                node.line,
                node.kind.as_char(),
                node.name.as_str(),
            ));
        }
    }
    // Bounded per-file BM25 aggregation: max hit + damped top-2 extras.
    let mut file_bm25: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
    for (path, mut bs) in file_b_scores {
        bs.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
        let mut agg = bs[0];
        if let Some(&b2) = bs.get(1) {
            agg += 0.25 * b2;
        }
        if let Some(&b3) = bs.get(2) {
            agg += 0.12 * b3;
        }
        file_bm25.insert(path, agg);
    }
    // Graph+symbol ranking (legacy hybrid score)
    let max_b = file_bm25.values().copied().fold(0.0f32, f32::max).max(1e-6);
    let max_p = file_ppr.values().copied().fold(0.0f32, f32::max).max(1e-6);
    let mut graph_ranked: Vec<(&str, f32)> = file_ppr
        .into_iter()
        .map(|(path, p)| {
            let b = *file_bm25.get(path).unwrap_or(&0.0);
            let score = if b > 0.0 {
                0.85 * (b / max_b) + 0.15 * (p / max_p)
            } else {
                0.08 * (p / max_p)
            };
            (path, score)
        })
        .collect();
    graph_ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

    // Reciprocal Rank Fusion (Cormack et al., 2009) when `{idx}.inv` is available
    let ranked: Vec<(&str, f32)> = if !body_ranked.is_empty() {
        const RRF_K: f32 = 40.0;
        let mut fused: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
        for (i, &(path, s)) in graph_ranked.iter().take(60).enumerate() {
            if s > 0.0 {
                *fused.entry(path).or_insert(0.0) += 1.0 / (RRF_K + (i as f32) + 1.0);
            }
        }
        for (i, (path, _)) in body_ranked.iter().enumerate() {
            if !is_eff_noise_path(path) {
                *fused.entry(path.as_str()).or_insert(0.0) += 1.05 / (RRF_K + (i as f32) + 1.0);
            }
        }
        // Mild literal path/stem boost (BugLocator-style) for files explicitly named in goal
        let hints = literal_hints(goal);
        if !hints.is_empty() {
            for (path, score) in fused.iter_mut() {
                let low = path.to_lowercase();
                let fname = low.rsplit('/').next().unwrap_or(low.as_str());
                let stem = fname.split('.').next().unwrap_or(fname);
                let exact = hints.iter().any(|h| {
                    (h.contains('/') && low.ends_with(h.as_str()))
                        || (h.contains('.') && fname == h.as_str())
                        || (stem.len() >= 5
                            && stem != "__init__"
                            && stem != "index"
                            && stem == h.as_str())
                });
                if exact {
                    *score += 0.012;
                }
            }
        }
        let mut v: Vec<(&str, f32)> = fused.into_iter().collect();
        v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        v
    } else {
        graph_ranked
    };
    let Some(&(_, top_score)) = ranked.first() else {
        return Ok("0hit\n".to_string());
    };
    let cutoff = top_score * if opts.exact { 0.05 } else { 0.15 };
    let mut out = String::new();
    for (path, score) in ranked.into_iter().take(limit.clamp(1, 20)) {
        if score < cutoff && !out.is_empty() {
            break;
        }
        if coarse {
            out.push_str(&format!("{path}\n"));
        } else if let Some(syms) = file_syms.get_mut(path) {
            syms.sort_by_key(|x| x.0);
            let list: Vec<String> = syms
                .iter()
                .take(5)
                .map(|(ln, k, n)| format!("{k}:{n}@{ln}"))
                .collect();
            out.push_str(&format!("{path} -> {}\n", list.join(", ")));
        } else {
            out.push_str(&format!("{path}\n"));
        }
    }
    Ok(out)
}
