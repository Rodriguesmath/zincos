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
/// Below this calibrated probability the fine answer says it is unsure, and the brief
/// widens to three candidates. It is a probability and not a score on purpose, and it fires
/// *in addition to* [`CASCADE_THRESH`] rather than instead of it: the estimate needs a
/// margin to say anything, and the answers without one are the stale-index ones.
///
/// The marker used to fire on `top < 0.96`, which looks at the absolute score and ignores
/// the margin the same fit uses: over the 2197 answerable queries, **613 (27.9%)** are
/// called confident by that rule while the estimate puts them at `p < 0.5`, and the top
/// candidate is wrong on **63.0%** of those. Firing on `p` instead moves the group from
/// 245 queries (11.2%) to 856 (39.0%), and the group stays the group the advice needs:
/// anchor@1 `33.41%`, anchor@3 `62.50%`, anchor@10 `80.37%`, so "read ranks 2-10" is still
/// right by `2.4x`. The brief's widening follows the same number: on this group one
/// sliced body holds the edit `11.10%` of the time, two `17.87%`, three `20.91%`.
///
/// Reproduce with `bench_out/low_conf_trigger.py`.
pub(super) const LOW_CONF_P: f32 = 0.5;

/// Below this top score the fine answer says so and the brief widens. Named because the
/// threshold was repeated at each call site and the JSON surface has to apply the same
/// rule the text surface prints -- two spellings of one number drift into two answers.
pub(super) const CASCADE_THRESH: f32 = 0.96;
pub(super) const HINT_EXACT: f32 = 0.18;
/// Score awarded to a near-miss path (4-gram Jaccard, then substring).
pub(super) const HINT_NEAR: f32 = 0.04;
/// Jaccard threshold on character 4-grams that counts as a near-miss.
pub(super) const HINT_JACCARD: f32 = 0.45;
/// How many ranked symbols a candidate contributes to the fine answer — the only knob
/// that trades tokens for the thing an agent acts on, the edit anchor. Measured on the
/// 2197 answerable SWE-bench queries, anchor in the first file / in the list:
///
/// The `first` column is the whole delivered list of the top candidate covering a hunk,
/// not one body: with five names in hand, *some* of them covering is the easy claim. The
/// one body `brief` prints covers `19.53%`, so the picker — not this cap — owns that gap.
///
/// | cap | first | list | tokens | tokens per anchor point past the previous row |
/// | --: | ----: | ---: | -----: | ---------------------------------------------: |
/// | 2   | 49.84% | 77.56% | 192 | — |
/// | 3   | 53.30% | 82.25% | 248 | 16 |
/// | 5   | 55.71% | 85.94% | 357 | 45 |
/// | 10  | 57.40% | 88.03% | 612 | 151 |
/// | 20  | 58.12% | 89.26% | 1054 | 614 |
/// | 40  | 58.22% | 89.49% | 1735 | 6810 |
///
/// Five is where the curve turns: past it each point of anchor coverage costs three to
/// four times what it did before, and the tail rows are symbol names an agent has to
/// read and discard. The evidence is that this number is a knee and not a preference,
/// not that 5 is optimal for every repo — a symbol-dense language moves it.
pub(super) const FINE_SYMBOLS_PER_PATH: usize = 5;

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

/// Probability that the first delivered candidate contains the edited lines.
///
/// `top_score` and the margin over rank 2 are both monotone in whether the answer is
/// right, but a raw score is not a probability: `1.12` reads as "high" and is right
/// half the time. This maps the pair onto the measured hit rate, so a caller can
/// decide whether to trust the first file or spend a token on `zincos g`.
///
/// Fitted by logistic regression on SWE-bench Full (`n=2197` answerable queries,
/// 8 training repos) and validated on the 4 held-out repos (`n=469`): reliability is
/// monotone across the full range and expected calibration error is `4.9pp`
/// out-of-sample (`2.7pp` in-sample). Predicted `0.30` observes `26.6%`; predicted
/// `0.84` observes `81.6%`. Reproduce with `bench_out/anchor_calibration.py`.
///
/// Scope: fitted on Python repositories, where the module conventions are the ones
/// that produced these scores. It is a calibration, not a law -- a language with a
/// different file-to-symbol ratio will move it, which is why the number is reported
/// rather than used to make decisions for the caller.
pub(super) fn anchor_confidence(top_score: f32, peak_ratio: f32) -> f32 {
    let logit = 2.7602 * top_score + 1.7706 * peak_ratio - 5.3686;
    1.0 / (1.0 + (-logit).exp())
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The estimate is only useful if it moves with the evidence and stays a
    /// probability; a regression here silently turns the marker into decoration.
    #[test]
    fn anchor_confidence_is_monotone_and_bounded() {
        let peak = 1.2;
        let mut previous = 0.0f32;
        for step in 0..=20 {
            let top = 0.4 + 0.1 * step as f32;
            let p = anchor_confidence(top, peak);
            assert!((0.0..=1.0).contains(&p), "p={p} out of range at top={top}");
            assert!(p > previous, "not monotone in top_score at top={top}");
            previous = p;
        }
        let mut previous = 0.0f32;
        for step in 0..=20 {
            let peak = 0.5 + 0.1 * step as f32;
            let p = anchor_confidence(1.2, peak);
            assert!(p > previous, "not monotone in peak_ratio at peak={peak}");
            previous = p;
        }
    }

    /// Pinned to the fit, so a coefficient edit has to be a deliberate edit.
    /// The contour `2.7602 * top + 1.7706 * peak = 5.3686` is where the estimate says
    /// a coin flip, which is the line a caller's "trust the first file" decision sits on.
    #[test]
    fn anchor_confidence_matches_the_fitted_contour() {
        let boundary_top = (5.3686 - 1.7706) / 2.7602;
        assert!((anchor_confidence(boundary_top, 1.0) - 0.5).abs() < 0.01);
        assert!((anchor_confidence(1.5, 1.6) - 0.833).abs() < 0.01);
        assert!((anchor_confidence(0.9, 1.0) - 0.247).abs() < 0.01);
    }

    /// A single-candidate answer has no margin to speak of, and the engine spells that
    /// as `peak = 999.0`; the estimate must saturate instead of producing NaN.
    #[test]
    fn anchor_confidence_saturates_when_there_is_no_second_candidate() {
        let p = anchor_confidence(1.0, 999.0);
        assert!(p.is_finite() && p > 0.99, "got {p}");
    }
}
