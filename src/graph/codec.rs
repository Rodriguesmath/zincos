use super::{
    from_b36, read_varint, write_varint, Edge, FxHashMap, FxHashSet, Graph, Kind, Node, Op,
};
use std::fs;
use std::io;
use std::path::Path;

impl Graph {
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        // Z2C binary format: pre-computed flat CSR + SoA + noise bitset (0 varint decode on load).
        let n_nodes = self.nodes.len();
        let n_edges = self.edges.len();
        let mut path_dict: FxHashMap<&str, u32> = FxHashMap::default();
        let mut paths: Vec<&str> = Vec::new();
        for n in &self.nodes {
            if !path_dict.contains_key(n.path.as_str()) {
                let pid = paths.len() as u32;
                path_dict.insert(n.path.as_str(), pid);
                paths.push(n.path.as_str());
            }
        }
        let n_paths = paths.len();
        let noise_bytes_len = n_paths.div_ceil(8);
        let mut noise_bits = vec![0u8; noise_bytes_len];
        for (i, p) in paths.iter().enumerate() {
            if Self::is_noise_path(p) {
                noise_bits[i / 8] |= 1u8 << (i & 7);
            }
        }

        // Pre-compute flat CSR arrays (out + in)
        let mut out_off = vec![0u32; n_nodes + 1];
        let mut in_off = vec![0u32; n_nodes + 1];
        for e in &self.edges {
            if (e.src as usize) < n_nodes && (e.dst as usize) < n_nodes {
                out_off[e.src as usize + 1] += 1;
                in_off[e.dst as usize + 1] += 1;
            }
        }
        for i in 0..n_nodes {
            out_off[i + 1] += out_off[i];
            in_off[i + 1] += in_off[i];
        }
        let mut out_dst = vec![0u32; n_edges];
        let mut out_ops = vec![0u8; n_edges];
        let mut in_dst = vec![0u32; n_edges];
        let mut out_cur = out_off[..n_nodes].to_vec();
        let mut in_cur = in_off[..n_nodes].to_vec();
        for e in &self.edges {
            let s = e.src as usize;
            let d = e.dst as usize;
            if s < n_nodes && d < n_nodes {
                let oi = out_cur[s] as usize;
                out_dst[oi] = e.dst;
                out_ops[oi] = e.op.as_char() as u8;
                out_cur[s] += 1;
                let ii = in_cur[d] as usize;
                in_dst[ii] = e.src;
                in_cur[d] += 1;
            }
        }

        let mut name_bytes = Vec::with_capacity(n_nodes * 10);
        let mut name_offs = Vec::with_capacity(n_nodes + 1);
        name_offs.push(0u32);
        let mut kinds = Vec::with_capacity(n_nodes);
        let mut path_ids = Vec::with_capacity(n_nodes);
        let mut lines = Vec::with_capacity(n_nodes);
        for n in &self.nodes {
            kinds.push(n.kind.as_char() as u8);
            path_ids.push(*path_dict.get(n.path.as_str()).unwrap_or(&0));
            lines.push(n.line);
            name_bytes.extend_from_slice(n.name.as_bytes());
            name_offs.push(name_bytes.len() as u32);
        }

        let mut out = Vec::with_capacity(
            24 + noise_bytes_len
                + n_paths * 32
                + n_nodes * 13
                + name_bytes.len()
                + (n_nodes + 1) * 8
                + n_edges * 9,
        );
        out.extend_from_slice(b"Z2C\0");
        out.extend_from_slice(&(n_nodes as u32).to_le_bytes());
        out.extend_from_slice(&(n_edges as u32).to_le_bytes());
        out.extend_from_slice(&(self.files as u32).to_le_bytes());
        out.extend_from_slice(&(n_paths as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&noise_bits);
        for p in &paths {
            let pb = p.as_bytes();
            let pl = pb.len().min(u16::MAX as usize);
            out.extend_from_slice(&(pl as u16).to_le_bytes());
            out.extend_from_slice(&pb[..pl]);
        }
        out.extend_from_slice(&kinds);
        for &v in &path_ids {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &lines {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &name_offs {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&name_bytes);
        for &v in &out_off {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &out_dst {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&out_ops);
        for &v in &in_off {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &in_dst {
            out.extend_from_slice(&v.to_le_bytes());
        }
        atomic_write(path, &out)?;

        // Write compact node-level inverted index (`{idx}.ninv`) in ZINV2 format
        // so `cmd_loc` resolves BM25 seeds in O(log T) (~0.2ms) instead of scanning 40k nodes.
        let ninv_path = std::path::PathBuf::from(format!("{}.ninv", path.display()));
        let _ = self.save_node_inv(&ninv_path);
        Ok(())
    }

    fn save_node_inv(&self, inv_path: &Path) -> io::Result<()> {
        let n = self.nodes.len();
        let mut postings: FxHashMap<String, Vec<(u32, u16)>> = FxHashMap::default();
        let mut dls: Vec<u32> = Vec::with_capacity(n);
        let mut total_dl: u64 = 0;

        for node in &self.nodes {
            let mut tf_map: FxHashMap<String, u16> = FxHashMap::default();
            let mut toks = crate::dsl::split_ident_tokens(&node.name);
            let is_file = node.kind == Kind::File;
            let exact_name = node.name.to_ascii_lowercase();
            let mut dl = 0usize;
            // BLUiR-style: exact identifier gets 2.0x (weight 4), split sub-tokens get 0.5x (weight 1)
            if exact_name.len() >= 2 && !crate::dsl::is_q_stop(exact_name.as_str()) {
                *tf_map.entry(exact_name.clone()).or_insert(0) += 4;
                dl += 4;
            }
            if is_file && (exact_name == "__init__" || exact_name == "index" || exact_name == "mod")
            {
                if let Some((parent, _)) = node.path.rsplit_once('/') {
                    let dir_name = parent.rsplit('/').next().unwrap_or(parent);
                    toks.extend(crate::dsl::split_ident_tokens(dir_name));
                }
            }
            for t in toks.iter() {
                if t.len() >= 2
                    && !crate::dsl::is_q_stop(t.as_str())
                    && t.as_str() != exact_name.as_str()
                {
                    *tf_map.entry(t.clone()).or_insert(0) += 1;
                    dl += 1;
                }
            }
            if is_file {
                let ptoks = crate::dsl::split_ident_tokens(&node.path);
                dl += ptoks.len();
                for t in ptoks {
                    if t.len() >= 2 && !crate::dsl::is_q_stop(t.as_str()) {
                        *tf_map.entry(t).or_insert(0) += 1;
                    }
                }
            }
            dls.push(dl as u32);
            total_dl += dl as u64;
            for (term, tf) in tf_map {
                postings.entry(term).or_default().push((node.id, tf));
            }
        }

        let avgdl = if n > 0 {
            total_dl as f32 / n as f32
        } else {
            1.0
        };
        let mut terms: Vec<(&str, &Vec<(u32, u16)>)> = postings
            .iter()
            .filter(|(_, ps)| !ps.is_empty())
            .map(|(k, v)| (k.as_str(), v))
            .collect();
        terms.sort_unstable_by(|a, b| a.0.cmp(b.0));

        let mut terms_buf = Vec::with_capacity(terms.len() * 18);
        let mut term_offs: Vec<u32> = Vec::with_capacity(terms.len());
        let mut post_buf = Vec::with_capacity(terms.len() * 10);
        for (term, ps) in &terms {
            let tb = term.as_bytes();
            if tb.len() > 255 {
                continue;
            }
            term_offs.push(terms_buf.len() as u32);
            let p_off = post_buf.len() as u32;
            let mut prev = 0u32;
            for (i, &(nid, tf)) in ps.iter().enumerate() {
                let delta = if i == 0 { nid } else { nid - prev };
                prev = nid;
                write_varint(&mut post_buf, delta);
                write_varint(&mut post_buf, tf as u32);
            }
            let p_len = post_buf.len() as u32 - p_off;
            terms_buf.push(tb.len() as u8);
            terms_buf.extend_from_slice(tb);
            terms_buf.extend_from_slice(&(ps.len() as u32).to_le_bytes());
            terms_buf.extend_from_slice(&p_off.to_le_bytes());
            terms_buf.extend_from_slice(&p_len.to_le_bytes());
        }
        let n_terms = term_offs.len() as u32;
        let hdr_len = 30u32;
        let dls_off = hdr_len;
        let tdir_off = dls_off + (n as u32) * 4;
        let terms_off = tdir_off + n_terms * 4;

        let mut out = Vec::with_capacity(terms_off as usize + terms_buf.len() + post_buf.len());
        out.extend_from_slice(b"NINV1\0");
        out.extend_from_slice(&(n as u32).to_le_bytes());
        out.extend_from_slice(&avgdl.to_le_bytes());
        out.extend_from_slice(&n_terms.to_le_bytes());
        out.extend_from_slice(&dls_off.to_le_bytes());
        out.extend_from_slice(&tdir_off.to_le_bytes());
        out.extend_from_slice(&terms_off.to_le_bytes());
        for &dl in &dls {
            out.extend_from_slice(&dl.to_le_bytes());
        }
        for &off in &term_offs {
            out.extend_from_slice(&off.to_le_bytes());
        }
        out.extend_from_slice(&terms_buf);
        out.extend_from_slice(&post_buf);
        atomic_write(inv_path, &out)
    }

    /// O(log T) BM25 lookup over `{idx}.ninv` returning dense seed weights for `FastLocGraph`.
    #[cfg(test)]
    #[allow(dead_code)]
    pub fn query_node_inv(inv_path: &Path, goal: &str, n_nodes: usize) -> Option<Vec<f32>> {
        let data = fs::read(inv_path).ok()?;
        Self::query_node_inv_bytes(&data, goal, n_nodes)
    }

    /// Zero-IO variant of `query_node_inv` reusing an already-loaded `NINV1` buffer.
    pub fn query_node_inv_bytes(data: &[u8], goal: &str, n_nodes: usize) -> Option<Vec<f32>> {
        if data.len() < 30 || !data.starts_with(b"NINV1\0") {
            return None;
        }
        // A killed writer leaves a truncated `.ninv` beside a good index, and `loc` reads it on
        // every question: every offset below is read through `get`, so a short file answers
        // "no scores" instead of panicking the process that an agent is talking to.
        let u32_at = |o: usize| -> Option<u32> {
            Some(u32::from_le_bytes(data.get(o..o + 4)?.try_into().ok()?))
        };
        let n = u32_at(6)? as usize;
        if n != n_nodes || n == 0 {
            return None;
        }
        let avgdl = f32::from_le_bytes(data.get(10..14)?.try_into().ok()?).max(1.0);
        let n_terms = u32_at(14)? as usize;
        let dls_off = u32_at(18)? as usize;
        let tdir_off = u32_at(22)? as usize;
        let terms_off = u32_at(26)? as usize;
        if n_terms == 0 {
            return Some(vec![0.0f32; n]);
        }
        let last_t_off = terms_off + u32_at(tdir_off + (n_terms - 1) * 4)? as usize;
        let last_tlen = *data.get(last_t_off)? as usize;
        let postings_base = last_t_off + 1 + last_tlen + 12;

        let q_toks: Vec<String> = crate::dsl::split_ident_tokens(goal)
            .into_iter()
            .filter(|t| t.len() >= 2 && !crate::dsl::is_q_stop(t.as_str()))
            .collect();
        let mut q_counts: FxHashMap<String, f32> = FxHashMap::default();
        for t in &q_toks {
            *q_counts.entry(t.clone()).or_insert(0.0) += 1.0;
        }
        // Also match exact compound identifiers (e.g. BaseQueryCompiler -> basequerycompiler)
        for raw in goal.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
            if raw.len() >= 4
                && (raw.contains('_') || raw.chars().skip(1).any(|c| c.is_ascii_uppercase()))
            {
                let low = raw.to_ascii_lowercase();
                if !crate::dsl::is_q_stop(low.as_str()) {
                    *q_counts.entry(low).or_insert(0.0) += 1.25;
                }
            }
        }
        let mut scores = vec![0.0f32; n];
        let k1 = 1.2f32;
        let b = 0.75f32;
        let n_f = n as f32;
        for (qt, q_mult) in q_counts {
            let qtb = qt.as_bytes();
            let mut lo = 0usize;
            let mut hi = n_terms;
            let mut found = None;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let toff = terms_off + u32_at(tdir_off + mid * 4)? as usize;
                let tlen = *data.get(toff)? as usize;
                let tb = data.get(toff + 1..toff + 1 + tlen)?;
                match tb.cmp(qtb) {
                    std::cmp::Ordering::Less => lo = mid + 1,
                    std::cmp::Ordering::Greater => hi = mid,
                    std::cmp::Ordering::Equal => {
                        let meta = toff + 1 + tlen;
                        found = Some((u32_at(meta)?, u32_at(meta + 4)?, u32_at(meta + 8)?));
                        break;
                    }
                }
            }
            let Some((df_u, p_rel, p_len)) = found else {
                continue;
            };
            let df = df_u as f32;
            let idf = ((n_f - df + 0.5) / (df + 0.5) + 1.0).ln();
            let mut pos = postings_base + p_rel as usize;
            let end = (pos + p_len as usize).min(data.len());
            let mut prev = 0u32;
            let mut first = true;
            while pos < end {
                let Some(delta) = read_varint(data, &mut pos) else {
                    break;
                };
                let Some(tf_u) = read_varint(data, &mut pos) else {
                    break;
                };
                let nid = if first {
                    first = false;
                    delta
                } else {
                    prev + delta
                };
                prev = nid;
                let ni = nid as usize;
                if ni < n {
                    // A doc-length table that stops short is a truncated file, not a reason
                    // to panic mid-question.
                    let Some(dl_u) = u32_at(dls_off + ni * 4) else {
                        break;
                    };
                    let dl = dl_u as f32;
                    let tf = tf_u as f32;
                    scores[ni] +=
                        q_mult * idf * (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / avgdl));
                }
            }
        }
        Some(scores)
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        Self::load_from_bytes(&fs::read(path)?)
    }

    pub fn load_from_bytes(data: &[u8]) -> io::Result<Self> {
        if data.starts_with(b"Z2C\0") {
            let bad = || io::Error::new(io::ErrorKind::InvalidData, "corrupt Z2C index");
            let u32_at = |o: usize| -> io::Result<u32> {
                Ok(u32::from_le_bytes(
                    data.get(o..o + 4).ok_or_else(bad)?.try_into().unwrap(),
                ))
            };
            let n_nodes = u32_at(4)? as usize;
            let n_edges = u32_at(8)? as usize;
            let files = u32_at(12)? as usize;
            let n_paths = u32_at(16)? as usize;
            let name_bytes_len = u32_at(20)? as usize;
            // Every node costs at least one byte in the kinds array, every edge one byte in
            // the ops array and every path two, so a count larger than the file is a corrupt
            // header. Without this, `Vec::with_capacity(n_nodes)` trusts the number and asks
            // the allocator for gigabytes -- an abort that no `Result` can catch.
            if n_nodes > data.len() || n_edges > data.len() || n_paths > data.len() / 2 {
                return Err(bad());
            }
            let mut pos = 24usize;
            pos += n_paths.div_ceil(8); // noise bitset
            let mut paths = Vec::with_capacity(n_paths);
            for _ in 0..n_paths {
                let pl =
                    u16::from_le_bytes(data.get(pos..pos + 2).ok_or_else(bad)?.try_into().unwrap())
                        as usize;
                pos += 2;
                let s = std::str::from_utf8(data.get(pos..pos + pl).ok_or_else(bad)?)
                    .map_err(|_| bad())?;
                pos += pl;
                paths.push(s.to_string());
            }
            let kinds_off = pos;
            let pids_off = kinds_off + n_nodes;
            let lines_off = pids_off + n_nodes * 4;
            let noffs_off = lines_off + n_nodes * 4;
            let nbytes_off = noffs_off + (n_nodes + 1) * 4;
            let out_off_pos = nbytes_off + name_bytes_len;
            let out_dst_pos = out_off_pos + (n_nodes + 1) * 4;
            let out_ops_pos = out_dst_pos + n_edges * 4;
            let in_off_pos = out_ops_pos + n_edges;

            let mut nodes = Vec::with_capacity(n_nodes);
            for i in 0..n_nodes {
                let kind = Kind::from_char(*data.get(kinds_off + i).ok_or_else(bad)? as char)
                    .ok_or_else(bad)?;
                let pid = u32_at(pids_off + i * 4)? as usize;
                let line = u32_at(lines_off + i * 4)?;
                let ns = u32_at(noffs_off + i * 4)? as usize;
                let ne = u32_at(noffs_off + (i + 1) * 4)? as usize;
                let name = std::str::from_utf8(
                    data.get(nbytes_off + ns..nbytes_off + ne).ok_or_else(bad)?,
                )
                .map_err(|_| bad())?
                .to_string();
                let p = paths.get(pid).cloned().unwrap_or_default();
                nodes.push(Node {
                    id: i as u32,
                    kind,
                    name,
                    path: p,
                    line,
                });
            }
            let mut edges = Vec::with_capacity(n_edges);
            let mut out_adj = Vec::with_capacity(n_nodes);
            let mut in_adj = Vec::with_capacity(n_nodes);
            let mut in_deg = vec![0u32; n_nodes];
            for i in 0..n_nodes {
                let os = u32_at(out_off_pos + i * 4)? as usize;
                let oe = u32_at(out_off_pos + (i + 1) * 4)? as usize;
                // A decreasing offset pair is a corrupt table; the subtraction used to
                // underflow here (a panic under `debug_assertions`, a huge capacity in
                // release), and `span` is also capped by the declared edge count so a
                // header cannot ask for more adjacency than there are edges.
                let span = oe.checked_sub(os).ok_or_else(bad)?;
                if span > n_edges {
                    return Err(bad());
                }
                let mut adj = Vec::with_capacity(span);
                for k in os..oe {
                    let dst = u32_at(out_dst_pos + k * 4)?;
                    let op = Op::from_char(*data.get(out_ops_pos + k).ok_or_else(bad)? as char)
                        .ok_or_else(bad)?;
                    adj.push((op, dst));
                    edges.push(Edge {
                        src: i as u32,
                        op,
                        dst,
                    });
                    if (dst as usize) < n_nodes {
                        in_deg[dst as usize] += 1;
                    }
                }
                out_adj.push(adj);
            }
            let _ = in_off_pos;
            for &deg in in_deg.iter().take(n_nodes) {
                in_adj.push(Vec::with_capacity(deg as usize));
            }
            for e in &edges {
                if (e.dst as usize) < n_nodes {
                    in_adj[e.dst as usize].push((e.op, e.src));
                }
            }
            return Ok(Graph {
                nodes,
                edges,
                out_adj,
                in_adj,
                files,
                edge_set: FxHashSet::default(),
            });
        }
        if data.starts_with(b"Z2B\0") {
            let mut pos = 4usize;
            let bad = || io::Error::new(io::ErrorKind::InvalidData, "corrupt Z2B index");
            let n_nodes = read_varint(data, &mut pos).ok_or_else(bad)? as usize;
            let n_edges = read_varint(data, &mut pos).ok_or_else(bad)? as usize;
            let files = read_varint(data, &mut pos).ok_or_else(bad)? as usize;
            let n_paths = read_varint(data, &mut pos).ok_or_else(bad)? as usize;

            let mut paths: Vec<String> = Vec::with_capacity(n_paths);
            for _ in 0..n_paths {
                let len = read_varint(data, &mut pos).ok_or_else(bad)? as usize;
                let s = std::str::from_utf8(data.get(pos..pos + len).ok_or_else(bad)?)
                    .map_err(|_| bad())?;
                pos += len;
                paths.push(s.to_string());
            }

            let mut g = Graph {
                nodes: Vec::with_capacity(n_nodes),
                edges: Vec::with_capacity(n_edges),
                out_adj: Vec::with_capacity(n_nodes),
                in_adj: Vec::with_capacity(n_nodes),
                files,
                edge_set: FxHashSet::default(), // skip HashSet rebuild on load (already deduplicated)
            };
            for id in 0..n_nodes {
                let kc = *data.get(pos).ok_or_else(bad)? as char;
                pos += 1;
                let kind = Kind::from_char(kc).ok_or_else(bad)?;
                let nlen = read_varint(data, &mut pos).ok_or_else(bad)? as usize;
                let name = std::str::from_utf8(data.get(pos..pos + nlen).ok_or_else(bad)?)
                    .map_err(|_| bad())?
                    .to_string();
                pos += nlen;
                let pid = read_varint(data, &mut pos).ok_or_else(bad)? as usize;
                let line = read_varint(data, &mut pos).ok_or_else(bad)?;
                let p = paths.get(pid).cloned().unwrap_or_default();
                g.nodes.push(Node {
                    id: id as u32,
                    kind,
                    name,
                    path: p,
                    line,
                });
            }
            // Two-pass exact-capacity edge load (zero reallocs across 60k+ edges)
            let edges_start = pos;
            let mut out_deg = vec![0u32; n_nodes];
            let mut in_deg = vec![0u32; n_nodes];
            for _ in 0..n_edges {
                let src = read_varint(data, &mut pos).ok_or_else(bad)? as usize;
                let _oc = *data.get(pos).ok_or_else(bad)?;
                pos += 1;
                let dst = read_varint(data, &mut pos).ok_or_else(bad)? as usize;
                if src < n_nodes && dst < n_nodes {
                    out_deg[src] += 1;
                    in_deg[dst] += 1;
                }
            }
            for i in 0..n_nodes {
                g.out_adj.push(Vec::with_capacity(out_deg[i] as usize));
                g.in_adj.push(Vec::with_capacity(in_deg[i] as usize));
            }
            pos = edges_start;
            for _ in 0..n_edges {
                let src = read_varint(data, &mut pos).ok_or_else(bad)?;
                let oc = *data.get(pos).ok_or_else(bad)? as char;
                pos += 1;
                let op = Op::from_char(oc).ok_or_else(bad)?;
                let dst = read_varint(data, &mut pos).ok_or_else(bad)?;
                if (src as usize) < n_nodes && (dst as usize) < n_nodes {
                    g.edges.push(Edge { src, op, dst });
                    g.out_adj[src as usize].push((op, dst));
                    g.in_adj[dst as usize].push((op, src));
                }
            }
            return Ok(g);
        }

        // Legacy Z2 text format fallback
        let raw = std::str::from_utf8(data)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid utf8 index"))?;
        let mut lines = raw.lines();
        let header = lines
            .next()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "empty index"))?;
        if !header.starts_with("Z2 ") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bad index header (rebuild with zincos b)",
            ));
        }
        let mut g = Graph::default();
        let mut in_edges = false;
        for line in lines {
            if line == "---" {
                in_edges = true;
                continue;
            }
            if !in_edges {
                let mut parts = line.splitn(4, '\t');
                let k = parts
                    .next()
                    .and_then(|s| s.chars().next())
                    .and_then(Kind::from_char);
                let name = parts.next();
                let p = parts.next();
                let ln = parts.next().and_then(|s| s.parse::<u32>().ok());
                if let (Some(kind), Some(name), Some(p), Some(line_no)) = (k, name, p, ln) {
                    g.add_node(kind, name.to_string(), p.to_string(), line_no);
                }
            } else {
                let mut parts = line.splitn(3, '\t');
                let src = parts.next().and_then(from_b36);
                let op = parts
                    .next()
                    .and_then(|s| s.chars().next())
                    .and_then(Op::from_char);
                let dst = parts.next().and_then(from_b36);
                if let (Some(s), Some(o), Some(d)) = (src, op, dst) {
                    g.add_edge(s, o, d);
                }
            }
        }
        Ok(g)
    }
}

fn atomic_write(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let (tmp, mut file) = {
        let mut attempt = 0u64;
        loop {
            let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = if seq == 0 {
                std::path::PathBuf::from(format!("{}.tmp.{pid}.{nanos}", path.display()))
            } else {
                std::path::PathBuf::from(format!("{}.tmp.{pid}.{nanos}.{seq}", path.display()))
            };
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(f) => break (candidate, f),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 64 => {
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    };

    if let Err(e) = file.write_all(data).and_then(|()| file.flush()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    drop(file);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}
