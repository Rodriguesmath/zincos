use super::build_graph_full;
use super::codec::{
    check_file_compat, load_graph, save_graph_atomic, CompatibilityStatus, FileCompatibility,
    SEM_SCHEMA_VER,
};
use super::edges::{EdgeKind, SemanticEdge, SemanticGraph, UnresolvedRef};
use super::identity::{SymbolId, SymbolIdentity};
use crate::json::escape_str;
use crate::security::{is_sensitive_secret_file, path_touches_git_internal};
use std::collections::{HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};

pub const DEFAULT_QUERY_DEPTH: usize = 2;
pub const MAX_QUERY_DEPTH: usize = 6;
pub const DEFAULT_QUERY_LIMIT: usize = 50;
pub const MAX_QUERY_LIMIT: usize = 500;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolSummary {
    pub id: u32,
    pub canonical_key: String,
    pub name: String,
    pub kind: String,
    pub path: String,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocationView {
    pub path: String,
    pub line: u32,
    pub end_line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeView {
    pub source: String,
    pub source_path: String,
    pub source_line: u32,
    pub relation: String,
    pub target: String,
    pub target_path: String,
    pub target_line: u32,
    pub evidence: String,
    pub resolution: String,
    pub scope: String,
    pub extraction_rule: String,
    pub resolution_rule: String,
    pub reason: String,
    pub location: LocationView,
    pub alternative_targets: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnresolvedView {
    pub source: String,
    pub relation: String,
    pub raw_target: String,
    pub resolution: String,
    pub reason: String,
    pub location: LocationView,
    pub candidate_targets: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryResult {
    pub command: &'static str,
    pub symbol: SymbolSummary,
    pub direction: &'static str,
    pub depth: usize,
    pub limit: usize,
    pub truncated: bool,
    pub edges: Vec<EdgeView>,
    pub unresolved: Vec<UnresolvedView>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueryError {
    NotFound {
        query: String,
        hint: Option<&'static str>,
    },
    Ambiguous {
        query: String,
        candidates: Vec<SymbolSummary>,
    },
    IncompatibleIndex {
        message: String,
    },
    InvalidInput {
        message: String,
    },
}

impl QueryError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::NotFound { .. } => "not_found",
            Self::Ambiguous { .. } => "ambiguous",
            Self::IncompatibleIndex { .. } => "incompatible_index",
            Self::InvalidInput { .. } => "invalid_input",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::NotFound { query, hint } => match hint {
                Some(h) => format!("ERR:symbol_not_found:{query} ({h})"),
                None => format!("ERR:symbol_not_found:{query}"),
            },
            Self::Ambiguous { query, candidates } => {
                let mut msg = format!(
                    "ERR:symbol_ambiguous:{query} ({} candidates):",
                    candidates.len()
                );
                for c in candidates {
                    msg.push_str(&format!(
                        " {}:{} ({} {})",
                        c.path, c.line, c.kind, c.canonical_key
                    ));
                }
                msg
            }
            Self::IncompatibleIndex { message } | Self::InvalidInput { message } => message.clone(),
        }
    }

    pub fn exit_code(&self) -> u8 {
        match self {
            Self::InvalidInput { .. } => 2,
            Self::NotFound { .. } | Self::Ambiguous { .. } | Self::IncompatibleIndex { .. } => 1,
        }
    }

    pub fn format_text(&self) -> String {
        match self {
            Self::Ambiguous { query, candidates } => {
                let mut out = format!(
                    "ERR:symbol_ambiguous:{query} ({} candidates)\n",
                    candidates.len()
                );
                for c in candidates {
                    out.push_str(&format!(
                        "  {}:{} [{}] {} ({})\n",
                        c.path, c.line, c.kind, c.name, c.canonical_key
                    ));
                }
                out
            }
            _ => format!("{}\n", self.message()),
        }
    }

    pub fn format_json(&self) -> String {
        let cands = match self {
            Self::Ambiguous { candidates, .. } => candidates
                .iter()
                .map(|c| format!("\"{}\"", escape_str(&c.canonical_key)))
                .collect::<Vec<_>>()
                .join(","),
            _ => String::new(),
        };
        format!(
            "{{\"schema_version\":{},\"error\":\"{}\",\"message\":\"{}\",\"candidates\":[{}]}}",
            SEM_SCHEMA_VER,
            escape_str(self.error_code()),
            escape_str(&self.message()),
            cands
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct RelationsOpts<'a> {
    pub incoming: bool,
    pub kind: Option<&'a str>,
    pub limit: usize,
}

#[derive(Clone, Debug, Default)]
pub struct ExplainOpts<'a> {
    pub target: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub limit: usize,
}

#[derive(Clone, Debug)]
pub struct SemImpactOpts {
    pub depth: usize,
    pub limit: usize,
}

impl Default for SemImpactOpts {
    fn default() -> Self {
        Self {
            depth: DEFAULT_QUERY_DEPTH,
            limit: DEFAULT_QUERY_LIMIT,
        }
    }
}

pub fn clamp_depth(depth: usize) -> usize {
    depth.clamp(1, MAX_QUERY_DEPTH)
}

pub fn clamp_limit(limit: usize) -> usize {
    if limit == 0 {
        DEFAULT_QUERY_LIMIT
    } else {
        limit.clamp(1, MAX_QUERY_LIMIT)
    }
}

pub fn sem_path_for(idx_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.sem", idx_path.display()))
}

pub fn repo_key_for(repo_root: &Path) -> String {
    repo_root
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("repo")
        .to_string()
}

pub fn load_or_build_sem_graph(
    repo_root: &Path,
    idx_path: &Path,
    repo_key: &str,
    rebuild: bool,
) -> Result<SemanticGraph, QueryError> {
    let sem_path = sem_path_for(idx_path);
    if rebuild {
        let g =
            build_graph_full(repo_root, repo_key).map_err(|e| QueryError::IncompatibleIndex {
                message: format!("ERR:build_sem:{e}"),
            })?;
        save_graph_atomic(&g, &sem_path).map_err(|e| QueryError::IncompatibleIndex {
            message: format!("ERR:save_sem:{e}"),
        })?;
        return Ok(g);
    }

    match check_file_compat(&sem_path) {
        FileCompatibility::Missing => {
            let g = build_graph_full(repo_root, repo_key).map_err(|e| {
                QueryError::IncompatibleIndex {
                    message: format!("ERR:build_sem:{e}"),
                }
            })?;
            save_graph_atomic(&g, &sem_path).map_err(|e| QueryError::IncompatibleIndex {
                message: format!("ERR:save_sem:{e}"),
            })?;
            Ok(g)
        }
        FileCompatibility::Status(CompatibilityStatus::Current(v)) if v == SEM_SCHEMA_VER => {
            load_graph(&sem_path).map_err(|e| QueryError::IncompatibleIndex {
                message: format!("ERR:corrupt_sem:{e}"),
            })
        }
        FileCompatibility::Status(CompatibilityStatus::UpgradeRequired { found, expected }) => {
            Err(QueryError::IncompatibleIndex {
                message: format!(
                    "ERR:incompatible_sem:found=v{found},expected=v{expected}; pass --rebuild to regenerate"
                ),
            })
        }
        FileCompatibility::Status(CompatibilityStatus::DowngradeIncompatible {
            found,
            expected: _,
        })
        | FileCompatibility::Status(CompatibilityStatus::Current(found)) => {
            let expected = SEM_SCHEMA_VER;
            Err(QueryError::IncompatibleIndex {
                message: format!("ERR:incompatible_sem:found=v{found},expected=v{expected}"),
            })
        }
        FileCompatibility::Status(CompatibilityStatus::Invalid(e)) => {
            Err(QueryError::IncompatibleIndex {
                message: format!("ERR:corrupt_sem:{e}"),
            })
        }
        FileCompatibility::Io(e) => Err(QueryError::IncompatibleIndex {
            message: format!("ERR:corrupt_sem:{e}"),
        }),
    }
}

fn validate_query_security(q: &str) -> Result<(), QueryError> {
    if q.contains('\0') {
        return Err(QueryError::InvalidInput {
            message: "ERR:invalid_input:query contains null byte".to_string(),
        });
    }
    // Check path-like portions before `:` (if any) and full query for secrets/.git/traversal.
    let path_candidate = q.split_once(':').map(|(p, _)| p).unwrap_or(q);
    for candidate in [q, path_candidate] {
        let p = Path::new(candidate);
        if p.components().any(|c| matches!(c, Component::ParentDir)) {
            return Err(QueryError::InvalidInput {
                message: format!("ERR:invalid_input:path traversal rejected in query '{q}'"),
            });
        }
        if path_touches_git_internal(candidate) {
            return Err(QueryError::InvalidInput {
                message: format!("ERR:invalid_input:git internal path rejected in query '{q}'"),
            });
        }
        if let Some(fname) = p.file_name().and_then(|s| s.to_str()) {
            if is_sensitive_secret_file(fname) {
                return Err(QueryError::InvalidInput {
                    message: format!("ERR:invalid_input:sensitive file rejected in query '{q}'"),
                });
            }
        }
    }
    if Path::new(path_candidate).is_absolute() && !q.contains("::") {
        return Err(QueryError::InvalidInput {
            message: format!("ERR:invalid_input:absolute path rejected in query '{q}'"),
        });
    }
    Ok(())
}

fn symbol_summary(graph: &SemanticGraph, id: SymbolId) -> SymbolSummary {
    let sym = &graph.table.symbols[id.0 as usize];
    SymbolSummary {
        id: id.0,
        canonical_key: graph.table.canonical_key(id),
        name: graph.table.str(sym.name).to_string(),
        kind: sym.kind.as_str().to_string(),
        path: graph.table.file_path(sym.file_id).to_string(),
        line: sym.declaration_start.max(1),
    }
}

fn owner_name(graph: &SemanticGraph, sym: &SymbolIdentity) -> Option<String> {
    let oid = sym.owner?;
    let osym = graph.table.symbol(oid)?;
    Some(graph.table.str(osym.name).to_string())
}

fn owner_matches(oname: &str, owner_q: &str) -> bool {
    if oname == owner_q || oname.ends_with(&format!("::{owner_q}")) {
        return true;
    }
    if let Some(inner) = oname.strip_prefix('<').and_then(|s| s.strip_suffix('>')) {
        if let Some((self_ty, _trait_ty)) = inner.split_once(" as ") {
            let self_ty = self_ty.trim();
            if self_ty == owner_q || self_ty.ends_with(&format!("::{owner_q}")) {
                return true;
            }
        }
    }
    false
}

fn parse_owner_method(spec: &str) -> Option<(&str, &str)> {
    if let Some((owner, member)) = spec.rsplit_once("::") {
        if !owner.is_empty() && !member.is_empty() {
            return Some((owner, member));
        }
    }
    if let Some((owner, member)) = spec.rsplit_once('.') {
        if !owner.is_empty() && !member.is_empty() {
            return Some((owner, member));
        }
    }
    None
}

fn matches_file_scoped(graph: &SemanticGraph, file_part: &str, sym_part: &str) -> Vec<SymbolId> {
    let norm_file = file_part.replace('\\', "/");
    let norm_file = norm_file.strip_prefix("./").unwrap_or(&norm_file);
    let mut ids = Vec::new();
    for (i, sym) in graph.table.symbols.iter().enumerate() {
        let fpath = graph.table.file_path(sym.file_id);
        if fpath != norm_file {
            continue;
        }
        let sid = SymbolId(i as u32);
        let name = graph.table.str(sym.name);
        if let Some((owner_q, member_q)) = parse_owner_method(sym_part) {
            if name == member_q {
                if let Some(oname) = owner_name(graph, sym) {
                    if owner_matches(&oname, owner_q) {
                        ids.push(sid);
                    }
                }
            }
        } else if name == sym_part {
            ids.push(sid);
        }
    }
    ids
}

fn finalize_symbol_matches(
    graph: &SemanticGraph,
    query: &str,
    matches: Vec<SymbolId>,
) -> Result<SymbolId, QueryError> {
    if matches.is_empty() {
        let hint = if graph.table.symbols.is_empty() {
            Some("semantic graph has 0 symbols; try `zincos b .` or `zincos g`")
        } else {
            None
        };
        return Err(QueryError::NotFound {
            query: query.to_string(),
            hint,
        });
    }
    if matches.len() == 1 {
        return Ok(matches[0]);
    }
    let mut candidates: Vec<SymbolSummary> = matches
        .into_iter()
        .map(|id| symbol_summary(graph, id))
        .collect();
    candidates.sort_by(|a, b| {
        (&a.path, a.line, &a.kind, &a.name, &a.canonical_key).cmp(&(
            &b.path,
            b.line,
            &b.kind,
            &b.name,
            &b.canonical_key,
        ))
    });
    Err(QueryError::Ambiguous {
        query: query.to_string(),
        candidates,
    })
}

pub fn resolve_query_symbol(
    graph: &SemanticGraph,
    raw_query: &str,
) -> Result<SymbolId, QueryError> {
    let q = raw_query.trim();
    if q.is_empty() {
        return Err(QueryError::InvalidInput {
            message: "ERR:invalid_input:empty symbol query".to_string(),
        });
    }
    validate_query_security(q)?;

    // 1. Exact canonical_key match.
    for i in 0..graph.table.symbols.len() {
        let sid = SymbolId(i as u32);
        if graph.table.canonical_key(sid) == q {
            return Ok(sid);
        }
    }

    // 2. File-scoped `path:sym` or `path:Owner::method` (skip `Owner::method` without file prefix).
    if let Some((file_part, sym_part)) = q.split_once(':') {
        let is_double_colon = sym_part.starts_with(':');
        if !is_double_colon && !file_part.is_empty() && !sym_part.is_empty() {
            let file_norm = file_part.replace('\\', "/");
            let file_norm = file_norm.strip_prefix("./").unwrap_or(&file_norm);
            let known_file = graph
                .table
                .files
                .iter()
                .any(|f| graph.table.str(f.rel_path) == file_norm);
            let looks_like_file = known_file || file_norm.contains('/') || file_norm.contains('.');
            if looks_like_file {
                let ids = matches_file_scoped(graph, file_part, sym_part);
                return finalize_symbol_matches(graph, q, ids);
            }
        }
    }

    // 3. Qualified `Owner::method` or `Owner.method`.
    if let Some((owner_q, member_q)) = parse_owner_method(q) {
        let mut ids = Vec::new();
        for (i, sym) in graph.table.symbols.iter().enumerate() {
            if graph.table.str(sym.name) != member_q {
                continue;
            }
            if let Some(oname) = owner_name(graph, sym) {
                if owner_matches(&oname, owner_q) {
                    ids.push(SymbolId(i as u32));
                }
            }
        }
        return finalize_symbol_matches(graph, q, ids);
    }

    // 4. Bare name.
    let ids = graph.table.find_by_name(q);
    finalize_symbol_matches(graph, q, ids)
}

fn edge_to_view(graph: &SemanticGraph, e: &SemanticEdge) -> EdgeView {
    let src_sym = &graph.table.symbols[e.source.0 as usize];
    let dst_sym = &graph.table.symbols[e.target.0 as usize];
    let prov = &e.provenance;
    let alt_targets = prov
        .alternative_targets
        .iter()
        .map(|&sid| graph.table.canonical_key(sid))
        .collect();
    EdgeView {
        source: graph.table.canonical_key(e.source),
        source_path: graph.table.file_path(src_sym.file_id).to_string(),
        source_line: src_sym.declaration_start.max(1),
        relation: e.relation.as_str().to_string(),
        target: graph.table.canonical_key(e.target),
        target_path: graph.table.file_path(dst_sym.file_id).to_string(),
        target_line: dst_sym.declaration_start.max(1),
        evidence: e.evidence.as_str().to_string(),
        resolution: e.resolution.as_str().to_string(),
        scope: prov.scope.as_str().to_string(),
        extraction_rule: graph.table.str(prov.extraction_rule).to_string(),
        resolution_rule: graph.table.str(prov.resolution_rule).to_string(),
        reason: graph.table.str(prov.reason).to_string(),
        location: LocationView {
            path: graph.table.file_path(prov.location.file_id).to_string(),
            line: prov.location.line,
            end_line: prov.location.end_line,
        },
        alternative_targets: alt_targets,
    }
}

fn unresolved_to_view(graph: &SemanticGraph, u: &UnresolvedRef) -> UnresolvedView {
    let prov = &u.provenance;
    let candidates = u
        .candidate_targets
        .iter()
        .map(|&sid| graph.table.canonical_key(sid))
        .collect();
    UnresolvedView {
        source: graph.table.canonical_key(u.source),
        relation: u.relation.as_str().to_string(),
        raw_target: graph.table.str(u.raw_target).to_string(),
        resolution: u.resolution.as_str().to_string(),
        reason: graph.table.str(prov.reason).to_string(),
        location: LocationView {
            path: graph.table.file_path(prov.location.file_id).to_string(),
            line: prov.location.line,
            end_line: prov.location.end_line,
        },
        candidate_targets: candidates,
    }
}

fn sort_edges(edges: &mut [EdgeView]) {
    edges.sort_by(|a, b| {
        (
            &a.relation,
            &a.evidence,
            &a.source_path,
            a.source_line,
            &a.target_path,
            a.target_line,
            &a.source,
            &a.target,
        )
            .cmp(&(
                &b.relation,
                &b.evidence,
                &b.source_path,
                b.source_line,
                &b.target_path,
                b.target_line,
                &b.source,
                &b.target,
            ))
    });
}

fn sort_unresolved(unresolved: &mut [UnresolvedView]) {
    unresolved.sort_by(|a, b| {
        (
            &a.relation,
            &a.location.path,
            a.location.line,
            &a.raw_target,
            &a.source,
        )
            .cmp(&(
                &b.relation,
                &b.location.path,
                b.location.line,
                &b.raw_target,
                &b.source,
            ))
    });
}

fn parse_kind_filter(kind: Option<&str>) -> Result<Option<String>, QueryError> {
    let Some(k) = kind.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let lower = k.to_ascii_lowercase();
    let valid = [
        EdgeKind::Defines.as_str(),
        EdgeKind::Owns.as_str(),
        EdgeKind::Imports.as_str(),
        EdgeKind::Implements.as_str(),
        EdgeKind::Call.as_str(),
        EdgeKind::MethodCall.as_str(),
        EdgeKind::Reference.as_str(),
        EdgeKind::Callback.as_str(),
        EdgeKind::PossibleTarget.as_str(),
        EdgeKind::Cochange.as_str(),
    ];
    if !valid.contains(&lower.as_str()) {
        return Err(QueryError::InvalidInput {
            message: format!("ERR:invalid_input:unknown relation kind '{k}'"),
        });
    }
    Ok(Some(lower))
}

fn apply_limit(
    edges: &mut Vec<EdgeView>,
    unresolved: &mut Vec<UnresolvedView>,
    limit: usize,
) -> bool {
    let mut truncated = false;
    if edges.len() > limit {
        edges.truncate(limit);
        truncated = true;
    }
    if unresolved.len() > limit {
        unresolved.truncate(limit);
        truncated = true;
    }
    truncated
}

pub fn query_relations(
    graph: &SemanticGraph,
    symbol: &str,
    opts: &RelationsOpts<'_>,
) -> Result<QueryResult, QueryError> {
    let sid = resolve_query_symbol(graph, symbol)?;
    let kind_filter = parse_kind_filter(opts.kind)?;
    let limit = clamp_limit(opts.limit);

    let raw_edges = if opts.incoming {
        graph.incoming(sid)
    } else {
        graph.outgoing(sid)
    };
    let mut edges: Vec<EdgeView> = raw_edges
        .into_iter()
        .filter(|e| {
            kind_filter
                .as_deref()
                .is_none_or(|k| e.relation.as_str() == k)
        })
        .map(|e| edge_to_view(graph, e))
        .collect();
    sort_edges(&mut edges);

    let mut unresolved: Vec<UnresolvedView> = if opts.incoming {
        Vec::new()
    } else {
        graph
            .unresolved_from(sid)
            .into_iter()
            .filter(|u| {
                kind_filter
                    .as_deref()
                    .is_none_or(|k| u.relation.as_str() == k)
            })
            .map(|u| unresolved_to_view(graph, u))
            .collect()
    };
    sort_unresolved(&mut unresolved);

    let truncated = apply_limit(&mut edges, &mut unresolved, limit);
    Ok(QueryResult {
        command: "relations",
        symbol: symbol_summary(graph, sid),
        direction: if opts.incoming {
            "incoming"
        } else {
            "outgoing"
        },
        depth: 1,
        limit,
        truncated,
        edges,
        unresolved,
    })
}

pub fn query_explain(
    graph: &SemanticGraph,
    symbol: &str,
    opts: &ExplainOpts<'_>,
) -> Result<QueryResult, QueryError> {
    let sid = resolve_query_symbol(graph, symbol)?;
    let target_id = match opts.target.map(str::trim).filter(|s| !s.is_empty()) {
        Some(t) => Some(resolve_query_symbol(graph, t)?),
        None => None,
    };
    let kind_filter = parse_kind_filter(opts.kind)?;
    let limit = clamp_limit(opts.limit);

    let mut edges: Vec<EdgeView> = graph
        .outgoing(sid)
        .into_iter()
        .filter(|e| target_id.is_none_or(|tid| e.target == tid))
        .filter(|e| {
            kind_filter
                .as_deref()
                .is_none_or(|k| e.relation.as_str() == k)
        })
        .map(|e| edge_to_view(graph, e))
        .collect();
    sort_edges(&mut edges);

    let mut unresolved: Vec<UnresolvedView> = if target_id.is_some() {
        Vec::new()
    } else {
        graph
            .unresolved_from(sid)
            .into_iter()
            .filter(|u| {
                kind_filter
                    .as_deref()
                    .is_none_or(|k| u.relation.as_str() == k)
            })
            .map(|u| unresolved_to_view(graph, u))
            .collect()
    };
    sort_unresolved(&mut unresolved);

    let truncated = apply_limit(&mut edges, &mut unresolved, limit);
    Ok(QueryResult {
        command: "explain",
        symbol: symbol_summary(graph, sid),
        direction: "outgoing",
        depth: 1,
        limit,
        truncated,
        edges,
        unresolved,
    })
}

pub fn query_sem_impact(
    graph: &SemanticGraph,
    symbol: &str,
    opts: &SemImpactOpts,
) -> Result<QueryResult, QueryError> {
    let start = resolve_query_symbol(graph, symbol)?;
    let depth = clamp_depth(opts.depth);
    let limit = clamp_limit(opts.limit);

    // Reverse BFS over incoming semantic edges to find impacted dependents.
    let mut visited: HashSet<SymbolId> = HashSet::new();
    let mut seen_edge_idx: HashSet<usize> = HashSet::new();
    let mut queue: VecDeque<(SymbolId, usize)> = VecDeque::new();
    visited.insert(start);
    queue.push_back((start, 0));

    let mut collected_edges: Vec<EdgeView> = Vec::new();
    while let Some((cur, d)) = queue.pop_front() {
        if d >= depth {
            continue;
        }
        for (idx, edge) in graph.edges.iter().enumerate() {
            if edge.target == cur && seen_edge_idx.insert(idx) {
                collected_edges.push(edge_to_view(graph, edge));
                if visited.insert(edge.source) {
                    queue.push_back((edge.source, d + 1));
                }
            }
        }
    }
    sort_edges(&mut collected_edges);

    let mut unresolved: Vec<UnresolvedView> = Vec::new();
    let truncated = apply_limit(&mut collected_edges, &mut unresolved, limit);
    Ok(QueryResult {
        command: "sem-impact",
        symbol: symbol_summary(graph, start),
        direction: "incoming",
        depth,
        limit,
        truncated,
        edges: collected_edges,
        unresolved,
    })
}

fn compact_sym_key(canonical: &str) -> String {
    // canonical_key format: {repo}::{file_path}::{module_path}::{owner_chain}::{kind}::{name}@{line}#{disambig}
    let mut rest = canonical;
    for _ in 0..3 {
        let Some((_, tail)) = rest.split_once("::") else {
            return canonical.to_string();
        };
        rest = tail;
    }
    let rest = rest.trim_start_matches(':');
    if let Some((head, tail)) = rest.rsplit_once('@') {
        if let Some((_, dis)) = tail.split_once('#') {
            if dis == "0" {
                return head.to_string();
            }
            return format!("{head}#{dis}");
        }
        return head.to_string();
    }
    rest.to_string()
}

pub fn format_text(res: &QueryResult) -> String {
    let mut out = String::new();
    // The full canonical key is 110-odd characters -- `Zincos::src/…::crate::…::impl_method::parse_escape@301#0`
    // -- and `explain` printed it for both ends of every edge, which is the same name twice
    // on a line whose payload is the rule and the reason. Text keeps the compact form; the
    // machine answer (`--format json`) keeps the key, because resolving one is its job.
    let header_sym = compact_sym_key(&res.symbol.canonical_key);
    out.push_str(&format!(
        "{} {} ({}:{} [{}]) dir={} depth={} edges={} unresolved={}{}\n",
        res.command,
        header_sym,
        res.symbol.path,
        res.symbol.line,
        res.symbol.kind,
        res.direction,
        res.depth,
        res.edges.len(),
        res.unresolved.len(),
        if res.truncated { " truncated=true" } else { "" }
    ));
    if res.command == "explain" {
        for e in &res.edges {
            out.push_str(&format!(
                "  [{}|{}|{}] {} -> {} @{}:{}-{} rule={}/{} reason={} scope={}\n",
                e.relation,
                e.evidence,
                e.resolution,
                compact_sym_key(&e.source),
                compact_sym_key(&e.target),
                e.location.path,
                e.location.line,
                e.location.end_line,
                e.extraction_rule,
                e.resolution_rule,
                e.reason,
                e.scope
            ));
            if !e.alternative_targets.is_empty() {
                out.push_str(&format!(
                    "    alternatives: {}\n",
                    e.alternative_targets.join(", ")
                ));
            }
        }
    } else {
        let mut prev_line: Option<String> = None;
        let mut rep = 1usize;
        let flush = |out: &mut String, prev: &mut Option<String>, rep: &mut usize| {
            if let Some(line) = prev.take() {
                if *rep > 1 {
                    out.push_str(&format!("{line} [x{}]\n", *rep));
                } else {
                    out.push_str(&line);
                    out.push('\n');
                }
                *rep = 1;
            }
        };
        for e in &res.edges {
            let line = format!(
                "  [{}|{}] {}:{} -> {}:{} ({} -> {})",
                e.relation,
                e.evidence,
                e.source_path,
                e.source_line,
                e.target_path,
                e.target_line,
                compact_sym_key(&e.source),
                compact_sym_key(&e.target)
            );
            if prev_line.as_deref() == Some(line.as_str()) {
                rep += 1;
            } else {
                flush(&mut out, &mut prev_line, &mut rep);
                prev_line = Some(line);
            }
        }
        flush(&mut out, &mut prev_line, &mut rep);
    }
    for u in &res.unresolved {
        let src = if res.command == "explain" {
            compact_sym_key(&u.source).to_string()
        } else {
            compact_sym_key(&u.source)
        };
        out.push_str(&format!(
            "  [unresolved|{}] {} -> {} @{}:{} reason={}\n",
            u.relation, src, u.raw_target, u.location.path, u.location.line, u.reason
        ));
    }
    out
}

pub fn format_json(res: &QueryResult) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{{\"schema_version\":{},\"command\":\"{}\",\"symbol\":{{\"id\":{},\"canonical_key\":\"{}\",\"name\":\"{}\",\"kind\":\"{}\",\"path\":\"{}\",\"line\":{}}},\"direction\":\"{}\",\"depth\":{},\"limit\":{},\"truncated\":{},\"edges\":[",
        SEM_SCHEMA_VER,
        escape_str(res.command),
        res.symbol.id,
        escape_str(&res.symbol.canonical_key),
        escape_str(&res.symbol.name),
        escape_str(&res.symbol.kind),
        escape_str(&res.symbol.path),
        res.symbol.line,
        escape_str(res.direction),
        res.depth,
        res.limit,
        res.truncated
    ));
    for (i, e) in res.edges.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let alts = e
            .alternative_targets
            .iter()
            .map(|a| format!("\"{}\"", escape_str(a)))
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&format!(
            "{{\"source\":\"{}\",\"source_path\":\"{}\",\"source_line\":{},\"relation\":\"{}\",\"target\":\"{}\",\"target_path\":\"{}\",\"target_line\":{},\"evidence\":\"{}\",\"resolution\":\"{}\",\"scope\":\"{}\",\"extraction_rule\":\"{}\",\"resolution_rule\":\"{}\",\"reason\":\"{}\",\"location\":{{\"path\":\"{}\",\"line\":{},\"end_line\":{}}},\"alternative_targets\":[{}]}}",
            escape_str(&e.source),
            escape_str(&e.source_path),
            e.source_line,
            escape_str(&e.relation),
            escape_str(&e.target),
            escape_str(&e.target_path),
            e.target_line,
            escape_str(&e.evidence),
            escape_str(&e.resolution),
            escape_str(&e.scope),
            escape_str(&e.extraction_rule),
            escape_str(&e.resolution_rule),
            escape_str(&e.reason),
            escape_str(&e.location.path),
            e.location.line,
            e.location.end_line,
            alts
        ));
    }
    out.push_str("],\"unresolved\":[");
    for (i, u) in res.unresolved.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let cands = u
            .candidate_targets
            .iter()
            .map(|c| format!("\"{}\"", escape_str(c)))
            .collect::<Vec<_>>()
            .join(",");
        out.push_str(&format!(
            "{{\"source\":\"{}\",\"relation\":\"{}\",\"raw_target\":\"{}\",\"resolution\":\"{}\",\"reason\":\"{}\",\"location\":{{\"path\":\"{}\",\"line\":{},\"end_line\":{}}},\"candidate_targets\":[{}]}}",
            escape_str(&u.source),
            escape_str(&u.relation),
            escape_str(&u.raw_target),
            escape_str(&u.resolution),
            escape_str(&u.reason),
            escape_str(&u.location.path),
            u.location.line,
            u.location.end_line,
            cands
        ));
    }
    out.push_str("]}");
    out
}
