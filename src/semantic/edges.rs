use super::codec::SEM_SCHEMA_VER;
use super::extract_c::{
    CCallbackAssign, CCallbackRegCall, CFieldMeta, CFnPtrTypedefMeta, CFunctionMeta,
    CGlobalFnPtrMeta, CIncludeMeta, CIndirectCall,
};
use super::extract_rust::{RawCallSite, RawImplHeader, RawUseImport};
use super::identity::{FileId, SemanticSymbolTable, StringId, SymbolId};
use super::lang_ir::{GenericLang, RawGenericCall, RawGenericImport, RawInherit, RawTypeBinding};
use crate::graph::FxHashMap;
use std::collections::HashSet;
use std::fmt;

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EdgeKind {
    Defines = 1,
    Owns = 2,
    Imports = 3,
    Implements = 4,
    Call = 5,
    MethodCall = 6,
    Reference = 7,
    Callback = 8,
    PossibleTarget = 9,
    Cochange = 10,
}

impl EdgeKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Defines),
            2 => Some(Self::Owns),
            3 => Some(Self::Imports),
            4 => Some(Self::Implements),
            5 => Some(Self::Call),
            6 => Some(Self::MethodCall),
            7 => Some(Self::Reference),
            8 => Some(Self::Callback),
            9 => Some(Self::PossibleTarget),
            10 => Some(Self::Cochange),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Defines => "defines",
            Self::Owns => "owns",
            Self::Imports => "imports",
            Self::Implements => "implements",
            Self::Call => "call",
            Self::MethodCall => "method_call",
            Self::Reference => "reference",
            Self::Callback => "callback",
            Self::PossibleTarget => "possible_target",
            Self::Cochange => "cochange",
        }
    }
}

impl fmt::Display for EdgeKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EvidenceKind {
    Exact = 1,
    Scoped = 2,
    Heuristic = 3,
    Temporal = 4,
    Ambiguous = 5,
    Unresolved = 6,
}

impl EvidenceKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Exact),
            2 => Some(Self::Scoped),
            3 => Some(Self::Heuristic),
            4 => Some(Self::Temporal),
            5 => Some(Self::Ambiguous),
            6 => Some(Self::Unresolved),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Scoped => "scoped",
            Self::Heuristic => "heuristic",
            Self::Temporal => "temporal",
            Self::Ambiguous => "ambiguous",
            Self::Unresolved => "unresolved",
        }
    }
}

impl fmt::Display for EvidenceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResolutionKind {
    SyntacticFact = 1,
    DirectStatic = 2,
    ScopedImport = 3,
    TraitDispatch = 4,
    CallbackDispatch = 5,
    TemporalHistory = 6,
    HeuristicMatch = 7,
    UnresolvedTarget = 8,
}

impl ResolutionKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::SyntacticFact),
            2 => Some(Self::DirectStatic),
            3 => Some(Self::ScopedImport),
            4 => Some(Self::TraitDispatch),
            5 => Some(Self::CallbackDispatch),
            6 => Some(Self::TemporalHistory),
            7 => Some(Self::HeuristicMatch),
            8 => Some(Self::UnresolvedTarget),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SyntacticFact => "syntactic_fact",
            Self::DirectStatic => "direct_static",
            Self::ScopedImport => "scoped_import",
            Self::TraitDispatch => "trait_dispatch",
            Self::CallbackDispatch => "callback_dispatch",
            Self::TemporalHistory => "temporal_history",
            Self::HeuristicMatch => "heuristic_match",
            Self::UnresolvedTarget => "unresolved_target",
        }
    }
}

impl fmt::Display for ResolutionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AnalysisScope {
    File = 1,
    Module = 2,
    Repository = 3,
    Workspace = 4,
}

impl AnalysisScope {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::File),
            2 => Some(Self::Module),
            3 => Some(Self::Repository),
            4 => Some(Self::Workspace),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Module => "module",
            Self::Repository => "repository",
            Self::Workspace => "workspace",
        }
    }
}

impl fmt::Display for AnalysisScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceLocation {
    pub file_id: FileId,
    pub line: u32,
    pub end_line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Provenance {
    pub location: SourceLocation,
    pub extraction_rule: StringId,
    pub resolution_rule: StringId,
    pub scope: AnalysisScope,
    pub reason: StringId,
    pub schema_version: u16,
    pub alternative_targets: Vec<SymbolId>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SemanticEdge {
    pub source: SymbolId,
    pub target: SymbolId,
    pub relation: EdgeKind,
    pub evidence: EvidenceKind,
    pub resolution: ResolutionKind,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnresolvedRef {
    pub source: SymbolId,
    pub relation: EdgeKind,
    pub raw_target: StringId,
    pub resolution: ResolutionKind,
    pub provenance: Provenance,
    pub candidate_targets: Vec<SymbolId>,
}

#[derive(Clone, Debug)]
pub(crate) struct CachedRustFileMeta {
    pub rel_path: String,
    pub imports: Vec<RawUseImport>,
    pub impl_headers: Vec<RawImplHeader>,
    pub call_sites: Vec<RawCallSite>,
}

#[derive(Clone, Debug)]
pub(crate) struct CachedCFileMeta {
    pub rel_path: String,
    pub includes: Vec<CIncludeMeta>,
    pub fn_ptr_typedefs: Vec<CFnPtrTypedefMeta>,
    pub fields: Vec<CFieldMeta>,
    pub global_fn_ptrs: Vec<CGlobalFnPtrMeta>,
    pub functions: Vec<CFunctionMeta>,
    pub callback_assigns: Vec<CCallbackAssign>,
    pub callback_regs: Vec<CCallbackRegCall>,
    pub indirect_calls: Vec<CIndirectCall>,
    pub global_struct_vars: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub(crate) struct CachedGenericFileMeta {
    pub rel_path: String,
    pub lang: GenericLang,
    pub imports: Vec<RawGenericImport>,
    pub inherits: Vec<RawInherit>,
    pub type_bindings: Vec<RawTypeBinding>,
    pub calls: Vec<RawGenericCall>,
}

#[derive(Clone, Debug)]
pub struct SemanticGraph {
    pub table: SemanticSymbolTable,
    pub edges: Vec<SemanticEdge>,
    pub unresolved: Vec<UnresolvedRef>,
    pub(crate) cached_rust_meta: Vec<CachedRustFileMeta>,
    pub(crate) cached_c_meta: Vec<CachedCFileMeta>,
    pub(crate) cached_generic_meta: Vec<CachedGenericFileMeta>,
}

impl PartialEq for SemanticGraph {
    fn eq(&self, other: &Self) -> bool {
        self.table == other.table
            && self.edges == other.edges
            && self.unresolved == other.unresolved
    }
}

impl Eq for SemanticGraph {}

fn require_non_empty_str(
    table: &SemanticSymbolTable,
    id: StringId,
    field: &str,
) -> Result<(), String> {
    let Some(s) = table.strings.get(id.0 as usize) else {
        return Err(format!("{field} StringId({}) out of bounds", id.0));
    };
    if s.is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    Ok(())
}

fn validate_sorted_symbol_ids(ids: &[SymbolId], n_sym: usize, field: &str) -> Result<(), String> {
    for &sid in ids {
        if sid.0 as usize >= n_sym {
            return Err(format!(
                "{field} SymbolId({}) out of bounds ({n_sym})",
                sid.0
            ));
        }
    }
    for w in ids.windows(2) {
        if w[0] >= w[1] {
            return Err(format!(
                "{field} must be strictly sorted with no duplicates"
            ));
        }
    }
    Ok(())
}

fn validate_provenance(
    table: &SemanticSymbolTable,
    file_ids: &HashSet<FileId>,
    prov: &Provenance,
    label: &str,
) -> Result<(), String> {
    if !file_ids.contains(&prov.location.file_id) {
        return Err(format!(
            "{label} provenance file_id FileId({}) not found",
            prov.location.file_id.0
        ));
    }
    if prov.location.line == 0 {
        return Err(format!("{label} provenance line must be >= 1"));
    }
    if prov.location.end_line < prov.location.line {
        return Err(format!("{label} provenance end_line must be >= line"));
    }
    require_non_empty_str(table, prov.extraction_rule, "extraction_rule")?;
    require_non_empty_str(table, prov.resolution_rule, "resolution_rule")?;
    require_non_empty_str(table, prov.reason, "reason")?;
    if prov.schema_version != SEM_SCHEMA_VER {
        return Err(format!(
            "{label} provenance schema_version {} != expected {SEM_SCHEMA_VER}",
            prov.schema_version
        ));
    }
    validate_sorted_symbol_ids(
        &prov.alternative_targets,
        table.symbols.len(),
        "alternative_targets",
    )?;
    Ok(())
}

fn validate_edge_with_files(
    table: &SemanticSymbolTable,
    file_ids: &HashSet<FileId>,
    edge: &SemanticEdge,
) -> Result<(), String> {
    let n_sym = table.symbols.len();
    if edge.source.0 as usize >= n_sym {
        return Err(format!(
            "edge source SymbolId({}) out of bounds ({n_sym})",
            edge.source.0
        ));
    }
    if edge.target.0 as usize >= n_sym {
        return Err(format!(
            "edge target SymbolId({}) out of bounds ({n_sym})",
            edge.target.0
        ));
    }
    validate_provenance(table, file_ids, &edge.provenance, "edge")?;

    if edge.evidence == EvidenceKind::Unresolved {
        return Err("SemanticEdge must not carry EvidenceKind::Unresolved".to_string());
    }
    if edge.resolution == ResolutionKind::UnresolvedTarget {
        return Err("SemanticEdge must not carry ResolutionKind::UnresolvedTarget".to_string());
    }

    if edge.relation == EdgeKind::Cochange {
        if edge.evidence != EvidenceKind::Temporal
            || edge.resolution != ResolutionKind::TemporalHistory
        {
            return Err(
                "EdgeKind::Cochange requires EvidenceKind::Temporal and ResolutionKind::TemporalHistory"
                    .to_string(),
            );
        }
    } else if edge.evidence == EvidenceKind::Temporal
        || edge.resolution == ResolutionKind::TemporalHistory
    {
        return Err(
            "non-Cochange edge must not carry EvidenceKind::Temporal or ResolutionKind::TemporalHistory"
                .to_string(),
        );
    }

    Ok(())
}

fn validate_unresolved_with_files(
    table: &SemanticSymbolTable,
    file_ids: &HashSet<FileId>,
    uref: &UnresolvedRef,
) -> Result<(), String> {
    let n_sym = table.symbols.len();
    if uref.source.0 as usize >= n_sym {
        return Err(format!(
            "unresolved source SymbolId({}) out of bounds ({n_sym})",
            uref.source.0
        ));
    }
    if uref.relation == EdgeKind::Cochange {
        return Err("UnresolvedRef must not have relation EdgeKind::Cochange".to_string());
    }
    if uref.resolution == ResolutionKind::TemporalHistory {
        return Err(
            "UnresolvedRef must not have resolution ResolutionKind::TemporalHistory".to_string(),
        );
    }
    require_non_empty_str(table, uref.raw_target, "raw_target")?;
    validate_provenance(table, file_ids, &uref.provenance, "unresolved")?;
    validate_sorted_symbol_ids(&uref.candidate_targets, n_sym, "candidate_targets")?;
    Ok(())
}

type ProvSortKey<'a> = (
    &'a str,
    u32,
    u32,
    &'a str,
    &'a str,
    AnalysisScope,
    &'a str,
    u16,
    &'a [SymbolId],
);

fn prov_sort_key<'a>(table: &'a SemanticSymbolTable, p: &'a Provenance) -> ProvSortKey<'a> {
    (
        table.file_path(p.location.file_id),
        p.location.line,
        p.location.end_line,
        table.str(p.extraction_rule),
        table.str(p.resolution_rule),
        p.scope,
        table.str(p.reason),
        p.schema_version,
        p.alternative_targets.as_slice(),
    )
}

type EdgeSortKey<'a> = (
    (SymbolId, SymbolId, EdgeKind, EvidenceKind, ResolutionKind),
    ProvSortKey<'a>,
);

fn edge_sort_key<'a>(table: &'a SemanticSymbolTable, e: &'a SemanticEdge) -> EdgeSortKey<'a> {
    (
        (e.source, e.target, e.relation, e.evidence, e.resolution),
        prov_sort_key(table, &e.provenance),
    )
}

type UnresolvedSortKey<'a> = (
    (SymbolId, EdgeKind, &'a str, ResolutionKind),
    ProvSortKey<'a>,
    &'a [SymbolId],
);

fn unresolved_sort_key<'a>(
    table: &'a SemanticSymbolTable,
    u: &'a UnresolvedRef,
) -> UnresolvedSortKey<'a> {
    (
        (u.source, u.relation, table.str(u.raw_target), u.resolution),
        prov_sort_key(table, &u.provenance),
        u.candidate_targets.as_slice(),
    )
}

impl SemanticGraph {
    pub fn intern_string(&mut self, s: &str) -> StringId {
        if let Some(pos) = self.table.strings.iter().position(|existing| existing == s) {
            return StringId(pos as u32);
        }
        let id = StringId(self.table.strings.len() as u32);
        self.table.strings.push(s.to_string());
        id
    }

    pub fn intern_with_map(&mut self, map: &mut FxHashMap<String, StringId>, s: &str) -> StringId {
        if let Some(&id) = map.get(s) {
            return id;
        }
        let id = StringId(self.table.strings.len() as u32);
        self.table.strings.push(s.to_string());
        map.insert(s.to_string(), id);
        id
    }

    pub fn push_edge(&mut self, edge: SemanticEdge) -> Result<(), String> {
        let file_ids: HashSet<FileId> = self.table.files.iter().map(|f| f.file_id).collect();
        validate_edge_with_files(&self.table, &file_ids, &edge)?;
        self.edges.push(edge);
        Ok(())
    }

    pub fn push_unresolved(&mut self, uref: UnresolvedRef) -> Result<(), String> {
        let file_ids: HashSet<FileId> = self.table.files.iter().map(|f| f.file_id).collect();
        validate_unresolved_with_files(&self.table, &file_ids, &uref)?;
        self.unresolved.push(uref);
        Ok(())
    }

    pub fn canonicalize(&mut self) {
        for edge in &mut self.edges {
            edge.provenance.alternative_targets.sort();
            edge.provenance.alternative_targets.dedup();
        }
        for uref in &mut self.unresolved {
            uref.provenance.alternative_targets.sort();
            uref.provenance.alternative_targets.dedup();
            uref.candidate_targets.sort();
            uref.candidate_targets.dedup();
        }

        let table = &self.table;
        self.edges
            .sort_by(|a, b| edge_sort_key(table, a).cmp(&edge_sort_key(table, b)));
        self.edges
            .dedup_by(|a, b| edge_sort_key(table, a) == edge_sort_key(table, b));

        self.unresolved
            .sort_by(|a, b| unresolved_sort_key(table, a).cmp(&unresolved_sort_key(table, b)));
        self.unresolved
            .dedup_by(|a, b| unresolved_sort_key(table, a) == unresolved_sort_key(table, b));
    }

    pub fn validate(&self) -> Result<(), String> {
        self.table.verify_no_collisions()?;
        let file_ids: HashSet<FileId> = self.table.files.iter().map(|f| f.file_id).collect();

        for edge in &self.edges {
            validate_edge_with_files(&self.table, &file_ids, edge)?;
        }
        for w in self.edges.windows(2) {
            if edge_sort_key(&self.table, &w[0]) >= edge_sort_key(&self.table, &w[1]) {
                return Err("edges must be canonically sorted with no duplicates".to_string());
            }
        }

        for uref in &self.unresolved {
            validate_unresolved_with_files(&self.table, &file_ids, uref)?;
        }
        for w in self.unresolved.windows(2) {
            if unresolved_sort_key(&self.table, &w[0]) >= unresolved_sort_key(&self.table, &w[1]) {
                return Err(
                    "unresolved refs must be canonically sorted with no duplicates".to_string(),
                );
            }
        }

        Ok(())
    }

    pub fn outgoing(&self, source: SymbolId) -> Vec<&SemanticEdge> {
        self.edges.iter().filter(|e| e.source == source).collect()
    }

    pub fn incoming(&self, target: SymbolId) -> Vec<&SemanticEdge> {
        self.edges.iter().filter(|e| e.target == target).collect()
    }

    pub fn unresolved_from(&self, source: SymbolId) -> Vec<&UnresolvedRef> {
        self.unresolved
            .iter()
            .filter(|u| u.source == source)
            .collect()
    }
}
