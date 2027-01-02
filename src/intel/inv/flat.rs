use super::query::{abbrev_expand, light_en_stem, query_inv_bm25f_zinv3, weighted_query_tokens};

/// Flat uncompressed posting entry for zero-varint RAM-resident BM25F (Seismic/PISA style).
#[derive(Clone, Copy)]
pub struct FlatPosting {
    pub fid: u32,
    pub tb: u16,
    pub ts: u16,
    pub tp: u16,
}

/// RAM-resident `ZINV3` index: all postings pre-decoded into a contiguous arena (zero varint branches),
/// `O(1)` `FxHashMap` term lookup, sorted term list for byte-exact `H013` prefix fallback, and
/// precomputed normalized inverse field lengths (`inv_norm_b/s/p`).
pub struct FlatInv3 {
    pub n_files: usize,
    pub f_paths: Vec<String>,
    pub f_inv_nb: Vec<f32>,
    pub f_inv_ns: Vec<f32>,
    pub f_inv_np: Vec<f32>,
    pub postings: Vec<FlatPosting>,
    /// `(df, idf, p_start, p_end)`
    pub term_meta: crate::graph::FxHashMap<String, (u32, f32, u32, u32)>,
    pub terms_sorted: Vec<(String, u32, f32, u32, u32)>,
}

impl FlatInv3 {
    pub fn from_zinv3_bytes(data: &[u8]) -> Option<Self> {
        use crate::graph::read_varint;
        if data.len() < 38 || !data.starts_with(b"ZINV3\0") {
            return None;
        }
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
            return None;
        }
        const W_B: f32 = 1.0;
        const B_B: f32 = 0.75;
        const W_S: f32 = 2.2;
        const B_S: f32 = 0.45;
        const W_P: f32 = 2.8;
        const B_P: f32 = 0.30;
        let mut f_paths = Vec::with_capacity(n_files);
        let mut f_inv_nb = Vec::with_capacity(n_files);
        let mut f_inv_ns = Vec::with_capacity(n_files);
        let mut f_inv_np = Vec::with_capacity(n_files);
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
            f_inv_nb.push(W_B / (1.0 - B_B + B_B * (db / avg_b)).max(0.1));
            f_inv_ns.push(W_S / (1.0 - B_S + B_S * (ds / avg_s)).max(0.1));
            f_inv_np.push(W_P / (1.0 - B_P + B_P * (dp / avg_p)).max(0.1));
            let s = std::str::from_utf8(data.get(cur..cur + plen)?)
                .ok()?
                .to_string();
            f_paths.push(s);
            cur += plen;
        }
        let last_t_off = terms_off + u32_at(tdir_off + (n_terms - 1) * 4) as usize;
        let last_tlen = data[last_t_off] as usize;
        let postings_base = last_t_off + 1 + last_tlen + 12;
        let n_f = n_files as f32;
        let mut postings: Vec<FlatPosting> = Vec::with_capacity(n_terms * 4);
        let mut term_meta = crate::graph::FxHashMap::default();
        term_meta.reserve(n_terms);
        let mut terms_sorted = Vec::with_capacity(n_terms);
        for i in 0..n_terms {
            let toff = terms_off + u32_at(tdir_off + i * 4) as usize;
            let tlen = data[toff] as usize;
            let Ok(ts) = std::str::from_utf8(&data[toff + 1..toff + 1 + tlen]) else {
                continue;
            };
            let meta = toff + 1 + tlen;
            let df_u = u32_at(meta);
            let p_rel = u32_at(meta + 4);
            let p_len = u32_at(meta + 8);
            let df = df_u as f32;
            let x = (n_f - df + 0.5) / (df + 0.5) + 1.0;
            const Q_IDF: f32 = 0.85;
            let idf = ((x.powf(1.0 - Q_IDF) - 1.0) / (1.0 - Q_IDF)).min(10.0);
            let p_start = postings.len() as u32;
            let start = postings_base + p_rel as usize;
            let end = (start + p_len as usize).min(data.len());
            let mut pos = start;
            let mut prev_fid = 0u32;
            let mut first = true;
            while pos < end {
                let Some(delta_fid) = read_varint(data, &mut pos) else {
                    break;
                };
                let Some(tb) = read_varint(data, &mut pos) else {
                    break;
                };
                let Some(ts_v) = read_varint(data, &mut pos) else {
                    break;
                };
                let Some(tp) = read_varint(data, &mut pos) else {
                    break;
                };
                let fid = if first {
                    first = false;
                    delta_fid
                } else {
                    prev_fid + delta_fid
                };
                prev_fid = fid;
                if (fid as usize) < n_files {
                    postings.push(FlatPosting {
                        fid,
                        tb: tb.min(u16::MAX as u32) as u16,
                        ts: ts_v.min(u16::MAX as u32) as u16,
                        tp: tp.min(u16::MAX as u32) as u16,
                    });
                }
            }
            let p_end = postings.len() as u32;
            let s = ts.to_string();
            term_meta.insert(s.clone(), (df_u, idf, p_start, p_end));
            terms_sorted.push((s, df_u, idf, p_start, p_end));
        }
        Some(Self {
            n_files,
            f_paths,
            f_inv_nb,
            f_inv_ns,
            f_inv_np,
            postings,
            term_meta,
            terms_sorted,
        })
    }

    fn lookup_prefix(&self, q: &str) -> Option<(u32, f32, u32, u32)> {
        if !q.is_ascii() || q.len() < 6 || q.bytes().any(|b| b.is_ascii_digit()) {
            return None;
        }
        let pfx = &q[..5];
        let idx = self
            .terms_sorted
            .partition_point(|(t, _, _, _, _)| t.as_str() < pfx);
        if let Some((t, df, idf, ps, pe)) = self.terms_sorted.get(idx) {
            if t.starts_with(pfx) && t.len() <= q.len() + 6 {
                return Some((*df, *idf, *ps, *pe));
            }
        }
        None
    }

    pub fn query_bm25f(
        &self,
        query: &str,
        limit: usize,
        scores: &mut Vec<f32>,
        touched: &mut Vec<usize>,
    ) -> Vec<(String, f32)> {
        let q_counts = weighted_query_tokens(query);
        if q_counts.is_empty() {
            return Vec::new();
        }
        if scores.len() < self.n_files {
            scores.resize(self.n_files, 0.0);
        }
        for i in touched.drain(..) {
            scores[i] = 0.0;
        }
        let n_f = self.n_files as f32;
        const K1: f32 = 1.2;
        const K1P1: f32 = K1 + 1.0;
        for (qt, &q_mult) in &q_counts {
            let mut found = self.term_meta.get(qt.as_str()).copied();
            if found.is_none() {
                if let Some(stem) = light_en_stem(qt) {
                    found = self.term_meta.get(stem.as_str()).copied();
                }
            }
            if found.is_none() {
                if let Some(exp) = abbrev_expand(qt) {
                    found = self.term_meta.get(exp).copied();
                }
            }
            if found.is_none() {
                found = self.lookup_prefix(qt);
            }
            let Some((df_u, idf, ps, pe)) = found else {
                continue;
            };
            if self.n_files >= 50 && (df_u as f32 / n_f.max(1.0)) > 0.45 {
                continue;
            }
            let w_qi = q_mult * idf;
            for p in &self.postings[ps as usize..pe as usize] {
                let fi = p.fid as usize;
                let pseudo_tf = (p.tb as f32) * self.f_inv_nb[fi]
                    + (p.ts as f32) * self.f_inv_ns[fi]
                    + (p.tp as f32) * self.f_inv_np[fi];
                if pseudo_tf > 0.0 {
                    if scores[fi] == 0.0 {
                        touched.push(fi);
                    }
                    scores[fi] += w_qi * (pseudo_tf * K1P1) / (pseudo_tf + K1);
                }
            }
        }
        let mut ranked: Vec<(usize, f32)> = touched
            .iter()
            .filter_map(|&i| {
                if scores[i] > 0.0 {
                    Some((i, scores[i]))
                } else {
                    None
                }
            })
            .collect();
        ranked.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        ranked.truncate(limit);
        ranked
            .into_iter()
            .map(|(i, s)| (self.f_paths[i].clone(), s))
            .collect()
    }

    pub fn query_top_idf_map(
        &self,
        q_map: &crate::graph::FxHashMap<String, f32>,
        k: usize,
    ) -> Vec<String> {
        let max_df = if self.n_files >= 50 {
            (self.n_files as f32 * 0.45) as u32
        } else {
            u32::MAX
        };
        let mut scored: Vec<(String, u32)> = Vec::new();
        for qt in q_map.keys() {
            if let Some(&(df, _, _, _)) = self.term_meta.get(qt.as_str()) {
                if df > 0 && df <= max_df {
                    scored.push((qt.clone(), df));
                }
            }
        }
        scored.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        scored.truncate(k);
        scored.into_iter().map(|(t, _)| t).collect()
    }
}

/// H172: zero-reparse variant of H167 (IQLoc) reusing an already-tokenized `weighted_query_tokens` map.
pub fn query_top_idf_terms_map(
    data: &[u8],
    q_map: &crate::graph::FxHashMap<String, f32>,
    k: usize,
) -> Vec<String> {
    let is_v3 = data.len() >= 38 && data.starts_with(b"ZINV3\0");
    let is_v2 = !is_v3 && data.len() >= 30 && data.starts_with(b"ZINV2\0");
    if !is_v3 && !is_v2 {
        return Vec::new();
    }
    let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
    let (n_files, n_terms, tdir_off, terms_off) = if is_v3 {
        (
            u32_at(6) as usize,
            u32_at(22) as usize,
            u32_at(30) as usize,
            u32_at(34) as usize,
        )
    } else {
        (
            u32_at(6) as usize,
            u32_at(14) as usize,
            u32_at(22) as usize,
            u32_at(26) as usize,
        )
    };
    if n_files == 0 || n_terms == 0 {
        return Vec::new();
    }
    let mut scored: Vec<(String, u32)> = Vec::new();
    let max_df = if n_files >= 50 {
        (n_files as f32 * 0.45) as u32
    } else {
        u32::MAX
    };
    for qt in q_map.keys() {
        let qtb = qt.as_bytes();
        let mut lo = 0usize;
        let mut hi = n_terms;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let toff = terms_off + u32_at(tdir_off + mid * 4) as usize;
            let tlen = data[toff] as usize;
            let tb = &data[toff + 1..toff + 1 + tlen];
            match tb.cmp(qtb) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let df = u32_at(toff + 1 + tlen);
                    if df > 0 && df <= max_df {
                        scored.push((qt.clone(), df));
                    }
                    break;
                }
            }
        }
    }
    scored.sort_unstable_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(k);
    scored.into_iter().map(|(t, _)| t).collect()
}

/// H172: expose `weighted_query_tokens` so callers parse the goal string only once.
pub fn weighted_query_tokens_pub(query: &str) -> crate::graph::FxHashMap<String, f32> {
    weighted_query_tokens(query)
}

/// Zero-IO variant of `query_inv_bm25` reusing an already-loaded `ZINV2`/`ZINV3` buffer.
pub fn query_inv_bm25_bytes(data: &[u8], query: &str, limit: usize) -> Vec<(String, f32)> {
    use crate::graph::read_varint;
    let q_counts_map = weighted_query_tokens(query);
    if q_counts_map.is_empty() {
        return Vec::new();
    }
    let is_zinv3 = data.len() >= 38 && data.starts_with(b"ZINV3\0");
    if is_zinv3 {
        return query_inv_bm25f_zinv3(data, &q_counts_map, limit);
    }
    let q_toks: Vec<String> = q_counts_map.keys().cloned().collect();
    if data.len() < 30 || !data.starts_with(b"ZINV2\0") {
        return Vec::new();
    }
    let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
    let n_files = u32_at(6) as usize;
    let avgdl = f32::from_le_bytes(data[10..14].try_into().unwrap()).max(1.0);
    let n_terms = u32_at(14) as usize;
    let files_off = u32_at(18) as usize;
    let tdir_off = u32_at(22) as usize;
    let terms_off = u32_at(26) as usize;
    let post_off = data
        .len()
        .min(terms_off + (0..n_terms).last().map(|_| 0).unwrap_or(0));
    let _ = post_off;
    if n_files == 0 || n_terms == 0 {
        return Vec::new();
    }

    // Parse file lengths table (only store dl; resolve path strings only for top-k hits!)
    let mut f_dl: Vec<f32> = Vec::with_capacity(n_files);
    let mut f_pos: Vec<(usize, usize)> = Vec::with_capacity(n_files);
    let mut cur = files_off;
    for _ in 0..n_files {
        if cur + 6 > data.len() {
            break;
        }
        let dl = u32_at(cur) as f32;
        let plen = u16::from_le_bytes(data[cur + 4..cur + 6].try_into().unwrap()) as usize;
        cur += 6;
        f_dl.push(dl);
        f_pos.push((cur, plen));
        cur += plen;
    }
    // Derive exact postings base from end of last term entry
    let last_t_off = terms_off + u32_at(tdir_off + (n_terms - 1) * 4) as usize;
    let last_tlen = data[last_t_off] as usize;
    let postings_base = last_t_off + 1 + last_tlen + 12;

    let mut q_counts: crate::graph::FxHashMap<&str, f32> = crate::graph::FxHashMap::default();
    for t in &q_toks {
        *q_counts.entry(t.as_str()).or_insert(0.0) += 1.0;
    }

    let mut scores = vec![0.0f32; n_files];
    let mut hits = vec![0u16; n_files];
    let k1 = 1.2f32;
    let b = 0.75f32;
    let n_f = n_files as f32;
    let total_q_uniq = q_counts.len().max(1) as f32;

    for (qt, q_mult) in q_counts {
        let qtb = qt.as_bytes();
        // O(log T) binary search over sorted term directory
        let mut lo = 0usize;
        let mut hi = n_terms;
        let mut found: Option<(u32, u32, u32)> = None;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let toff = terms_off + u32_at(tdir_off + mid * 4) as usize;
            let tlen = data[toff] as usize;
            let tb = &data[toff + 1..toff + 1 + tlen];
            match tb.cmp(qtb) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => {
                    let meta = toff + 1 + tlen;
                    found = Some((u32_at(meta), u32_at(meta + 4), u32_at(meta + 8)));
                    break;
                }
            }
        }
        // H014: minimal EN stem fallback only when exact term is absent (DF=0)
        if found.is_none() {
            if let Some(stem) = light_en_stem(qt) {
                let sb = stem.as_bytes();
                let mut slo = 0usize;
                let mut shi = n_terms;
                while slo < shi {
                    let mid = slo + (shi - slo) / 2;
                    let toff = terms_off + u32_at(tdir_off + mid * 4) as usize;
                    let tlen = data[toff] as usize;
                    let tb = &data[toff + 1..toff + 1 + tlen];
                    match tb.cmp(sb) {
                        std::cmp::Ordering::Less => slo = mid + 1,
                        std::cmp::Ordering::Greater => shi = mid,
                        std::cmp::Ordering::Equal => {
                            let meta = toff + 1 + tlen;
                            found = Some((u32_at(meta), u32_at(meta + 4), u32_at(meta + 8)));
                            break;
                        }
                    }
                }
            }
        }
        let Some((df_u, p_rel, p_len)) = found else {
            continue;
        };
        let df = df_u as f32;
        // H015: downweight repo-ubiquitous terms (dynamic stopwords)
        let df_ratio = df / n_f.max(1.0);
        if n_files >= 50 && df_ratio > 0.45 {
            continue;
        }
        // H018: cap extreme IDF from rare noise tokens (hashes/version strings)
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
            let Some(tf_u) = read_varint(data, &mut pos) else {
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
            if fi < f_dl.len() {
                let tf = tf_u as f32;
                let tf_norm = (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * f_dl[fi] / avgdl));
                scores[fi] += q_mult * idf * tf_norm;
                hits[fi] = hits[fi].saturating_add(1);
            }
        }
    }

    // Apply Lucene-style coordination factor so multi-term matches outrank single repeated terms
    let mut ranked: Vec<(usize, f32)> = scores
        .into_iter()
        .enumerate()
        .filter_map(|(i, s)| {
            if s > 0.0 {
                let coord = 0.65 + 0.35 * (hits[i] as f32 / total_q_uniq);
                Some((i, s * coord))
            } else {
                None
            }
        })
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
