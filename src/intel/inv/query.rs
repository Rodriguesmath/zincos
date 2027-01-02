use super::flat::query_inv_bm25_bytes;
use crate::dsl::split_ident_tokens;
use std::fs;
use std::path::Path;

/// BM25F field detector (H002/H008): declarations/signatures and error/exception lines.
pub(crate) fn is_weighted_inv_line(line: &[u8]) -> bool {
    let mut i = 0;
    while i < line.len() && (line[i] == b' ' || line[i] == b'\t') {
        i += 1;
    }
    let t = &line[i..];
    if t.is_empty() {
        return false;
    }
    let starts_any = [
        b"def ".as_slice(),
        b"async def ",
        b"class ",
        b"fn ",
        b"pub fn ",
        b"pub(crate) fn ",
        b"struct ",
        b"pub struct ",
        b"trait ",
        b"pub trait ",
        b"enum ",
        b"pub enum ",
        b"func ",
        b"type ",
        b"export ",
        b"interface ",
        b"raise ",
        b"throw ",
        b"panic!",
    ];
    if starts_any.iter().any(|p| t.starts_with(p)) {
        return true;
    }
    t.windows(6).any(|w| w == b"Error(") || t.windows(4).any(|w| w == b"Err(")
}

/// Query binary `ZINV2` with O(log T) binary search per query token + delta-varint decode.
#[allow(dead_code)]
pub fn query_inv_bm25(inv_path: &Path, query: &str, limit: usize) -> Vec<(String, f32)> {
    let Ok(data) = fs::read(inv_path) else {
        return Vec::new();
    };
    query_inv_bm25_bytes(&data, query, limit)
}

/// H025: filter generic issue-template verbs/boilerplate that pollute BM25 queries.
pub(crate) fn is_issue_template_stop(t: &str) -> bool {
    matches!(
        t,
        "expected"
            | "actual"
            | "reproduce"
            | "reproduction"
            | "steps"
            | "please"
            | "should"
            | "currently"
            | "behavior"
            | "behaviour"
            | "describe"
            | "environment"
            | "version"
            | "versions"
            | "python"
            | "issue"
            | "thanks"
            | "hello"
            | "would"
            | "could"
            | "following"
            | "example"
            | "doesn"
            | "don"
            | "isn"
            | "won"
            | "can"
            | "got"
            | "want"
    )
}

/// H014: minimal English stemmer used only as DF=0 fallback so exact identifiers stay untouched.
pub(crate) fn light_en_stem(t: &str) -> Option<String> {
    if t.len() < 5 || !t.is_ascii() || t.contains('_') {
        return None;
    }
    let s = if let Some(b) = t.strip_suffix("ies") {
        format!("{b}y")
    } else if let Some(b) = t.strip_suffix("ing") {
        if b.len() >= 3 {
            b.to_string()
        } else {
            return None;
        }
    } else if let Some(b) = t.strip_suffix("ed") {
        if b.len() >= 3 {
            b.to_string()
        } else {
            return None;
        }
    } else if let Some(b) = t.strip_suffix("es") {
        if b.len() >= 3 {
            b.to_string()
        } else {
            return None;
        }
    } else {
        let b = t.strip_suffix('s')?;
        if b.len() >= 4 && !t.ends_with("ss") {
            b.to_string()
        } else {
            return None;
        }
    };
    if s.len() >= 3 {
        Some(s)
    } else {
        None
    }
}

/// True 3-field BM25F (Robertson et al., CIKM 2004) over `ZINV3` binary inverted index.
/// Independent length normalization `b_f` and field weights `w_f` for body, sym/error, and path.
/// Coord factor disabled (validated on SWE-bench 645 hold-out +0.0038 MRR and gate300 +0.0024 MRR).
pub(crate) fn query_inv_bm25f_zinv3(
    data: &[u8],
    q_counts: &crate::graph::FxHashMap<String, f32>,
    limit: usize,
) -> Vec<(String, f32)> {
    use crate::graph::read_varint;
    let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
    let n_files = u32_at(6) as usize;
    let avg_b = f32::from_le_bytes(data[10..14].try_into().unwrap()).max(1.0);
    let avg_s = f32::from_le_bytes(data[14..18].try_into().unwrap()).max(1.0);
    let avg_p = f32::from_le_bytes(data[18..22].try_into().unwrap()).max(1.0);
    let n_terms = u32_at(22) as usize;
    let files_off = u32_at(26) as usize;
    let tdir_off = u32_at(30) as usize;
    let terms_off = u32_at(34) as usize;
    if n_files == 0 || n_terms == 0 {
        return Vec::new();
    }

    let mut f_dlb: Vec<f32> = Vec::with_capacity(n_files);
    let mut f_dls: Vec<f32> = Vec::with_capacity(n_files);
    let mut f_dlp: Vec<f32> = Vec::with_capacity(n_files);
    let mut f_pos: Vec<(usize, usize)> = Vec::with_capacity(n_files);
    let mut cur = files_off;
    for _ in 0..n_files {
        if cur + 10 > data.len() {
            break;
        }
        let db = u32_at(cur) as f32;
        let ds = u16::from_le_bytes(data[cur + 4..cur + 6].try_into().unwrap()) as f32;
        let dp = u16::from_le_bytes(data[cur + 6..cur + 8].try_into().unwrap()) as f32;
        let plen = u16::from_le_bytes(data[cur + 8..cur + 10].try_into().unwrap()) as usize;
        cur += 10;
        f_dlb.push(db);
        f_dls.push(ds);
        f_dlp.push(dp);
        f_pos.push((cur, plen));
        cur += plen;
    }

    let last_t_off = terms_off + u32_at(tdir_off + (n_terms - 1) * 4) as usize;
    let last_tlen = data[last_t_off] as usize;
    let postings_base = last_t_off + 1 + last_tlen + 12;

    let mut scores = vec![0.0f32; n_files];
    let n_f = n_files as f32;

    // BM25F field hyperparameters (path > sym/error > body)
    const K1: f32 = 1.2;
    const W_B: f32 = 1.0;
    const B_B: f32 = 0.75;
    const W_S: f32 = 2.2;
    const B_S: f32 = 0.45;
    const W_P: f32 = 2.8;
    const B_P: f32 = 0.30;

    let lookup_term = |tb_target: &[u8]| -> Option<(u32, u32, u32)> {
        let mut lo = 0usize;
        let mut hi = n_terms;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let toff = terms_off + u32_at(tdir_off + mid * 4) as usize;
            let tlen = data[toff] as usize;
            let tb = &data[toff + 1..toff + 1 + tlen];
            match tb.cmp(tb_target) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let meta = toff + 1 + tlen;
                    return Some((u32_at(meta), u32_at(meta + 4), u32_at(meta + 8)));
                }
            }
        }
        None
    };

    // H013: O(log T) 5-char prefix fallback when exact, stem, and abbrev all have DF=0.
    // Skip tokens containing digits (hashes/versions/timestamps) to avoid wasted binary searches.
    let lookup_prefix = |tb_target: &[u8]| -> Option<(u32, u32, u32)> {
        if tb_target.len() < 6 || tb_target.iter().any(|b| b.is_ascii_digit()) {
            return None;
        }
        let pfx = &tb_target[..5];
        let mut lo = 0usize;
        let mut hi = n_terms;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let toff = terms_off + u32_at(tdir_off + mid * 4) as usize;
            let tlen = data[toff] as usize;
            let tb = &data[toff + 1..toff + 1 + tlen];
            if tb < pfx {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo < n_terms {
            let toff = terms_off + u32_at(tdir_off + lo * 4) as usize;
            let tlen = data[toff] as usize;
            let tb = &data[toff + 1..toff + 1 + tlen];
            if tb.starts_with(pfx) && tb.len() <= tb_target.len() + 6 {
                let meta = toff + 1 + tlen;
                return Some((u32_at(meta), u32_at(meta + 4), u32_at(meta + 8)));
            }
        }
        None
    };

    for (qt, &q_mult) in q_counts {
        let mut found = lookup_term(qt.as_bytes());
        if found.is_none() {
            if let Some(stem) = light_en_stem(qt) {
                found = lookup_term(stem.as_bytes());
            }
        }
        if found.is_none() {
            if let Some(exp) = abbrev_expand(qt) {
                found = lookup_term(exp.as_bytes());
            }
        }
        if found.is_none() {
            found = lookup_prefix(qt.as_bytes());
        }
        let Some((df_u, p_rel, p_len)) = found else {
            continue;
        };
        let df = df_u as f32;
        if n_files >= 50 && (df / n_f.max(1.0)) > 0.45 {
            continue;
        }
        // H161: Adaptive q-log IDF deformation (q=0.85) sharpens rare identifier tail vs framework noise.
        let x = (n_f - df + 0.5) / (df + 0.5) + 1.0;
        const Q_IDF: f32 = 0.85;
        let idf = ((x.powf(1.0 - Q_IDF) - 1.0) / (1.0 - Q_IDF)).min(10.0);
        let start = postings_base + p_rel as usize;
        let end = (start + p_len as usize).min(data.len());
        let mut pos = start;
        let mut prev_fid = 0u32;
        let mut first = true;
        while pos < end {
            let Some(delta_fid) = read_varint(data, &mut pos) else {
                break;
            };
            let Some(tf_b_u) = read_varint(data, &mut pos) else {
                break;
            };
            let Some(tf_s_u) = read_varint(data, &mut pos) else {
                break;
            };
            let Some(tf_p_u) = read_varint(data, &mut pos) else {
                break;
            };
            let fid = if first {
                first = false;
                delta_fid
            } else {
                prev_fid + delta_fid
            };
            prev_fid = fid;
            let fi = fid as usize;
            if fi < f_dlb.len() {
                let norm_b = 1.0 - B_B + B_B * (f_dlb[fi] / avg_b);
                let norm_s = 1.0 - B_S + B_S * (f_dls[fi] / avg_s);
                let norm_p = 1.0 - B_P + B_P * (f_dlp[fi] / avg_p);
                let pseudo_tf = W_B * (tf_b_u as f32) / norm_b.max(0.1)
                    + W_S * (tf_s_u as f32) / norm_s.max(0.1)
                    + W_P * (tf_p_u as f32) / norm_p.max(0.1);
                if pseudo_tf > 0.0 {
                    scores[fi] += q_mult * idf * (pseudo_tf * (K1 + 1.0)) / (pseudo_tf + K1);
                }
            }
        }
    }

    let mut ranked: Vec<(usize, f32)> = scores
        .into_iter()
        .enumerate()
        .filter_map(|(i, s)| if s > 0.0 { Some((i, s)) } else { None })
        .collect();
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    ranked.truncate(limit);
    ranked
        .into_iter()
        .filter_map(|(i, s)| {
            let (po, pl) = *f_pos.get(i)?;
            let p = std::str::from_utf8(data.get(po..po + pl)?).ok()?;
            Some((p.to_string(), s))
        })
        .collect()
}

/// H022/H026: Issue sectioning — title (1.5x), code/error lines (1.35x), boilerplate sections (0.5x).
/// Zero-alloc line-prefix classification.
pub(crate) fn weighted_query_tokens(query: &str) -> crate::graph::FxHashMap<String, f32> {
    #[inline]
    fn starts_ci(s: &[u8], pre: &[u8]) -> bool {
        s.len() >= pre.len() && s[..pre.len()].eq_ignore_ascii_case(pre)
    }
    let mut q_counts: crate::graph::FxHashMap<String, f32> = crate::graph::FxHashMap::default();
    let mut seen_title = false;
    let mut in_low_sec = false;
    for line in query.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let tb = t.as_bytes();
        // Skip external stdlib/site-packages traceback frames that pollute BM25F
        if t.contains("/site-packages/") || t.contains("/usr/lib/") || t.contains("/dist-packages/")
        {
            continue;
        }
        let w = if !seen_title {
            seen_title = true;
            1.5f32
        } else if starts_ci(tb, b"installed versions")
            || starts_ci(tb, b"installed packages")
            || starts_ci(tb, b"output of ")
            || starts_ci(tb, b"system info")
            || starts_ci(tb, b"environment")
        {
            in_low_sec = true;
            0.2f32
        } else if starts_ci(tb, b"expected behavior")
            || starts_ci(tb, b"expected behaviour")
            || starts_ci(tb, b"additional context")
            || starts_ci(tb, b"version:")
        {
            in_low_sec = true;
            0.5f32
        } else if starts_ci(tb, b"actual ")
            || starts_ci(tb, b"traceback")
            || starts_ci(tb, b"error:")
            || starts_ci(tb, b"exception")
            || starts_ci(tb, b"steps to reproduce")
            || starts_ci(tb, b"###")
            || starts_ci(tb, b"## ")
        {
            in_low_sec = false;
            1.35f32
        } else if in_low_sec {
            0.2f32
        } else if t.contains("Error")
            || t.contains("Exception")
            || t.contains("raise ")
            || t.contains("panic!")
            || t.contains('`')
        {
            1.35f32
        } else {
            1.0f32
        };
        for tok in split_ident_tokens(t) {
            if tok.len() >= 2
                && !crate::dsl::is_q_stop(tok.as_str())
                && !is_issue_template_stop(tok.as_str())
            {
                *q_counts.entry(tok).or_insert(0.0) += w;
            }
        }
    }
    q_counts
}

/// H029: repo-agnostic abbreviation / expansion fallback for DF=0 terms.
pub(crate) fn abbrev_expand(t: &str) -> Option<&'static str> {
    Some(match t {
        "cfg" => "config",
        "config" => "cfg",
        "ctx" => "context",
        "context" => "ctx",
        "err" => "error",
        "error" => "err",
        "msg" => "message",
        "message" => "msg",
        "auth" => "authentication",
        "attr" => "attribute",
        "attrs" => "attributes",
        "arg" => "argument",
        "args" => "arguments",
        "param" => "parameter",
        "params" => "parameters",
        "req" => "request",
        "res" => "response",
        "env" => "environment",
        "dir" => "directory",
        "idx" => "index",
        "src" => "source",
        "dst" => "dest",
        "tmp" => "temp",
        "buf" => "buffer",
        "val" => "value",
        "num" => "number",
        "len" => "length",
        "doc" => "document",
        "docs" => "documentation",
        "repo" => "repository",
        "fn" => "func",
        _ => return None,
    })
}
