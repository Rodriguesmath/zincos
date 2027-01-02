use crate::graph::{from_b36, to_b36, Edge, Graph, Kind};
use std::collections::{HashMap, HashSet};

pub fn eval(g: &Graph, expr: &str) -> Result<String, String> {
    let q = expr.trim();
    if q.is_empty() {
        return Err("empty query".to_string());
    }

    // BM25 + identifier-split search: ?term[:limit]
    if let Some(rest) = q.strip_prefix('?') {
        let (term, limit) = split_limit(rest, 20);
        let scores = bm25_scores(g, term);
        let needle = term.to_lowercase();
        let mut hits: Vec<(u32, f32)> = g
            .nodes
            .iter()
            .filter_map(|n| {
                let s = scores[n.id as usize];
                let exact = !needle.is_empty()
                    && (n.name.to_lowercase().contains(&needle)
                        || n.path.to_lowercase().contains(&needle));
                if s > 0.0 || exact {
                    Some((n.id, s + if exact { 0.5 } else { 0.0 }))
                } else {
                    None
                }
            })
            .collect();
        let total = hits.len();
        hits.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(g.degree(b.0).cmp(&g.degree(a.0)))
                .then(a.0.cmp(&b.0))
        });
        hits.truncate(limit);
        let ids: Vec<u32> = hits.into_iter().map(|(id, _)| id).collect();
        let mut out = fmt_nodes(g, &ids, false);
        if total > ids.len() {
            out.push_str(&format!("+{}\n", total - ids.len()));
        }
        return Ok(out);
    }

    // Personalized PageRank (BM25-seeded): *query[:limit]
    if let Some(rest) = q.strip_prefix('*') {
        let (term, limit) = split_limit(rest, 12);
        let seeds = bm25_scores(g, term);
        if seeds.iter().all(|&x| x <= 0.0) {
            return Ok("0hit\n".to_string());
        }
        let ranks = g.pagerank_seeded(16, 0.85, Some(&seeds));
        let mut order: Vec<u32> = (0..g.nodes.len() as u32)
            .filter(|&id| !g.is_noise_node(id))
            .collect();
        order.sort_by(|&a, &b| {
            ranks[b as usize]
                .partial_cmp(&ranks[a as usize])
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.cmp(&b))
        });
        order.truncate(limit.clamp(1, 40));
        // SubgraphRAG-style dynamic elbow cutoff: drop weak tail (<15% of top score)
        if let Some(&top_id) = order.first() {
            let cutoff = ranks[top_id as usize] * 0.15;
            order.retain(|&id| id == top_id || ranks[id as usize] >= cutoff);
        }
        let keep: HashSet<u32> = order.iter().copied().collect();
        let mut edges = Vec::new();
        for &u in &order {
            for &(op, v) in &g.out_adj[u as usize] {
                if keep.contains(&v) {
                    edges.push(Edge { src: u, op, dst: v });
                }
            }
        }
        return Ok(fmt_subgraph(g, &order, &edges));
    }

    // k-core architectural nucleus: ^limit
    if let Some(rest) = q.strip_prefix('^') {
        let limit = if rest.is_empty() {
            12
        } else {
            rest.parse::<usize>()
                .map_err(|_| "bad limit: '^<n>' lists the n-node k-core nucleus (e.g. '^12')")?
        };
        let cores = g.top_kcore(limit.clamp(1, 100));
        let ids: Vec<u32> = cores.iter().map(|(id, _)| *id).collect();
        let mut out = fmt_nodes(g, &ids, false);
        if !cores.is_empty() {
            let tags: Vec<String> = cores
                .iter()
                .map(|(id, k)| format!("{}:k{k}", to_b36(*id)))
                .collect();
            out.push_str(&tags.join(" "));
            out.push('\n');
        }
        return Ok(out);
    }

    // Explain node: !id
    if let Some(rest) = q.strip_prefix('!') {
        let id = from_b36(rest.trim()).ok_or("bad id")?;
        if id as usize >= g.nodes.len() {
            return Err("id out of range".to_string());
        }
        let mut seen = HashSet::new();
        let mut nodes = Vec::new();
        let mut edges = Vec::new();
        seen.insert(id);
        nodes.push(id);
        for &(op, v) in g.out_adj[id as usize].iter().take(20) {
            if seen.insert(v) {
                nodes.push(v);
            }
            edges.push(Edge {
                src: id,
                op,
                dst: v,
            });
        }
        for &(op, u) in g.in_adj[id as usize].iter().take(20) {
            if seen.insert(u) {
                nodes.push(u);
            }
            edges.push(Edge {
                src: u,
                op,
                dst: id,
            });
        }
        return Ok(fmt_subgraph(g, &nodes, &edges));
    }

    // Outgoing / incoming BFS: >id[:depth] or <id[:depth]
    if q.starts_with('>') || q.starts_with('<') {
        let outgoing = q.starts_with('>');
        let (id_s, depth) = split_limit(&q[1..], 2);
        let id = from_b36(id_s.trim()).ok_or("bad id")?;
        let depth = depth.clamp(1, 5);
        let (nodes, edges) = g.bfs(id, depth, outgoing, 35);
        return Ok(fmt_subgraph(g, &nodes, &edges));
    }

    // Hubs: #limit, or `#hubs`, which is what the idea is called everywhere else.
    if let Some(rest) = q.strip_prefix('#') {
        let rest = rest.trim();
        let rest = rest
            .strip_prefix("hubs")
            .or_else(|| rest.strip_prefix("hub"))
            .unwrap_or(rest)
            .trim();
        let limit = if rest.is_empty() {
            15
        } else {
            rest.parse::<usize>().map_err(|_| {
                "bad limit: '#<n>' lists the n most connected nodes (e.g. '#15'); '#hubs' lists 15"
            })?
        };
        let hubs = g.top_hubs(limit.clamp(1, 100), None);
        return Ok(fmt_nodes(g, &hubs, true));
    }

    // Filter by kind: @K[:limit]
    if let Some(rest) = q.strip_prefix('@') {
        let (k_s, limit) = split_limit(rest, 20);
        let kc = k_s.chars().next().ok_or("missing kind")?;
        let kind = Kind::from_char(kc).ok_or("bad kind (F,C,f,t,m,v)")?;
        let ids = g.top_hubs(limit.clamp(1, 100), Some(kind));
        return Ok(fmt_nodes(g, &ids, false));
    }

    // Shortest path / multi-terminal Steiner bridge: a~b or a~b~c...
    if q.contains('~') {
        let parts: Vec<&str> = q
            .split('~')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if parts.len() < 2 {
            return Err("bad path query".to_string());
        }
        let mut terminals = Vec::with_capacity(parts.len());
        let mut raws: Vec<&str> = Vec::with_capacity(parts.len());
        for p in parts {
            terminals.push(from_b36(p).ok_or_else(|| {
                format!(
                    "bad terminal id '{p}': a terminal is the base36 id in the first field of a q answer (e.g. '3yi~7ja')"
                )
            })?);
            raws.push(p);
        }
        if terminals.len() == 2 {
            match g.shortest_path(terminals[0], terminals[1]) {
                Some((nodes, edges, directed)) => {
                    let mut out = if directed {
                        String::new()
                    } else {
                        "~u\n".to_string()
                    };
                    out.push_str(&fmt_subgraph(g, &nodes, &edges));
                    return Ok(out);
                }
                None => {
                    let pairs: Vec<(u32, &str)> = terminals.iter().copied().zip(raws).collect();
                    return Ok(zero_path_note(g, &pairs));
                }
            }
        }
        // Greedy Steiner connector (G-Retriever-inspired)
        let mut tree_nodes: Vec<u32> = vec![terminals[0]];
        let mut seen: HashSet<u32> = [terminals[0]].into_iter().collect();
        let mut tree_edges: Vec<Edge> = Vec::new();
        let mut any_undir = false;
        for &target in &terminals[1..] {
            if seen.contains(&target) {
                continue;
            }
            let mut best: Option<(Vec<u32>, Vec<Edge>, bool)> = None;
            for &anchor in &tree_nodes {
                if let Some(cand) = g.shortest_path(anchor, target) {
                    let better = best.as_ref().is_none_or(|b| {
                        cand.0.len() < b.0.len() || (cand.0.len() == b.0.len() && cand.2 && !b.2)
                    });
                    if better {
                        best = Some(cand);
                    }
                }
            }
            if let Some((nodes, edges, dir)) = best {
                if !dir {
                    any_undir = true;
                }
                for n in nodes {
                    if seen.insert(n) {
                        tree_nodes.push(n);
                    }
                }
                for e in edges {
                    if !tree_edges.contains(&e) {
                        tree_edges.push(e);
                    }
                }
            }
        }
        if tree_nodes.len() <= 1 {
            let pairs: Vec<(u32, &str)> = terminals.iter().copied().zip(raws).collect();
            return Ok(zero_path_note(g, &pairs));
        }
        let mut out = if any_undir {
            "~u\n".to_string()
        } else {
            String::new()
        };
        out.push_str(&fmt_subgraph(g, &tree_nodes, &tree_edges));
        return Ok(out);
    }

    Err(format!(
        "unknown query: {q}\n\
         forms: ?<terms>[:n] bm25 | *<terms>[:n] pagerank | #<n> | #hubs | @<kind>[:n] | <id>~<id> shortest path | ^<n> k-core | !<id> node"
    ))
}

pub fn split_ident_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = s.chars().collect();
    for i in 0..chars.len() {
        let c = chars[i];
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                out.push(cur.to_lowercase());
                cur.clear();
            }
            continue;
        }
        let prev_lower = i > 0 && chars[i - 1].is_ascii_lowercase();
        let next_lower = i + 1 < chars.len() && chars[i + 1].is_ascii_lowercase();
        if c.is_ascii_uppercase() && !cur.is_empty() && (prev_lower || next_lower) {
            out.push(cur.to_lowercase());
            cur.clear();
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(cur.to_lowercase());
    }
    out
}

pub fn is_q_stop(t: &str) -> bool {
    matches!(
        t,
        "the"
            | "and"
            | "for"
            | "with"
            | "that"
            | "this"
            | "from"
            | "are"
            | "was"
            | "were"
            | "have"
            | "has"
            | "had"
            | "not"
            | "but"
            | "can"
            | "will"
            | "would"
            | "should"
            | "could"
            | "when"
            | "where"
            | "what"
            | "which"
            | "who"
            | "how"
            | "why"
            | "into"
            | "also"
            | "more"
            | "some"
            | "such"
            | "only"
            | "then"
            | "than"
            | "them"
            | "they"
            | "their"
            | "there"
            | "been"
            | "being"
            | "does"
            | "did"
            | "done"
            | "use"
            | "using"
            | "used"
            | "like"
            | "just"
            | "all"
            | "any"
            | "one"
            | "two"
            | "out"
            | "about"
            | "after"
            | "before"
            | "here"
            | "make"
            | "makes"
            | "made"
            | "file"
            | "files"
            | "line"
            | "lines"
            | "code"
            | "error"
            | "issue"
            | "bug"
            | "test"
            | "tests"
            | "run"
            | "running"
            | "following"
            | "example"
            | "def"
            | "class"
            | "self"
            | "return"
            | "import"
            | "none"
            | "true"
            | "false"
            | "const"
            | "let"
            | "var"
            | "function"
            | "pub"
            | "fn"
            | "struct"
            | "impl"
            | "else"
            | "elif"
            | "try"
            | "except"
            | "raise"
            | "pass"
            | "while"
            | "yield"
            | "async"
            | "await"
    )
}

/// Lightweight BM25 (k1=1.2, b=0.75) over identifier-split (name + path) tokens.
pub fn bm25_scores(g: &Graph, query: &str) -> Vec<f32> {
    let q_toks: Vec<String> = split_ident_tokens(query)
        .into_iter()
        .filter(|t| t.len() >= 2 && !is_q_stop(t.as_str()))
        .collect();
    let n = g.nodes.len();
    let mut scores = vec![0.0f32; n];
    if q_toks.is_empty() || n == 0 {
        return scores;
    }

    let q_set: HashSet<&str> = q_toks.iter().map(String::as_str).collect();
    let q_bytes: Vec<(&[u8], u8, u8)> = q_set
        .iter()
        .map(|s| {
            let b = s.as_bytes();
            let lo = b[0].to_ascii_lowercase();
            let up = b[0].to_ascii_uppercase();
            (b, lo, up)
        })
        .collect();
    #[inline]
    fn contains_ci_fast(hay: &[u8], needle: &[u8], lo: u8, up: u8) -> bool {
        let nl = needle.len();
        if nl > hay.len() {
            return false;
        }
        let end = hay.len() - nl + 1;
        let rest = &needle[1..];
        for i in 0..end {
            let c = hay[i];
            if (c == lo || c == up) && hay[i + 1..i + nl].eq_ignore_ascii_case(rest) {
                return true;
            }
        }
        false
    }

    // Fast-path: only tokenize nodes whose name (or path for File nodes) actually
    // contains at least one query token byte substring; skips ~98% of nodes zero-alloc.
    let mut matching_docs: Vec<(usize, Vec<String>)> = Vec::with_capacity(64);
    let mut total_len = 0usize;
    let mut df: crate::graph::FxHashMap<String, usize> = crate::graph::FxHashMap::default();

    for node in &g.nodes {
        let is_file = node.kind == crate::graph::Kind::File;
        let nb = node.name.as_bytes();
        let pb = node.path.as_bytes();
        let maybe_hit = q_bytes.iter().any(|&(qb, lo, up)| {
            contains_ci_fast(nb, qb, lo, up) || (is_file && contains_ci_fast(pb, qb, lo, up))
        });
        if !maybe_hit {
            // Approximate avgdl contribution without allocating Vec<String>
            total_len +=
                (nb.len() / 6).max(1) * 2 + if is_file { (pb.len() / 6).max(1) } else { 0 };
            continue;
        }
        let mut toks = split_ident_tokens(&node.name);
        // Inherit parent directory name for generic entry files (__init__, index, mod)
        if is_file {
            let nl = node.name.to_lowercase();
            if nl == "__init__" || nl == "index" || nl == "mod" {
                if let Some((parent, _)) = node.path.rsplit_once('/') {
                    let dir_name = parent.rsplit('/').next().unwrap_or(parent);
                    toks.extend(split_ident_tokens(dir_name));
                }
            }
        }
        // Weight name tokens 2x by repeating them once
        toks.extend(toks.clone());
        if is_file {
            toks.extend(split_ident_tokens(&node.path));
        }
        total_len += toks.len();
        let mut seen: HashSet<&str> = HashSet::new();
        for t in &toks {
            if q_set.contains(t.as_str()) && seen.insert(t.as_str()) {
                *df.entry(t.clone()).or_insert(0) += 1;
            }
        }
        matching_docs.push((node.id as usize, toks));
    }

    let avgdl = (total_len as f32 / n as f32).max(1.0);
    let k1 = 1.2f32;
    let b = 0.75f32;

    for (node_idx, toks) in &matching_docs {
        let dl = toks.len() as f32;
        let mut s = 0.0f32;
        for qt in &q_toks {
            let tf = toks.iter().filter(|t| *t == qt).count() as f32;
            if tf == 0.0 {
                continue;
            }
            let df_t = *df.get(qt).unwrap_or(&0) as f32;
            let idf = ((n as f32 - df_t + 0.5) / (df_t + 0.5) + 1.0).ln();
            s += idf * (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / avgdl));
        }
        scores[*node_idx] = s;
    }
    scores
}

fn split_limit(s: &str, default: usize) -> (&str, usize) {
    match s.rsplit_once(':') {
        Some((left, right)) => match right.parse::<usize>() {
            Ok(n) => (left, n),
            Err(_) => (s, default),
        },
        None => (s, default),
    }
}

/// Compress repeated directory/file paths using a tiny header table:
///   p0=dir/sub/
///   id:K:name@p0file#line
/// A path query that finds nothing says why, and what to type instead.
///
/// `0path` alone is four bytes answering "no" without saying whether the ids exist at all,
/// which leaves the caller to guess between a typo, a stale index and a graph that never had
/// the edge -- and the third case is the one where the literal scan is the answer.
fn zero_path_note(g: &Graph, pairs: &[(u32, &str)]) -> String {
    for &(id, raw) in pairs {
        if id as usize >= g.nodes.len() {
            return format!(
                "0path (id {raw} is not in this index; ids are positional and change when the index is rebuilt, so copy the first field of a fresh q answer)\n"
            );
        }
    }
    let named: Vec<String> = pairs
        .iter()
        .map(|&(id, _)| g.nodes[id as usize].name.clone())
        .collect();
    let names = named.join(" and ");
    if named.len() == 2 {
        return format!(
            "0path (no edge chain joins {names}, directed or undirected; `zincos g \"{a}|{b}\"` finds a file that names both)\n",
            a = named[0],
            b = named[1],
        );
    }
    format!(
        "0path (no edge chain joins {names}; `zincos g \"{n}\"` finds the files that name them)\n",
        n = named.join("|")
    )
}

pub fn fmt_nodes(g: &Graph, ids: &[u32], with_degree: bool) -> String {
    if ids.is_empty() {
        return String::new();
    }
    let mut dir_counts: HashMap<&str, usize> = HashMap::new();
    for &id in ids {
        let p = g.nodes[id as usize].path.as_str();
        if let Some(pos) = p.rfind('/') {
            let dir = &p[..=pos];
            if dir.len() >= 8 {
                *dir_counts.entry(dir).or_insert(0) += 1;
            }
        }
    }
    let mut dirs: Vec<(&str, usize)> = dir_counts
        .into_iter()
        .filter(|(d, c)| *c >= 2 && (*c * (d.len().saturating_sub(3))) > d.len() + 4)
        .collect();
    dirs.sort_by_key(|a| std::cmp::Reverse(a.1 * a.0.len()));
    dirs.truncate(6);

    let mut dir_map: HashMap<&str, String> = HashMap::new();
    let mut out = String::new();
    for (i, (dir, _)) in dirs.iter().enumerate() {
        let alias = format!("p{i}");
        out.push_str(&format!("{alias}={dir}\n"));
        dir_map.insert(*dir, alias);
    }

    // The leading base36 is the only address every other tool accepts (`x <id>`), while
    // `pN/file` is a within-answer abbreviation that `x` cannot resolve. Say so once:
    // without it a model pastes `p1/cse_main.py:cse` back and gets `E: path not found`.
    if dirs.is_empty() {
        out.push_str("-- id:K:name@path#line; the first field is the id `x <id>` accepts\n");
    } else {
        // `pN/file` above is an abbreviation that only this answer uses; `x` cannot
        // resolve it, so a model that pastes one back gets `path not found`.
        out.push_str(
            "-- id:K:name@alias/path#line; the first field is the id `x <id>` accepts, pN is not\n",
        );
    }

    // Track exact file repeats for even tighter output (e.g., @= reuses previous node's path)
    let mut last_path: Option<&str> = None;
    for &id in ids {
        let n = &g.nodes[id as usize];
        let p = n.path.as_str();
        let loc = if last_path == Some(p) {
            "=".to_string()
        } else if let Some((dir, alias)) = dir_map
            .iter()
            .filter(|(d, _)| p.starts_with(**d))
            .max_by_key(|(d, _)| d.len())
        {
            format!("{alias}/{}", &p[dir.len()..])
        } else {
            p.to_string()
        };
        last_path = Some(p);
        if with_degree {
            out.push_str(&format!(
                "{}:{}:{}@{}#{} D{}\n",
                to_b36(id),
                n.kind.as_char(),
                n.name,
                loc,
                n.line,
                g.degree(id)
            ));
        } else {
            out.push_str(&format!(
                "{}:{}:{}@{}#{}\n",
                to_b36(id),
                n.kind.as_char(),
                n.name,
                loc,
                n.line
            ));
        }
    }
    out
}

/// Incident encoding (Talk like a Graph, ICLR 2024):
/// groups edges by src then op -> `5o6:d5o7,5o8;x5o7,5o8;i3lw,3a6;>5oi`
fn fmt_subgraph(g: &Graph, ids: &[u32], edges: &[Edge]) -> String {
    let mut out = fmt_nodes(g, ids, false);
    if edges.is_empty() {
        return out;
    }
    let mut src_order: Vec<u32> = Vec::new();
    let mut by_src: HashMap<u32, Vec<(char, u32)>> = HashMap::new();
    for e in edges.iter().take(120) {
        let entry = by_src.entry(e.src).or_insert_with(|| {
            src_order.push(e.src);
            Vec::new()
        });
        entry.push((e.op.as_char(), e.dst));
    }
    let mut groups: Vec<String> = Vec::new();
    for src in src_order {
        let list = &by_src[&src];
        let mut op_order: Vec<char> = Vec::new();
        let mut by_op: HashMap<char, Vec<String>> = HashMap::new();
        for &(op_c, dst) in list {
            let d = by_op.entry(op_c).or_insert_with(|| {
                op_order.push(op_c);
                Vec::new()
            });
            d.push(to_b36(dst));
        }
        let op_parts: Vec<String> = op_order
            .into_iter()
            .map(|op_c| format!("{op_c}{}", by_op[&op_c].join(",")))
            .collect();
        groups.push(format!("{}:{}", to_b36(src), op_parts.join(";")));
    }
    out.push_str(&groups.join(" "));
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_ident_tokens_handles_camel_snake_acronyms() {
        let t1 = split_ident_tokens("verifyHTTPResponse_v2");
        assert!(t1.contains(&"verify".to_string()));
        assert!(t1.contains(&"http".to_string()));
        assert!(t1.contains(&"response".to_string()));
        assert!(t1.contains(&"v2".to_string()));
        let t2 = split_ident_tokens("parse_go_imports");
        assert_eq!(t2, vec!["parse", "go", "imports"]);
    }

    /// A path query that finds nothing has to separate "these ids are not in this index"
    /// from "both exist and no edge chain joins them", because only the second one means the
    /// literal scan is the next call.
    #[test]
    fn a_zero_path_says_which_kind_of_nothing_it_is() {
        let mut g = Graph::default();
        let a = g.add_node(Kind::File, "brief".into(), "src/tools/brief.rs".into(), 1);
        let b = g.add_node(Kind::File, "loc".into(), "src/tools/loc.rs".into(), 1);

        let disconnected = zero_path_note(&g, &[(a, "3yi"), (b, "7ja")]);
        assert!(disconnected.starts_with("0path (no edge chain joins brief and loc"));
        assert!(
            disconnected.contains("zincos g \"brief|loc\""),
            "must hand over the scan: {disconnected}"
        );

        let stale = zero_path_note(&g, &[(a, "3yi"), (999, "zzz")]);
        assert!(
            stale.contains("id zzz is not in this index"),
            "must name the missing id: {stale}"
        );
        assert!(stale.contains("fresh q answer"), "{stale}");
    }

    #[test]
    fn bm25_and_dsl_operators_work() {
        let tmp = std::env::temp_dir().join(format!("zincos_dsl_ops_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(
            tmp.join("src/auth.rs"),
            "pub fn validate_token() {}\npub fn refresh_session() { validate_token(); }\n",
        )
        .unwrap();
        std::fs::write(
            tmp.join("src/math.rs"),
            "pub fn add(a: i32, b: i32) -> i32 { a + b }\n",
        )
        .unwrap();
        let g = crate::scan::scan_dir_with_inv(&tmp, None);

        let scores = bm25_scores(&g, "validate_token");
        let (best_idx, best_s) = scores
            .iter()
            .copied()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap();
        assert!(best_s > 0.0);
        assert!(
            g.nodes[best_idx].name.contains("validate_token"),
            "got {}",
            g.nodes[best_idx].name
        );

        let by_kind = eval(&g, "@f:5").unwrap();
        assert!(by_kind.contains("validate_token") && by_kind.contains("refresh_session"));
        let by_bm25 = eval(&g, "?validate:2").unwrap();
        assert!(by_bm25.contains("validate_token"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
