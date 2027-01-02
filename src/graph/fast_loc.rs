use super::{read_varint, FxHashMap, Graph};
use std::collections::VecDeque;

impl Graph {
    /// Zero-String-alloc SoA + CSR loader for `Z2C` (pre-computed flat CSR, 0 varint decode!)
    /// with fallback for legacy `Z2B` indexes.
    pub fn load_fast_loc<'a>(data: &'a [u8]) -> Option<FastLocGraph<'a>> {
        if data.starts_with(b"Z2C\0") && data.len() >= 24 {
            // Every read is bounded: this loader runs on `loc` and inside the daemon, on a
            // file that a killed writer may have left truncated. A panic here ends the
            // process an agent is talking to, and an `Option` already says "no fast path,
            // fall back to the full loader".
            let u32_at = |o: usize| -> Option<u32> {
                Some(u32::from_le_bytes(data.get(o..o + 4)?.try_into().ok()?))
            };
            let n_nodes = u32_at(4)? as usize;
            let n_edges = u32_at(8)? as usize;
            let n_paths = u32_at(16)? as usize;
            let name_bytes_len = u32_at(20)? as usize;
            // A node costs at least one byte in the kinds array, an edge one byte in the ops
            // array, a path two bytes, so a count larger than the file is a corrupt header --
            // and it is what a `with_capacity` would otherwise trust.
            if n_nodes > data.len() || n_edges > data.len() || n_paths > data.len() / 2 {
                return None;
            }
            let mut pos = 24usize;
            let noise_len = n_paths.div_ceil(8);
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
            let pids_off = kinds_off.checked_add(n_nodes)?;
            let lines_off = pids_off.checked_add(n_nodes.checked_mul(4)?)?;
            let noffs_off = lines_off.checked_add(n_nodes.checked_mul(4)?)?;
            let nbytes_off = noffs_off.checked_add((n_nodes + 1).checked_mul(4)?)?;
            let out_off_pos = nbytes_off.checked_add(name_bytes_len)?;
            let out_dst_pos = out_off_pos.checked_add((n_nodes + 1).checked_mul(4)?)?;
            let out_ops_pos = out_dst_pos.checked_add(n_edges.checked_mul(4)?)?;
            let in_off_pos = out_ops_pos.checked_add(n_edges)?;
            let in_dst_pos = in_off_pos.checked_add((n_nodes + 1).checked_mul(4)?)?;
            if in_dst_pos.checked_add(n_edges.checked_mul(4)?)? > data.len() {
                return None;
            }
            let read_u32_vec = |off: usize, count: usize| -> Option<Vec<u32>> {
                Some(
                    data.get(off..off.checked_add(count.checked_mul(4)?)?)?
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| u32::from_le_bytes(*c))
                        .collect(),
                )
            };
            let kinds = data
                .get(kinds_off..kinds_off.checked_add(n_nodes)?)?
                .to_vec();
            let path_ids = read_u32_vec(pids_off, n_nodes)?;
            let lines = read_u32_vec(lines_off, n_nodes)?;
            let noffs = read_u32_vec(noffs_off, n_nodes + 1)?;
            let mut names = Vec::with_capacity(n_nodes);
            for i in 0..n_nodes {
                let ns = *noffs.get(i)? as usize;
                let ne = *noffs.get(i + 1)? as usize;
                // A name that ends before it starts is a corrupt offset table.
                if ne < ns {
                    return None;
                }
                names.push(data.get(nbytes_off.checked_add(ns)?..nbytes_off.checked_add(ne)?)?);
            }
            let out_off = read_u32_vec(out_off_pos, n_nodes + 1)?;
            let out_dst = read_u32_vec(out_dst_pos, n_edges)?;
            let in_off = read_u32_vec(in_off_pos, n_nodes + 1)?;
            let in_dst = read_u32_vec(in_dst_pos, n_edges)?;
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
        self.kinds[i] == b'm'
            || *self
                .path_noise
                .get(self.path_ids[i] as usize)
                .unwrap_or(&false)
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
        self.kinds[i] == b'm'
            || *self
                .path_noise
                .get(self.path_ids[i] as usize)
                .unwrap_or(&false)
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
