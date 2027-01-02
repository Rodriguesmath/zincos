//! Ranking policy shared by the two `loc` backends.
//!
//! `disk.rs` (mmap, borrowed views, varint decode) and `ram.rs` (owned arrays, no
//! varint) differ only in how they read the index. Everything that happens to a score
//! *after* it is read has to be identical, or `zincos loc` and `serve`/`mcp` answer the
//! same query differently. `tests/loc_parity.rs` catches that drift; this module makes
//! the four stages below impossible to drift in the first place, and keeps every tuned
//! constant in one place instead of two.
//!
//! The stages, in the order both callers apply them:
//!
//! 1. [`blend_stage2`] — score-aware fusion: clamped z-norm of each channel, blended
//!    against the rank-based RRF score with [`ALPHA`].
//! 2. [`apply_traceback_frames`] — a frame named in the issue's stack trace outranks
//!    god-files.
//! 3. [`apply_literal_hints`] — a path the issue names verbatim wins, then typo/stem
//!    similarity.

use crate::graph::FxHashMap;

/// Rank-fusion constant: a candidate at rank `r` contributes `1 / (RRF_K + r)`.
pub(super) const RRF_K: f32 = 25.0;
/// How many graph-channel candidates enter the fusion.
pub(super) const RRF_GRAPH_DEPTH: usize = 60;
/// Soft vote a matched test file gives its production peer.
pub(super) const PROD_VOTE: f32 = 0.04;
/// Weight of the rank-based RRF channel against the score-aware channel.
pub(super) const ALPHA: f32 = 0.30;
/// `inv` top-1/top-2 ratio above which the sharp-peak channel weights apply.
pub(super) const SHARP_PEAK_RATIO: f32 = 1.5;
/// Channel weights when one file holds a sharp `inv` peak.
pub(super) const W_SHARP: (f32, f32, f32) = (0.65, 0.25, 0.10);
/// Channel weights for a flat `inv` distribution.
pub(super) const W_FLAT: (f32, f32, f32) = (0.50, 0.35, 0.15);
/// Score awarded to a path the issue names verbatim.
pub(super) const HINT_EXACT: f32 = 0.18;
/// Score awarded to a near-miss path (4-gram Jaccard, then substring).
pub(super) const HINT_NEAR: f32 = 0.04;
/// Jaccard threshold on character 4-grams that counts as a near-miss.
pub(super) const HINT_JACCARD: f32 = 0.45;

/// Clamped, max-normalised z-score of one channel. Returns an empty map when the
/// channel is empty or has no spread, so callers can look up any key safely.
pub(super) fn norm_clamped_z<'a>(m: &FxHashMap<&'a str, f32>) -> FxHashMap<&'a str, f32> {
    let mut out: FxHashMap<&'a str, f32> = FxHashMap::default();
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

/// Fuses the three score channels into `fused`, in place.
///
/// `fused` arrives holding the rank-based RRF score; this rewrites each entry to
/// `ALPHA * rrf_norm + (1 - ALPHA) * channels`. `inv_top1`/`inv_top2` are the two best
/// raw `inv` scores, used to decide whether the distribution has a sharp peak.
pub(super) fn blend_stage2<'a>(
    fused: &mut FxHashMap<&'a str, f32>,
    inv_raw: &FxHashMap<&'a str, f32>,
    ninv_raw: &FxHashMap<&'a str, f32>,
    ppr_raw: &FxHashMap<&'a str, f32>,
    inv_top1: f32,
    inv_top2: f32,
) {
    let inv_n = norm_clamped_z(inv_raw);
    let ninv_n = norm_clamped_z(ninv_raw);
    let ppr_n = norm_clamped_z(ppr_raw);
    let (w_inv, w_ninv, w_ppr) = if inv_top2 > 0.0 && (inv_top1 / inv_top2) >= SHARP_PEAK_RATIO {
        W_SHARP
    } else {
        W_FLAT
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

/// Boosts the paths named in the issue's stack trace. Applied after the z-norm stage so
/// the innermost repository frame beats god-files.
pub(super) fn apply_traceback_frames<'a, P, F>(
    fused: &mut FxHashMap<&'a str, f32>,
    paths: &'a [P],
    is_noise: &F,
    goal: &str,
) where
    P: AsRef<str>,
    F: Fn(&str) -> bool + ?Sized,
{
    let tb_frames = super::extract_traceback_frames(goal);
    if tb_frames.is_empty() {
        return;
    }
    for p in paths {
        let p_str = p.as_ref();
        if is_noise(p_str) {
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

/// Boosts a path the issue names verbatim, then one that shares a stem with it.
pub(super) fn apply_literal_hints(fused: &mut FxHashMap<&str, f32>, goal: &str) {
    let hints = super::literal_hints(goal);
    if hints.is_empty() {
        return;
    }
    for (path, score) in fused.iter_mut() {
        let low = path.to_lowercase();
        let (parent, fname) = low.rsplit_once('/').unwrap_or(("", low.as_str()));
        let stem = fname.split('.').next().unwrap_or(fname);
        // `pkg/__init__.py` and friends name their package, not a file.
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
            *score += HINT_EXACT;
        } else if eff_stem.len() >= 5 && eff_stem.is_ascii() {
            // H171 (Luxical-style): character 4-gram Jaccard against the basename, for
            // typos and stem variants the exact match above misses.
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
                union > 0 && (inter as f32 / union as f32) >= HINT_JACCARD
            });
            if hit4 {
                *score += HINT_NEAR;
            } else {
                let sub_hit = hints.iter().any(|h| {
                    h.len() >= 6
                        && !h.contains('/')
                        && !h.contains('.')
                        && (eff_stem.contains(h.as_str()) || h.contains(eff_stem))
                });
                if sub_hit {
                    *score += HINT_NEAR;
                }
            }
        }
    }
}

/// One output line for `loc`, optionally carrying the fused score.
///
/// The score is opt-in because it is an internal unit, not a probability: `0.42`
/// means nothing to a caller that cannot compare it against another index. What it
/// does mean is the *margin* between rank 1 and rank 2, which is the difference
/// between "read this file" and "read these three" — the decision an agent actually
/// has to make, and the one a bare ranked list gives it no way to make.
pub(super) fn push_ranked_line(out: &mut String, path: &str, score: f32, with_scores: bool) {
    out.push_str(path);
    if with_scores {
        out.push('\t');
        out.push_str(&format!("{score:.4}"));
    }
    out.push('\n');
}

/// Reciprocal-rank fusion of the graph and body channels, plus the test -> production
/// vote. Returns the per-path `fused` map that [`blend_stage2`] then rewrites.
///
/// Both backends feed this the same data: a graph channel ranked by BM25-over-symbols
/// and PPR, and a body channel ranked over the inverted index.
pub(super) fn rrf_fuse<'a, P, F>(
    graph_ranked: &'a [(&'a str, f32)],
    body_ranked: &'a [(String, f32)],
    paths: &'a [P],
    is_noise_body: &F,
    allow_tests: bool,
    goal: &str,
) -> FxHashMap<&'a str, f32>
where
    P: AsRef<str>,
    F: Fn(&str) -> bool + ?Sized,
{
    let mut fused: FxHashMap<&'a str, f32> = FxHashMap::default();
    // H033: query-length adaptive fusion + code-token density.
    let density = super::code_token_density(goal);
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
    for (i, &(path, s)) in graph_ranked.iter().take(RRF_GRAPH_DEPTH).enumerate() {
        if s > 0.0 {
            *fused.entry(path).or_insert(0.0) += w_graph / (RRF_K + (i as f32) + 1.0);
        }
    }
    for (i, (path, _)) in body_ranked.iter().enumerate() {
        if !is_noise_body(path) {
            *fused.entry(path.as_str()).or_insert(0.0) += w_body / (RRF_K + (i as f32) + 1.0);
        }
    }
    apply_test_to_prod_vote(&mut fused, body_ranked, paths, allow_tests);
    fused
}

/// H163 (LARGER, 2026): a matched test file (`test_foo.py`, `bar_test.go`,
/// `baz_test.rs`) softly votes for its production peer.
fn apply_test_to_prod_vote<'a, P>(
    fused: &mut FxHashMap<&'a str, f32>,
    body_ranked: &'a [(String, f32)],
    paths: &'a [P],
    allow_tests: bool,
) where
    P: AsRef<str>,
{
    if allow_tests {
        return;
    }
    let mut prod_votes: Vec<String> = Vec::new();
    for (path, _) in body_ranked.iter().take(20) {
        if !crate::graph::Graph::is_noise_path(path) {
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
    if prod_votes.is_empty() {
        return;
    }
    for p in paths {
        let p_str = p.as_ref();
        if crate::graph::Graph::is_noise_path(p_str) {
            continue;
        }
        let fname = p_str.rsplit('/').next().unwrap_or(p_str);
        let pstem = fname
            .split('.')
            .next()
            .unwrap_or(fname)
            .to_ascii_lowercase();
        if prod_votes.iter().any(|s| s == &pstem) {
            *fused.entry(p_str).or_insert(0.0) += PROD_VOTE;
        }
    }
}
