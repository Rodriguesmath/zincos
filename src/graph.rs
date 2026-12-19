use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::Path;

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
    edge_set: HashSet<u64>,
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
        let mut out = String::with_capacity(self.nodes.len() * 42 + self.edges.len() * 12 + 32);
        out.push_str(&format!("Z2 {} {} {}\n", self.nodes.len(), self.edges.len(), self.files));
        for n in &self.nodes {
            let name = n.name.replace('\t', " ").replace('\n', " ");
            let p = n.path.replace('\t', " ").replace('\n', " ");
            out.push(n.kind.as_char());
            out.push('\t');
            out.push_str(&name);
            out.push('\t');
            out.push_str(&p);
            out.push('\t');
            out.push_str(&n.line.to_string());
            out.push('\n');
        }
        out.push_str("---\n");
        for e in &self.edges {
            out.push_str(&to_b36(e.src));
            out.push('\t');
            out.push(e.op.as_char());
            out.push('\t');
            out.push_str(&to_b36(e.dst));
            out.push('\n');
        }
        fs::write(path, out)
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let raw = fs::read_to_string(path)?;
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
        // Zero-alloc ASCII case-insensitive check
        let mut parts = p.split('/').peekable();
        while let Some(seg) = parts.next() {
            let is_last = parts.peek().is_none();
            if !is_last {
                if seg.eq_ignore_ascii_case("tests")
                    || seg.eq_ignore_ascii_case("testing")
                    || seg.eq_ignore_ascii_case("test")
                    || seg.eq_ignore_ascii_case("testutils")
                    || seg.eq_ignore_ascii_case("mocks")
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
                {
                    return true;
                }
            } else {
                let b = seg.as_bytes();
                let starts = |pre: &[u8]| b.len() >= pre.len() && b[..pre.len()].eq_ignore_ascii_case(pre);
                let ends = |suf: &[u8]| b.len() >= suf.len() && b[b.len() - suf.len()..].eq_ignore_ascii_case(suf);
                if ends(b".md") || starts(b"test_") || starts(b"mock_") {
                    return true;
                }
                if seg.len() >= 6 {
                    let low = seg.to_ascii_lowercase();
                    if low.contains("changelog")
                        || low.contains(".stories.")
                        || low.contains(".test.")
                        || low.contains(".spec.")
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
                for (i, &w) in s.iter().enumerate() {
                    teleport[i] = w / sum;
                }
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
        let ranks = self.pagerank(20, 0.85);
        let mut order: Vec<u32> = (0..n as u32).collect();
        order.sort_by(|&a, &b| {
            let na = self.is_noise_node(a);
            let nb = self.is_noise_node(b);
            na.cmp(&nb)
                .then(
                    ranks[b as usize]
                        .partial_cmp(&ranks[a as usize])
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
                .then(self.degree(b).cmp(&self.degree(a)))
                .then(a.cmp(&b))
        });
        let mut remap = vec![0u32; n];
        let mut g = Graph::default();
        for (new_id, &old_id) in order.iter().enumerate() {
            remap[old_id as usize] = new_id as u32;
            let node = &self.nodes[old_id as usize];
            g.add_node(node.kind, node.name.clone(), node.path.clone(), node.line);
        }
        for e in &self.edges {
            g.add_edge(remap[e.src as usize], e.op, remap[e.dst as usize]);
        }
        g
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
