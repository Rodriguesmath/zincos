use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::hash::{BuildHasherDefault, Hasher};
use std::io;
use std::path::Path;

/// Ultra-fast non-cryptographic hasher (rustc FxHash pattern, 0 external deps).
#[derive(Default)]
pub struct FxHasher {
    hash: u64,
}

const FX_K: u64 = 0x517cc1b727220a95;

impl FxHasher {
    #[inline]
    fn add_to_hash(&mut self, i: u64) {
        self.hash = (self.hash.rotate_left(5) ^ i).wrapping_mul(FX_K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            self.add_to_hash(u64::from_ne_bytes(bytes[..8].try_into().unwrap()));
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            self.add_to_hash(u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as u64);
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            self.add_to_hash(u16::from_ne_bytes(bytes[..2].try_into().unwrap()) as u64);
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add_to_hash(b as u64);
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add_to_hash(i as u64);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add_to_hash(i);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add_to_hash(i as u64);
    }
}

pub type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub type FxHashSet<T> = HashSet<T, BuildHasherDefault<FxHasher>>;

#[inline]
pub fn write_varint(out: &mut Vec<u8>, mut v: u32) {
    while v >= 0x80 {
        out.push(((v as u8) & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

#[inline]
pub fn read_varint(data: &[u8], pos: &mut usize) -> Option<u32> {
    let mut res = 0u32;
    let mut shift = 0u32;
    while *pos < data.len() {
        let b = data[*pos];
        *pos += 1;
        res |= ((b & 0x7f) as u32) << shift;
        if b < 0x80 {
            return Some(res);
        }
        shift += 7;
        if shift >= 35 {
            return None;
        }
    }
    None
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Class,
    Fn,
    Type,
    Heading,
    Val,
}

impl Kind {
    pub fn as_char(self) -> char {
        match self {
            Kind::File => 'F',
            Kind::Class => 'C',
            Kind::Fn => 'f',
            Kind::Type => 't',
            Kind::Heading => 'm',
            Kind::Val => 'v',
        }
    }

    pub fn from_char(c: char) -> Option<Self> {
        match c {
            'F' => Some(Kind::File),
            'C' => Some(Kind::Class),
            'f' => Some(Kind::Fn),
            't' => Some(Kind::Type),
            'm' => Some(Kind::Heading),
            'v' => Some(Kind::Val),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    Call,
    Import,
    Extend,
    Define,
    Export,
}

impl Op {
    pub fn as_char(self) -> char {
        match self {
            Op::Call => '>',
            Op::Import => 'i',
            Op::Extend => 'e',
            Op::Define => 'd',
            Op::Export => 'x',
        }
    }

    pub fn from_char(c: char) -> Option<Self> {
        match c {
            '>' => Some(Op::Call),
            'i' => Some(Op::Import),
            'e' => Some(Op::Extend),
            'd' => Some(Op::Define),
            'x' => Some(Op::Export),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Node {
    pub id: u32,
    pub kind: Kind,
    pub name: String,
    pub path: String,
    pub line: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Edge {
    pub src: u32,
    pub op: Op,
    pub dst: u32,
}

impl Edge {
    fn as_key(self) -> u64 {
        ((self.src as u64) << 36) | ((self.dst as u64) << 4) | (self.op as u64)
    }
}

#[derive(Default)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub out_adj: Vec<Vec<(Op, u32)>>,
    pub in_adj: Vec<Vec<(Op, u32)>>,
    pub files: usize,
    edge_set: FxHashSet<u64>,
}

impl Graph {
    pub fn add_node(&mut self, kind: Kind, name: String, path: String, line: u32) -> u32 {
        let id = self.nodes.len() as u32;
        if kind == Kind::File {
            self.files += 1;
        }
        self.nodes.push(Node { id, kind, name, path, line });
        self.out_adj.push(Vec::new());
        self.in_adj.push(Vec::new());
        id
    }

    pub fn add_edge(&mut self, src: u32, op: Op, dst: u32) {
        if src == dst || src as usize >= self.nodes.len() || dst as usize >= self.nodes.len() {
            return;
        }
        let e = Edge { src, op, dst };
        if self.edge_set.insert(e.as_key()) {
            self.edges.push(e);
            self.out_adj[src as usize].push((op, dst));
            self.in_adj[dst as usize].push((op, src));
        }
    }

    pub fn degree(&self, id: u32) -> usize {
        self.out_adj[id as usize].len() + self.in_adj[id as usize].len()
    }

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
        let noise_bytes_len = (n_paths + 7) / 8;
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
        for &v in &path_ids { out.extend_from_slice(&v.to_le_bytes()); }
        for &v in &lines { out.extend_from_slice(&v.to_le_bytes()); }
        for &v in &name_offs { out.extend_from_slice(&v.to_le_bytes()); }
        out.extend_from_slice(&name_bytes);
        for &v in &out_off { out.extend_from_slice(&v.to_le_bytes()); }
        for &v in &out_dst { out.extend_from_slice(&v.to_le_bytes()); }
        out.extend_from_slice(&out_ops);
        for &v in &in_off { out.extend_from_slice(&v.to_le_bytes()); }
        for &v in &in_dst { out.extend_from_slice(&v.to_le_bytes()); }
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
            if is_file {
                if exact_name == "__init__" || exact_name == "index" || exact_name == "mod" {
                    if let Some((parent, _)) = node.path.rsplit_once('/') {
                        let dir_name = parent.rsplit('/').next().unwrap_or(parent);
                        toks.extend(crate::dsl::split_ident_tokens(dir_name));
                    }
                }
            }
            for t in toks.iter() {
                if t.len() >= 2 && !crate::dsl::is_q_stop(t.as_str()) && t.as_str() != exact_name.as_str() {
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

        let avgdl = if n > 0 { total_dl as f32 / n as f32 } else { 1.0 };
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
            if tb.len() > 255 { continue; }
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
        for &dl in &dls { out.extend_from_slice(&dl.to_le_bytes()); }
        for &off in &term_offs { out.extend_from_slice(&off.to_le_bytes()); }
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
        let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
        let n = u32_at(6) as usize;
        if n != n_nodes || n == 0 {
            return None;
        }
        let avgdl = f32::from_le_bytes(data[10..14].try_into().unwrap()).max(1.0);
        let n_terms = u32_at(14) as usize;
        let dls_off = u32_at(18) as usize;
        let tdir_off = u32_at(22) as usize;
        let terms_off = u32_at(26) as usize;
        if n_terms == 0 {
            return Some(vec![0.0f32; n]);
        }
        let last_t_off = terms_off + u32_at(tdir_off + (n_terms - 1) * 4) as usize;
        let last_tlen = data[last_t_off] as usize;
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
            if raw.len() >= 4 && (raw.contains('_') || raw.chars().skip(1).any(|c| c.is_ascii_uppercase())) {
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
            let Some((df_u, p_rel, p_len)) = found else { continue };
            let df = df_u as f32;
            let idf = ((n_f - df + 0.5) / (df + 0.5) + 1.0).ln();
            let mut pos = postings_base + p_rel as usize;
            let end = (pos + p_len as usize).min(data.len());
            let mut prev = 0u32;
            let mut first = true;
            while pos < end {
                let Some(delta) = read_varint(&data, &mut pos) else { break };
                let Some(tf_u) = read_varint(&data, &mut pos) else { break };
                let nid = if first { first = false; delta } else { prev + delta };
                prev = nid;
                let ni = nid as usize;
                if ni < n {
                    let dl = u32_at(dls_off + ni * 4) as f32;
                    let tf = tf_u as f32;
                    scores[ni] += q_mult * idf * (tf * (k1 + 1.0))
                        / (tf + k1 * (1.0 - b + b * dl / avgdl));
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
                Ok(u32::from_le_bytes(data.get(o..o + 4).ok_or_else(bad)?.try_into().unwrap()))
            };
            let n_nodes = u32_at(4)? as usize;
            let n_edges = u32_at(8)? as usize;
            let files = u32_at(12)? as usize;
            let n_paths = u32_at(16)? as usize;
            let name_bytes_len = u32_at(20)? as usize;
            let mut pos = 24usize;
            pos += (n_paths + 7) / 8; // noise bitset
            let mut paths = Vec::with_capacity(n_paths);
            for _ in 0..n_paths {
                let pl = u16::from_le_bytes(data.get(pos..pos + 2).ok_or_else(bad)?.try_into().unwrap()) as usize;
                pos += 2;
                let s = std::str::from_utf8(data.get(pos..pos + pl).ok_or_else(bad)?).map_err(|_| bad())?;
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
                let kind = Kind::from_char(*data.get(kinds_off + i).ok_or_else(bad)? as char).ok_or_else(bad)?;
                let pid = u32_at(pids_off + i * 4)? as usize;
                let line = u32_at(lines_off + i * 4)?;
                let ns = u32_at(noffs_off + i * 4)? as usize;
                let ne = u32_at(noffs_off + (i + 1) * 4)? as usize;
                let name = std::str::from_utf8(data.get(nbytes_off + ns..nbytes_off + ne).ok_or_else(bad)?)
                    .map_err(|_| bad())?
                    .to_string();
                let p = paths.get(pid).cloned().unwrap_or_default();
                nodes.push(Node { id: i as u32, kind, name, path: p, line });
            }
            let mut edges = Vec::with_capacity(n_edges);
            let mut out_adj = Vec::with_capacity(n_nodes);
            let mut in_adj = Vec::with_capacity(n_nodes);
            let mut in_deg = vec![0u32; n_nodes];
            for i in 0..n_nodes {
                let os = u32_at(out_off_pos + i * 4)? as usize;
                let oe = u32_at(out_off_pos + (i + 1) * 4)? as usize;
                let mut adj = Vec::with_capacity(oe - os);
                for k in os..oe {
                    let dst = u32_at(out_dst_pos + k * 4)?;
                    let op = Op::from_char(*data.get(out_ops_pos + k).ok_or_else(bad)? as char).ok_or_else(bad)?;
                    adj.push((op, dst));
                    edges.push(Edge { src: i as u32, op, dst });
                    if (dst as usize) < n_nodes { in_deg[dst as usize] += 1; }
                }
                out_adj.push(adj);
            }
            let _ = in_off_pos;
            for i in 0..n_nodes {
                in_adj.push(Vec::with_capacity(in_deg[i] as usize));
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
                g.nodes.push(Node { id: id as u32, kind, name, path: p, line });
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
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad index header (rebuild with zincos b)"));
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
                let k = parts.next().and_then(|s| s.chars().next()).and_then(Kind::from_char);
                let name = parts.next();
                let p = parts.next();
                let ln = parts.next().and_then(|s| s.parse::<u32>().ok());
                if let (Some(kind), Some(name), Some(p), Some(line_no)) = (k, name, p, ln) {
                    g.add_node(kind, name.to_string(), p.to_string(), line_no);
                }
            } else {
                let mut parts = line.splitn(3, '\t');
                let src = parts.next().and_then(from_b36);
                let op = parts.next().and_then(|s| s.chars().next()).and_then(Op::from_char);
                let dst = parts.next().and_then(from_b36);
                if let (Some(s), Some(o), Some(d)) = (src, op, dst) {
                    g.add_edge(s, o, d);
                }
            }
        }
        Ok(g)
    }

    pub fn bfs(&self, start: u32, max_depth: usize, outgoing: bool, limit: usize) -> (Vec<u32>, Vec<Edge>) {
        let mut seen = HashSet::new();
        let mut order = Vec::new();
        let mut edges = Vec::new();
        let mut q = VecDeque::new();
        if start as usize >= self.nodes.len() {
            return (order, edges);
        }
        seen.insert(start);
        order.push(start);
        q.push_back((start, 0usize));
        while let Some((u, d)) = q.pop_front() {
            if d >= max_depth || order.len() >= limit {
                continue;
            }
            let nbrs = if outgoing {
                &self.out_adj[u as usize]
            } else {
                &self.in_adj[u as usize]
            };
            for &(op, v) in nbrs {
                let e = if outgoing {
                    Edge { src: u, op, dst: v }
                } else {
                    Edge { src: v, op, dst: u }
                };
                if seen.insert(v) {
                    if order.len() >= limit {
                        break;
                    }
                    order.push(v);
                    edges.push(e);
                    q.push_back((v, d + 1));
                } else if order.len() < limit {
                    edges.push(e);
                }
            }
        }
        (order, edges)
    }

    pub fn shortest_path(&self, src: u32, dst: u32) -> Option<(Vec<u32>, Vec<Edge>, bool)> {
        if src as usize >= self.nodes.len() || dst as usize >= self.nodes.len() {
            return None;
        }
        if src == dst {
            return Some((vec![src], vec![], true));
        }
        if let Some((nodes, edges)) = self.find_path(src, dst, true) {
            return Some((nodes, edges, true));
        }
        self.find_path(src, dst, false).map(|(n, e)| (n, e, false))
    }

    fn find_path(&self, src: u32, dst: u32, directed: bool) -> Option<(Vec<u32>, Vec<Edge>)> {
        let mut prev: HashMap<u32, (u32, Edge)> = HashMap::new();
        let mut seen = HashSet::new();
        let mut q = VecDeque::new();
        seen.insert(src);
        q.push_back(src);
        while let Some(u) = q.pop_front() {
            if u == dst {
                let mut nodes = vec![dst];
                let mut edges = Vec::new();
                let mut cur = dst;
                while cur != src {
                    let &(p, e) = prev.get(&cur)?;
                    edges.push(e);
                    nodes.push(p);
                    cur = p;
                }
                nodes.reverse();
                edges.reverse();
                return Some((nodes, edges));
            }
            for &(op, v) in &self.out_adj[u as usize] {
                if seen.insert(v) {
                    prev.insert(v, (u, Edge { src: u, op, dst: v }));
                    q.push_back(v);
                }
            }
            if !directed {
                for &(op, v) in &self.in_adj[u as usize] {
                    if seen.insert(v) {
                        prev.insert(v, (u, Edge { src: v, op, dst: u }));
                        q.push_back(v);
                    }
                }
            }
        }
        None
    }

    pub fn is_noise_path(p: &str) -> bool {
        Self::is_noise_path_inner(p, true)
    }

    pub fn is_non_test_noise(p: &str) -> bool {
        Self::is_noise_path_inner(p, false)
    }

    fn is_noise_path_inner(p: &str, include_tests: bool) -> bool {
        // Zero-alloc ASCII case-insensitive check
        let mut parts = p.split('/').peekable();
        while let Some(seg) = parts.next() {
            let is_last = parts.peek().is_none();
            if !is_last {
                if (include_tests
                    && (seg.eq_ignore_ascii_case("tests")
                        || seg.eq_ignore_ascii_case("testing")
                        || seg.eq_ignore_ascii_case("test")
                        || seg.eq_ignore_ascii_case("testutils")
                        || seg.eq_ignore_ascii_case("mocks")
                        || seg.eq_ignore_ascii_case("testdata")
                        || seg.eq_ignore_ascii_case("fixtures")))
                    || seg.eq_ignore_ascii_case("extern")
                    || seg.eq_ignore_ascii_case("vendor")
                    || seg.eq_ignore_ascii_case("_vendor")
                    || seg.eq_ignore_ascii_case("vendored")
                    || seg.eq_ignore_ascii_case("third_party")
                    || seg.eq_ignore_ascii_case("3rdparty")
                    || seg.eq_ignore_ascii_case("examples")
                    || seg.eq_ignore_ascii_case("example")
                    || seg.eq_ignore_ascii_case("doc")
                    || seg.eq_ignore_ascii_case("docs")
                    || seg.eq_ignore_ascii_case("benchmarks")
                    || seg.eq_ignore_ascii_case("benchmark")
                    || seg.eq_ignore_ascii_case("benches")
                    || seg.eq_ignore_ascii_case("galleries")
                    || seg.eq_ignore_ascii_case("gallery")
                    || seg.eq_ignore_ascii_case("demos")
                    || seg.eq_ignore_ascii_case("demo")
                    || seg.eq_ignore_ascii_case("notebooks")
                    || seg.eq_ignore_ascii_case("tutorials")
                    || seg.eq_ignore_ascii_case("tutorial")
                    || seg.eq_ignore_ascii_case("release")
                {
                    return true;
                }
            } else {
                let b = seg.as_bytes();
                let starts = |pre: &[u8]| b.len() >= pre.len() && b[..pre.len()].eq_ignore_ascii_case(pre);
                let ends = |suf: &[u8]| b.len() >= suf.len() && b[b.len() - suf.len()..].eq_ignore_ascii_case(suf);
                if (include_tests
                    && (starts(b"test_")
                        || starts(b"mock_")
                        || ends(b"_test.go")
                        || ends(b"_test.rs")
                        || ends(b"_test.js")
                        || ends(b"_test.ts")))
                    || ends(b".md")
                    || ends(b".min.js")
                    || ends(b".bundle.js")
                    || (ends(b".js") && (starts(b"jquery") || starts(b"bootstrap")))
                    || seg.eq_ignore_ascii_case("fabfile.py")
                    || seg.eq_ignore_ascii_case("print_versions.py")
                    || seg.eq_ignore_ascii_case("show_versions.py")
                {
                    return true;
                }
                if seg.len() >= 6 {
                    let low = seg.to_ascii_lowercase();
                    if low.contains("changelog")
                        || low.contains(".stories.")
                        || (include_tests && (low.contains(".test.") || low.contains(".spec.")))
                    {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn is_noise_node(&self, id: u32) -> bool {
        let n = &self.nodes[id as usize];
        if n.kind == Kind::Heading {
            return true;
        }
        Self::is_noise_path(&n.path)
    }

    /// Zero-String-alloc SoA + CSR loader for `Z2C` (pre-computed flat CSR, 0 varint decode!)
    /// with fallback for legacy `Z2B` indexes.
    pub fn load_fast_loc<'a>(data: &'a [u8]) -> Option<FastLocGraph<'a>> {
        if data.starts_with(b"Z2C\0") && data.len() >= 24 {
            let u32_at = |o: usize| u32::from_le_bytes(data[o..o + 4].try_into().unwrap());
            let n_nodes = u32_at(4) as usize;
            let n_edges = u32_at(8) as usize;
            let n_paths = u32_at(16) as usize;
            let name_bytes_len = u32_at(20) as usize;
            let mut pos = 24usize;
            let noise_len = (n_paths + 7) / 8;
            let noise_bits = data.get(pos..pos + noise_len)?;
            pos += noise_len;
            let mut path_noise = Vec::with_capacity(n_paths);
            for i in 0..n_paths {
                path_noise.push((noise_bits[i / 8] & (1u8 << (i & 7))) != 0);
            }
            let mut paths = Vec::with_capacity(n_paths);
            for _ in 0..n_paths {
                let pl = u16::from_le_bytes(data.get(pos..pos + 2)?.try_into().unwrap()) as usize;
                pos += 2;
                let s = std::str::from_utf8(data.get(pos..pos + pl)?).ok()?;
                pos += pl;
                paths.push(s);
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
            let in_dst_pos = in_off_pos + (n_nodes + 1) * 4;
            if in_dst_pos + n_edges * 4 > data.len() {
                return None;
            }
            let read_u32_vec = |off: usize, count: usize| -> Vec<u32> {
                data[off..off + count * 4]
                    .chunks_exact(4)
                    .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
                    .collect()
            };
            let kinds = data[kinds_off..kinds_off + n_nodes].to_vec();
            let path_ids = read_u32_vec(pids_off, n_nodes);
            let lines = read_u32_vec(lines_off, n_nodes);
            let noffs = read_u32_vec(noffs_off, n_nodes + 1);
            let mut names = Vec::with_capacity(n_nodes);
            for i in 0..n_nodes {
                let ns = noffs[i] as usize;
                let ne = noffs[i + 1] as usize;
                names.push(&data[nbytes_off + ns..nbytes_off + ne]);
            }
            let out_off = read_u32_vec(out_off_pos, n_nodes + 1);
            let out_dst = read_u32_vec(out_dst_pos, n_edges);
            let in_off = read_u32_vec(in_off_pos, n_nodes + 1);
            let in_dst = read_u32_vec(in_dst_pos, n_edges);
            return Some(FastLocGraph {
                paths,
                path_noise,
                kinds,
                names,
                path_ids,
                lines,
                out_off,
                out_dst,
                in_off,
                in_dst,
            });
        }
        if !data.starts_with(b"Z2B\0") {
            return None;
        }
        let mut pos = 4usize;
        let n_nodes = read_varint(data, &mut pos)? as usize;
        let n_edges = read_varint(data, &mut pos)? as usize;
        let _files = read_varint(data, &mut pos)? as usize;
        let n_paths = read_varint(data, &mut pos)? as usize;

        let mut paths = Vec::with_capacity(n_paths);
        let mut path_noise = Vec::with_capacity(n_paths);
        for _ in 0..n_paths {
            let len = read_varint(data, &mut pos)? as usize;
            let s = std::str::from_utf8(data.get(pos..pos + len)?).ok()?;
            pos += len;
            path_noise.push(Self::is_noise_path(s));
            paths.push(s);
        }

        let mut kinds = Vec::with_capacity(n_nodes);
        let mut names = Vec::with_capacity(n_nodes);
        let mut path_ids = Vec::with_capacity(n_nodes);
        let mut lines = Vec::with_capacity(n_nodes);
        for _ in 0..n_nodes {
            let kc = *data.get(pos)?;
            pos += 1;
            let nlen = read_varint(data, &mut pos)? as usize;
            let nb = data.get(pos..pos + nlen)?;
            pos += nlen;
            let pid = read_varint(data, &mut pos)?;
            let ln = read_varint(data, &mut pos)?;
            kinds.push(kc);
            names.push(nb);
            path_ids.push(pid);
            lines.push(ln);
        }

        // Two-pass flat CSR build (zero per-node Vec allocations)
        let edges_start = pos;
        let mut out_off = vec![0u32; n_nodes + 1];
        let mut in_off = vec![0u32; n_nodes + 1];
        for _ in 0..n_edges {
            let src = read_varint(data, &mut pos)? as usize;
            pos += 1; // op
            let dst = read_varint(data, &mut pos)? as usize;
            if src < n_nodes && dst < n_nodes {
                out_off[src + 1] += 1;
                in_off[dst + 1] += 1;
            }
        }
        for i in 0..n_nodes {
            out_off[i + 1] += out_off[i];
            in_off[i + 1] += in_off[i];
        }
        let mut out_dst = vec![0u32; out_off[n_nodes] as usize];
        let mut in_dst = vec![0u32; in_off[n_nodes] as usize];
        let mut out_cur = out_off[..n_nodes].to_vec();
        let mut in_cur = in_off[..n_nodes].to_vec();
        pos = edges_start;
        for _ in 0..n_edges {
            let src = read_varint(data, &mut pos)? as usize;
            pos += 1; // op
            let dst = read_varint(data, &mut pos)? as usize;
            if src < n_nodes && dst < n_nodes {
                let oi = out_cur[src] as usize;
                out_dst[oi] = dst as u32;
                out_cur[src] += 1;
                let ii = in_cur[dst] as usize;
                in_dst[ii] = src as u32;
                in_cur[dst] += 1;
            }
        }

        Some(FastLocGraph {
            paths,
            path_noise,
            kinds,
            names,
            path_ids,
            lines,
            out_off,
            out_dst,
            in_off,
            in_dst,
        })
    }

    pub fn top_hubs(&self, limit: usize, kind_filter: Option<Kind>) -> Vec<u32> {
        let ranks = self.pagerank(20, 0.85);
        let mut ids: Vec<u32> = self
            .nodes
            .iter()
            .filter(|n| !self.is_noise_node(n.id) && kind_filter.map_or(true, |k| n.kind == k))
            .map(|n| n.id)
            .collect();
        ids.sort_by(|&a, &b| {
            ranks[b as usize]
                .partial_cmp(&ranks[a as usize])
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(self.degree(b).cmp(&self.degree(a)))
                .then(a.cmp(&b))
        });
        ids.truncate(limit);
        ids
    }

    /// Global denoised PageRank (damping=0.85).
    pub fn pagerank(&self, iters: usize, damping: f32) -> Vec<f32> {
        self.pagerank_seeded(iters, damping, None)
    }

    /// Personalized PageRank (PPR) when `seeds` is Some(normalized weights), or global denoised PR.
    pub fn pagerank_seeded(&self, iters: usize, damping: f32, seeds: Option<&[f32]>) -> Vec<f32> {
        let n = self.nodes.len();
        if n == 0 {
            return Vec::new();
        }
        let mut teleport = vec![0.0f32; n];
        if let Some(s) = seeds {
            let sum: f32 = s.iter().copied().sum();
            if sum > 0.0 {
                let inv_sum = 1.0 / sum;
                // Forward Push (Andersen et al. / SpeedPPR Gauss-Seidel) for seeded PPR:
                // only expands active nodes with residual/deg > eps instead of 16 global sweeps.
                let alpha = 1.0 - damping;
                let eps = 1e-4f32;
                let mut pi = vec![0.0f32; n];
                let mut res = vec![0.0f32; n];
                let mut in_q = vec![false; n];
                let mut q = VecDeque::new();
                for (i, &w) in s.iter().enumerate() {
                    if w > 0.0 {
                        let rw = w * inv_sum;
                        res[i] = rw;
                        let deg = self.out_adj[i].len() + self.in_adj[i].len();
                        if deg == 0 || rw > eps * deg as f32 {
                            in_q[i] = true;
                            q.push_back(i);
                        }
                    }
                }
                let max_pushes = (n * 8).max(2048);
                let mut pushes = 0usize;
                while let Some(u) = q.pop_front() {
                    in_q[u] = false;
                    let ru = res[u];
                    if ru <= 0.0 {
                        continue;
                    }
                    res[u] = 0.0;
                    pi[u] += alpha * ru;
                    let deg = self.out_adj[u].len() + self.in_adj[u].len();
                    if deg > 0 && pushes < max_pushes {
                        pushes += 1;
                        let push_val = damping * ru / deg as f32;
                        for &(_, v) in &self.out_adj[u] {
                            let vi = v as usize;
                            res[vi] += push_val;
                            if !in_q[vi] {
                                let vd = self.out_adj[vi].len() + self.in_adj[vi].len();
                                if vd == 0 || res[vi] > eps * vd as f32 {
                                    in_q[vi] = true;
                                    q.push_back(vi);
                                }
                            }
                        }
                        for &(_, v) in &self.in_adj[u] {
                            let vi = v as usize;
                            res[vi] += push_val;
                            if !in_q[vi] {
                                let vd = self.out_adj[vi].len() + self.in_adj[vi].len();
                                if vd == 0 || res[vi] > eps * vd as f32 {
                                    in_q[vi] = true;
                                    q.push_back(vi);
                                }
                            }
                        }
                    }
                }
                return pi;
            }
        }
        if teleport.iter().all(|&x| x == 0.0) {
            let active: Vec<usize> = (0..n).filter(|&i| !self.is_noise_node(i as u32)).collect();
            if !active.is_empty() {
                let w = 1.0 / active.len() as f32;
                for i in active {
                    teleport[i] = w;
                }
            } else {
                let w = 1.0 / n as f32;
                teleport.fill(w);
            }
        }

        let mut rank = teleport.clone();
        let mut next = vec![0.0f32; n];
        for _ in 0..iters {
            for i in 0..n {
                next[i] = (1.0 - damping) * teleport[i];
            }
            let mut dangling = 0.0f32;
            for u in 0..n {
                if seeds.is_none() && self.is_noise_node(u as u32) {
                    continue;
                }
                let nbrs_out = &self.out_adj[u];
                let nbrs_in = &self.in_adj[u];
                let deg = nbrs_out.len() + nbrs_in.len();
                if deg == 0 {
                    dangling += rank[u];
                    continue;
                }
                let share = damping * rank[u] / deg as f32;
                for &(_, v) in nbrs_out {
                    next[v as usize] += share;
                }
                for &(_, v) in nbrs_in {
                    next[v as usize] += share;
                }
            }
            let d_share = damping * dangling;
            for i in 0..n {
                next[i] += d_share * teleport[i];
            }
            std::mem::swap(&mut rank, &mut next);
        }
        rank
    }

    /// Deterministic k-core decomposition (O(V+E) iterative peeling) over non-noise nodes.
    pub fn top_kcore(&self, limit: usize) -> Vec<(u32, usize)> {
        let n = self.nodes.len();
        let mut deg = vec![0usize; n];
        let mut active = vec![false; n];
        let mut remaining = 0usize;
        for u in 0..n {
            if self.is_noise_node(u as u32) {
                continue;
            }
            let mut d = 0usize;
            for &(_, v) in self.out_adj[u].iter().chain(self.in_adj[u].iter()) {
                if !self.is_noise_node(v) {
                    d += 1;
                }
            }
            deg[u] = d;
            active[u] = true;
            remaining += 1;
        }
        let mut core = vec![0usize; n];
        let mut k = 0usize;
        while remaining > 0 {
            let mut min_d = usize::MAX;
            for u in 0..n {
                if active[u] && deg[u] < min_d {
                    min_d = deg[u];
                }
            }
            if min_d > k {
                k = min_d;
            }
            let mut stack: Vec<usize> = (0..n).filter(|&u| active[u] && deg[u] <= k).collect();
            while let Some(u) = stack.pop() {
                if !active[u] {
                    continue;
                }
                active[u] = false;
                core[u] = k;
                remaining -= 1;
                for &(_, v) in self.out_adj[u].iter().chain(self.in_adj[u].iter()) {
                    let vi = v as usize;
                    if active[vi] && deg[vi] > 0 {
                        deg[vi] -= 1;
                        if deg[vi] <= k {
                            stack.push(vi);
                        }
                    }
                }
            }
        }
        let mut res: Vec<(u32, usize)> = (0..n)
            .filter(|&u| !self.is_noise_node(u as u32) && core[u] > 0)
            .map(|u| (u as u32, core[u]))
            .collect();
        res.sort_by(|a, b| b.1.cmp(&a.1).then(self.degree(b.0).cmp(&self.degree(a.0))).then(a.0.cmp(&b.0)));
        res.truncate(limit);
        res
    }

    /// Reassign node IDs in descending denoised PageRank order so real code hubs get 1-char IDs (0..z).
    pub fn reorder_by_pagerank(&self) -> Self {
        let n = self.nodes.len();
        if n <= 1 {
            let mut g = Graph::default();
            for node in &self.nodes {
                g.add_node(node.kind, node.name.clone(), node.path.clone(), node.line);
            }
            for e in &self.edges {
                g.add_edge(e.src, e.op, e.dst);
            }
            return g;
        }
        let ranks = self.pagerank(8, 0.85);
        let noise: Vec<bool> = (0..n as u32).map(|i| self.is_noise_node(i)).collect();
        let mut order: Vec<u32> = (0..n as u32).collect();
        order.sort_unstable_by(|&a, &b| {
            noise[a as usize]
                .cmp(&noise[b as usize])
                .then(
                    ranks[b as usize]
                        .partial_cmp(&ranks[a as usize])
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
                .then(self.degree(b).cmp(&self.degree(a)))
                .then(a.cmp(&b))
        });
        let mut remap = vec![0u32; n];
        let mut nodes = Vec::with_capacity(n);
        for (new_id, &old_id) in order.iter().enumerate() {
            remap[old_id as usize] = new_id as u32;
            let node = &self.nodes[old_id as usize];
            nodes.push(Node {
                id: new_id as u32,
                kind: node.kind,
                name: node.name.clone(),
                path: node.path.clone(),
                line: node.line,
            });
        }
        let mut out_deg = vec![0u32; n];
        let mut in_deg = vec![0u32; n];
        let mut edges = Vec::with_capacity(self.edges.len());
        for e in &self.edges {
            let s = remap[e.src as usize];
            let d = remap[e.dst as usize];
            edges.push(Edge { src: s, op: e.op, dst: d });
            out_deg[s as usize] += 1;
            in_deg[d as usize] += 1;
        }
        let mut out_adj = Vec::with_capacity(n);
        let mut in_adj = Vec::with_capacity(n);
        for i in 0..n {
            out_adj.push(Vec::with_capacity(out_deg[i] as usize));
            in_adj.push(Vec::with_capacity(in_deg[i] as usize));
        }
        for e in &edges {
            out_adj[e.src as usize].push((e.op, e.dst));
            in_adj[e.dst as usize].push((e.op, e.src));
        }
        Graph {
            nodes,
            edges,
            out_adj,
            in_adj,
            files: self.files,
            edge_set: FxHashSet::default(), // already deduplicated
        }
    }
}

/// Reusable scratch arena for zero-alloc Forward Push PPR with touched-set clearing (FORA+/SpeedPPR style).
pub struct PprScratch {
    pub pi: Vec<f32>,
    res: Vec<f32>,
    in_q: Vec<bool>,
    seen: Vec<u32>,
    gen: u32,
    touched: Vec<usize>,
    q: VecDeque<usize>,
}

impl PprScratch {
    pub fn new(n: usize) -> Self {
        Self {
            pi: vec![0.0f32; n],
            res: vec![0.0f32; n],
            in_q: vec![false; n],
            seen: vec![0u32; n],
            gen: 0,
            touched: Vec::with_capacity(n.min(4096)),
            q: VecDeque::with_capacity(1024),
        }
    }

    pub fn ensure_len(&mut self, n: usize) {
        if self.pi.len() < n {
            self.pi.resize(n, 0.0);
            self.res.resize(n, 0.0);
            self.in_q.resize(n, false);
            self.seen.resize(n, 0);
        }
    }

    #[inline]
    fn begin(&mut self) {
        for u in self.touched.drain(..) {
            self.pi[u] = 0.0;
            self.res[u] = 0.0;
            self.in_q[u] = false;
        }
        self.q.clear();
        self.gen = self.gen.wrapping_add(1);
        if self.gen == 0 {
            self.seen.fill(0);
            self.gen = 1;
        }
    }

    #[inline]
    fn touch(&mut self, u: usize) {
        if self.seen[u] != self.gen {
            self.seen[u] = self.gen;
            self.touched.push(u);
        }
    }
}

/// Owned RAM-resident SoA + flat CSR graph (zero `load_fast_loc` per query, zero clone).
pub struct OwnedFastLoc {
    pub paths: Vec<String>,
    pub path_noise: Vec<bool>,
    pub kinds: Vec<u8>,
    pub names: Vec<Vec<u8>>,
    pub path_ids: Vec<u32>,
    #[allow(dead_code)]
    pub lines: Vec<u32>,
    pub out_off: Vec<u32>,
    pub out_dst: Vec<u32>,
    pub in_off: Vec<u32>,
    pub in_dst: Vec<u32>,
    pub pid_of: FxHashMap<String, usize>,
}

impl OwnedFastLoc {
    pub fn from_bytes(data: &[u8]) -> Option<Self> {
        let fg = Graph::load_fast_loc(data)?;
        let paths: Vec<String> = fg.paths.into_iter().map(str::to_string).collect();
        let mut pid_of = FxHashMap::default();
        pid_of.reserve(paths.len());
        for (i, p) in paths.iter().enumerate() {
            pid_of.insert(p.clone(), i);
        }
        Some(Self {
            paths,
            path_noise: fg.path_noise,
            kinds: fg.kinds,
            names: fg.names.into_iter().map(|b| b.to_vec()).collect(),
            path_ids: fg.path_ids,
            lines: fg.lines,
            out_off: fg.out_off,
            out_dst: fg.out_dst,
            in_off: fg.in_off,
            in_dst: fg.in_dst,
            pid_of,
        })
    }

    #[inline]
    pub fn n_nodes(&self) -> usize {
        self.kinds.len()
    }

    #[inline]
    pub fn is_noise(&self, i: usize) -> bool {
        self.kinds[i] == b'm' || *self.path_noise.get(self.path_ids[i] as usize).unwrap_or(&false)
    }

    #[inline]
    pub fn degree(&self, u: usize) -> usize {
        (self.out_off[u + 1] - self.out_off[u] + self.in_off[u + 1] - self.in_off[u]) as usize
    }

    /// Zero-alloc Forward Push PPR into `sc.pi` using touched-set clearing.
    pub fn ppr_forward_push_scratch(&self, seeds: &[f32], damping: f32, sc: &mut PprScratch) {
        let n = self.n_nodes();
        sc.ensure_len(n);
        sc.begin();
        let sum: f32 = seeds.iter().copied().sum();
        if n == 0 || sum <= 0.0 {
            return;
        }
        let inv_sum = 1.0 / sum;
        let alpha = 1.0 - damping;
        let eps = 1e-4f32;
        for (i, &w) in seeds.iter().enumerate() {
            if w > 0.0 {
                let rw = w * inv_sum;
                sc.touch(i);
                sc.res[i] = rw;
                let deg = self.degree(i);
                if deg == 0 || rw > eps * deg as f32 {
                    sc.in_q[i] = true;
                    sc.q.push_back(i);
                }
            }
        }
        let max_pushes = (n * 8).max(2048);
        let mut pushes = 0usize;
        while let Some(u) = sc.q.pop_front() {
            sc.in_q[u] = false;
            let ru = sc.res[u];
            if ru <= 0.0 {
                continue;
            }
            sc.res[u] = 0.0;
            sc.pi[u] += alpha * ru;
            let deg = self.degree(u);
            if deg > 0 && pushes < max_pushes {
                pushes += 1;
                let push_val = damping * ru / deg as f32;
                let os = self.out_off[u] as usize;
                let oe = self.out_off[u + 1] as usize;
                for &v in &self.out_dst[os..oe] {
                    let vi = v as usize;
                    sc.touch(vi);
                    sc.res[vi] += push_val;
                    if !sc.in_q[vi] {
                        let vd = self.degree(vi);
                        if vd == 0 || sc.res[vi] > eps * vd as f32 {
                            sc.in_q[vi] = true;
                            sc.q.push_back(vi);
                        }
                    }
                }
                let is = self.in_off[u] as usize;
                let ie = self.in_off[u + 1] as usize;
                for &v in &self.in_dst[is..ie] {
                    let vi = v as usize;
                    sc.touch(vi);
                    sc.res[vi] += push_val;
                    if !sc.in_q[vi] {
                        let vd = self.degree(vi);
                        if vd == 0 || sc.res[vi] > eps * vd as f32 {
                            sc.in_q[vi] = true;
                            sc.q.push_back(vi);
                        }
                    }
                }
            }
        }
    }
}

/// Zero-String-alloc SoA + flat CSR graph view for ultra-fast `cmd_loc` (<10ms on 40k nodes).
pub struct FastLocGraph<'a> {
    pub paths: Vec<&'a str>,
    pub path_noise: Vec<bool>,
    pub kinds: Vec<u8>,
    pub names: Vec<&'a [u8]>,
    pub path_ids: Vec<u32>,
    #[allow(dead_code)]
    pub lines: Vec<u32>,
    pub out_off: Vec<u32>,
    pub out_dst: Vec<u32>,
    pub in_off: Vec<u32>,
    pub in_dst: Vec<u32>,
}

impl<'a> FastLocGraph<'a> {
    #[inline]
    pub fn n_nodes(&self) -> usize {
        self.kinds.len()
    }

    #[inline]
    pub fn is_noise(&self, i: usize) -> bool {
        self.kinds[i] == b'm' || *self.path_noise.get(self.path_ids[i] as usize).unwrap_or(&false)
    }

    #[inline]
    pub fn degree(&self, u: usize) -> usize {
        (self.out_off[u + 1] - self.out_off[u] + self.in_off[u + 1] - self.in_off[u]) as usize
    }

    /// Forward Push seeded PPR over flat contiguous CSR (cache-line optimal).
    pub fn ppr_forward_push(&self, seeds: &[f32], damping: f32) -> Vec<f32> {
        let n = self.n_nodes();
        let sum: f32 = seeds.iter().copied().sum();
        if n == 0 || sum <= 0.0 {
            return vec![0.0f32; n];
        }
        let inv_sum = 1.0 / sum;
        let alpha = 1.0 - damping;
        let eps = 1e-4f32;
        let mut pi = vec![0.0f32; n];
        let mut res = vec![0.0f32; n];
        let mut in_q = vec![false; n];
        let mut q = VecDeque::new();
        for (i, &w) in seeds.iter().enumerate() {
            if w > 0.0 {
                let rw = w * inv_sum;
                res[i] = rw;
                let deg = self.degree(i);
                if deg == 0 || rw > eps * deg as f32 {
                    in_q[i] = true;
                    q.push_back(i);
                }
            }
        }
        let max_pushes = (n * 8).max(2048);
        let mut pushes = 0usize;
        while let Some(u) = q.pop_front() {
            in_q[u] = false;
            let ru = res[u];
            if ru <= 0.0 {
                continue;
            }
            res[u] = 0.0;
            pi[u] += alpha * ru;
            let deg = self.degree(u);
            if deg > 0 && pushes < max_pushes {
                pushes += 1;
                let push_val = damping * ru / deg as f32;
                let os = self.out_off[u] as usize;
                let oe = self.out_off[u + 1] as usize;
                for &v in &self.out_dst[os..oe] {
                    let vi = v as usize;
                    res[vi] += push_val;
                    if !in_q[vi] {
                        let vd = self.degree(vi);
                        if vd == 0 || res[vi] > eps * vd as f32 {
                            in_q[vi] = true;
                            q.push_back(vi);
                        }
                    }
                }
                let is = self.in_off[u] as usize;
                let ie = self.in_off[u + 1] as usize;
                for &v in &self.in_dst[is..ie] {
                    let vi = v as usize;
                    res[vi] += push_val;
                    if !in_q[vi] {
                        let vd = self.degree(vi);
                        if vd == 0 || res[vi] > eps * vd as f32 {
                            in_q[vi] = true;
                            q.push_back(vi);
                        }
                    }
                }
            }
        }
        pi
    }
}

pub fn to_b36(mut n: u32) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".to_string();
    }
    let mut buf = Vec::with_capacity(7);
    while n > 0 {
        buf.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    buf.reverse();
    String::from_utf8(buf).unwrap()
}

pub fn from_b36(s: &str) -> Option<u32> {
    if s.is_empty() {
        return None;
    }
    u32::from_str_radix(s, 36).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noise_path_covers_go_rust_tests_and_keeps_prod() {
        for p in [
            "pkg/server/handler_test.go",
            "pkg/testdata/fixture.go",
            "crates/wasmi/benches/benches.rs",
            "crates/foo/bar_test.rs",
            "src/test_auth.py",
            "src/app.spec.ts",
            "src/app.test.js",
            "docs/guide.md",
            "sphinx/themes/basic/static/jquery-3.5.1.js",
            "web/dist/app.min.js",
            "web/dist/vendor.bundle.js",
            "release/fabfile.py",
            "xarray/util/print_versions.py",
        ] {
            assert!(Graph::is_noise_path(p), "expected noise: {p}");
        }
        for p in [
            "pkg/server/handler.go",
            "src/attest.go",
            "crates/wasmi/src/engine/code_map.rs",
            "mobly/base_test.py",
            "src/auth.py",
            "src/app.ts",
        ] {
            assert!(!Graph::is_noise_path(p), "unexpected noise: {p}");
        }
    }

    #[test]
    fn non_test_noise_allows_tests_but_blocks_vendor() {
        assert!(!Graph::is_non_test_noise("app/tests/kodi_browse.rs"));
        assert!(Graph::is_non_test_noise("vendor/foo.rs"));
        assert!(!Graph::is_non_test_noise("src/test_auth.py"));
        assert!(!Graph::is_non_test_noise("pkg/server/handler_test.go"));
        assert!(!Graph::is_non_test_noise("src/app.spec.ts"));
        assert!(Graph::is_non_test_noise("docs/guide.md"));
        assert!(Graph::is_noise_path("app/tests/kodi_browse.rs"));
    }

    #[test]
    fn z2c_save_load_and_owned_fast_loc_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("zincos_z2c_rt_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/a.rs"), "pub fn entry() { helper(); }\n").unwrap();
        fs::write(tmp.join("src/b.rs"), "pub fn helper() {}\n").unwrap();
        let g = crate::scan::scan_dir_with_inv(&tmp, None);
        let idx = tmp.join("idx");
        g.save(&idx).unwrap();

        let loaded = Graph::load(&idx).unwrap();
        assert_eq!(loaded.nodes.len(), g.nodes.len());
        assert_eq!(loaded.edges.len(), g.edges.len());

        let raw = fs::read(&idx).unwrap();
        let fg = OwnedFastLoc::from_bytes(&raw).expect("OwnedFastLoc parse");
        assert_eq!(fg.n_nodes(), g.nodes.len());
        assert_eq!(fg.paths.len(), 2);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn graph_save_atomic_no_tmp_leftover_and_cleans_on_error() {
        let tmp = std::env::temp_dir().join(format!("zincos_graph_atomic_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/a.rs"), "pub fn alpha() {}\n").unwrap();
        let g = crate::scan::scan_dir_with_inv(&tmp, None);
        let idx = tmp.join("out/idx");
        g.save(&idx).unwrap();

        let entries: Vec<String> = fs::read_dir(tmp.join("out"))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(entries.iter().any(|n| n == "idx"));
        assert!(!entries.iter().any(|n| n.contains(".tmp.")), "leftover tmp files: {entries:?}");
        let loaded = Graph::load(&idx).unwrap();
        assert_eq!(loaded.nodes.len(), g.nodes.len());

        // Error path: destination is an existing directory, so rename fails and tmp must be cleaned up.
        let bad_idx = tmp.join("dir_target");
        fs::create_dir_all(&bad_idx).unwrap();
        assert!(g.save(&bad_idx).is_err());
        let root_entries: Vec<String> = fs::read_dir(&tmp)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!root_entries.iter().any(|n| n.contains(".tmp.")), "leftover tmp on err: {root_entries:?}");

        let _ = fs::remove_dir_all(&tmp);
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
