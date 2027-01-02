mod flat;
mod query;

#[allow(unused_imports)]
pub use flat::{
    query_inv_bm25_bytes, query_top_idf_terms_map, weighted_query_tokens_pub, FlatInv3, FlatPosting,
};
use query::is_weighted_inv_line;
pub use query::query_inv_bm25;
#[cfg(test)]
pub(super) use query::query_inv_bm25f_zinv3;

use std::fs;
use std::io;
use std::path::Path;

/// Branchless ASCII lookup table: 0=sep, 1=lower/digit, 2=upper.
static TOK_LUT: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = b'0' as usize;
    while i <= b'9' as usize {
        t[i] = 1;
        i += 1;
    }
    let mut i = b'a' as usize;
    while i <= b'z' as usize {
        t[i] = 1;
        i += 1;
    }
    let mut i = b'A' as usize;
    while i <= b'Z' as usize {
        t[i] = 2;
        i += 1;
    }
    t
};

/// Zero-alloc branchless LUT identifier-subtoken scanner (camelCase + snake_case -> lowercase).
pub(super) fn for_each_body_token(bytes: &[u8], mut f: impl FnMut(&str)) {
    let mut tok = [0u8; 48];
    let mut len = 0usize;
    let mut prev_low_or_dig = false;

    for &b in bytes {
        let cls = TOK_LUT[b as usize];
        if cls == 0 {
            if len >= 2 {
                if let Ok(s) = std::str::from_utf8(&tok[..len]) {
                    f(s);
                }
            }
            len = 0;
            prev_low_or_dig = false;
            continue;
        }
        if cls == 2 && prev_low_or_dig && len > 0 {
            if len >= 2 {
                if let Ok(s) = std::str::from_utf8(&tok[..len]) {
                    f(s);
                }
            }
            len = 0;
        }
        if len < tok.len() {
            tok[len] = b | (if cls == 2 { 0x20 } else { 0 });
            len += 1;
        } else {
            len = 0;
            prev_low_or_dig = false;
            continue;
        }
        prev_low_or_dig = cls == 1;
    }
    if len >= 2 {
        if let Ok(s) = std::str::from_utf8(&tok[..len]) {
            f(s);
        }
    }
}

/// Single-pass parallel `ZINV2` inverted index builder from already-loaded file contents.
/// Avoids a second `read_dir` + `open` + `read` pass over every repository file.
pub fn build_inv_from_mem(docs: &[(&str, &str)], inv_path: &Path) -> io::Result<()> {
    use crate::graph::{write_varint, FxHashMap};
    let n = docs.len();
    let n_threads = std::thread::available_parallelism()
        .map(|x| x.get().min(8))
        .unwrap_or(1)
        .max(1);
    let chunk_size = if n == 0 { 1 } else { n.div_ceil(n_threads) };

    type DocTermFreqs<'a> = (&'a str, usize, usize, usize, Vec<(String, (u16, u16, u16))>);
    type PostingList = Vec<(u32, u16, u16, u16)>;

    let per_thread: Vec<Vec<DocTermFreqs<'_>>> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in docs.chunks(chunk_size) {
            handles.push(scope.spawn(move || {
                let mut local = Vec::with_capacity(chunk.len());
                let mut tf_map: FxHashMap<String, (u16, u16, u16)> = FxHashMap::default();
                for &(rel, content) in chunk {
                    let bytes = content.as_bytes();
                    let slice = &bytes[..bytes.len().min(131072)];
                    tf_map.clear();
                    let mut dl_body = 0usize;
                    let mut dl_sym = 0usize;
                    let mut dl_path = 0usize;
                    // True 3-field BM25F (H002/H003/H004/H008): separate body, sym/error, and path fields.
                    for line_bytes in slice.split(|&b| b == b'\n') {
                        let is_sym = is_weighted_inv_line(line_bytes);
                        for_each_body_token(line_bytes, |t| {
                            if crate::dsl::is_q_stop(t) || t.bytes().all(|b| b.is_ascii_digit()) {
                                return;
                            }
                            let e = tf_map.entry(t.to_string()).or_insert((0, 0, 0));
                            if is_sym {
                                dl_sym += 1;
                                e.1 = e.1.saturating_add(1);
                            } else {
                                dl_body += 1;
                                e.0 = e.0.saturating_add(1);
                            }
                        });
                    }
                    for_each_body_token(rel.as_bytes(), |t| {
                        if crate::dsl::is_q_stop(t) || t.bytes().all(|b| b.is_ascii_digit()) {
                            return;
                        }
                        dl_path += 1;
                        let e = tf_map.entry(t.to_string()).or_insert((0, 0, 0));
                        e.2 = e.2.saturating_add(1);
                    });
                    if dl_body + dl_sym + dl_path > 0 {
                        let pairs: Vec<(String, (u16, u16, u16))> = tf_map.drain().collect();
                        local.push((rel, dl_body, dl_sym, dl_path, pairs));
                    }
                }
                local
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });

    let mut files: Vec<(&str, u32, u16, u16)> = Vec::with_capacity(n);
    let mut postings: FxHashMap<String, PostingList> = FxHashMap::default();
    let (mut tot_b, mut tot_s, mut tot_p): (u64, u64, u64) = (0, 0, 0);
    for batch in per_thread {
        for (rel, db, ds, dp, pairs) in batch {
            let fid = files.len() as u32;
            files.push((
                rel,
                db as u32,
                ds.min(u16::MAX as usize) as u16,
                dp.min(u16::MAX as usize) as u16,
            ));
            tot_b += db as u64;
            tot_s += ds as u64;
            tot_p += dp as u64;
            for (term, (tb, ts, tp)) in pairs {
                postings.entry(term).or_default().push((fid, tb, ts, tp));
            }
        }
    }

    let nf = files.len();
    let nf_f = nf.max(1) as f32;
    let avg_b = (tot_b as f32 / nf_f).max(1.0);
    let avg_s = (tot_s as f32 / nf_f).max(1.0);
    let avg_p = (tot_p as f32 / nf_f).max(1.0);
    let max_df = if nf >= 20 {
        (nf as f32 * 0.60) as usize
    } else {
        nf + 1
    };

    let mut terms: Vec<(&str, &PostingList)> = postings
        .iter()
        .filter(|(_, ps)| !ps.is_empty() && ps.len() <= max_df)
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    terms.sort_unstable_by(|a, b| a.0.cmp(b.0));

    let mut files_buf = Vec::with_capacity(nf * 40);
    for &(rel, db, ds, dp) in &files {
        let rb = rel.as_bytes();
        files_buf.extend_from_slice(&db.to_le_bytes());
        files_buf.extend_from_slice(&ds.to_le_bytes());
        files_buf.extend_from_slice(&dp.to_le_bytes());
        files_buf.extend_from_slice(&(rb.len().min(u16::MAX as usize) as u16).to_le_bytes());
        files_buf.extend_from_slice(&rb[..rb.len().min(u16::MAX as usize)]);
    }

    let mut terms_buf = Vec::with_capacity(terms.len() * 20);
    let mut term_offs: Vec<u32> = Vec::with_capacity(terms.len());
    let mut post_buf = Vec::with_capacity(terms.len() * 16);

    for (term, ps) in &terms {
        let tb = term.as_bytes();
        if tb.len() > 255 {
            continue;
        }
        term_offs.push(terms_buf.len() as u32);
        let p_off = post_buf.len() as u32;
        let mut prev_fid = 0u32;
        for (i, &(fid, fb, fs_, fp)) in ps.iter().enumerate() {
            let delta = if i == 0 { fid } else { fid - prev_fid };
            prev_fid = fid;
            write_varint(&mut post_buf, delta);
            write_varint(&mut post_buf, fb as u32);
            write_varint(&mut post_buf, fs_ as u32);
            write_varint(&mut post_buf, fp as u32);
        }
        let p_len = post_buf.len() as u32 - p_off;
        terms_buf.push(tb.len() as u8);
        terms_buf.extend_from_slice(tb);
        terms_buf.extend_from_slice(&(ps.len() as u32).to_le_bytes());
        terms_buf.extend_from_slice(&p_off.to_le_bytes());
        terms_buf.extend_from_slice(&p_len.to_le_bytes());
    }

    let n_terms = term_offs.len() as u32;
    let hdr_len = 38u32;
    let files_off = hdr_len;
    let tdir_off = files_off + files_buf.len() as u32;
    let terms_off = tdir_off + n_terms * 4;

    let mut out = Vec::with_capacity((terms_off as usize) + terms_buf.len() + post_buf.len());
    out.extend_from_slice(b"ZINV3\0");
    out.extend_from_slice(&(nf as u32).to_le_bytes());
    out.extend_from_slice(&avg_b.to_le_bytes());
    out.extend_from_slice(&avg_s.to_le_bytes());
    out.extend_from_slice(&avg_p.to_le_bytes());
    out.extend_from_slice(&n_terms.to_le_bytes());
    out.extend_from_slice(&files_off.to_le_bytes());
    out.extend_from_slice(&tdir_off.to_le_bytes());
    out.extend_from_slice(&terms_off.to_le_bytes());
    out.extend_from_slice(&files_buf);
    for off in &term_offs {
        out.extend_from_slice(&off.to_le_bytes());
    }
    out.extend_from_slice(&terms_buf);
    out.extend_from_slice(&post_buf);

    if let Some(parent) = inv_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    fs::write(inv_path, out)
}
