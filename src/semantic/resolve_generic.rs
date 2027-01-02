use super::codec::SEM_SCHEMA_VER;
use super::edges::{
    AnalysisScope, EdgeKind, EvidenceKind, Provenance, ResolutionKind, SemanticEdge, SemanticGraph,
    SourceLocation, UnresolvedRef,
};
use super::identity::{FileId, SemanticSymbolKind, StringId, SymbolId};
use super::lang_ir::{GenericLang, RawGenericCall, RawGenericImport, RawInherit, RawTypeBinding};
use crate::graph::FxHashMap;
use std::collections::HashSet;

pub(crate) struct GenericFileResolutionInput<'a> {
    pub file_id: FileId,
    pub rel_path: &'a str,
    pub _lang: GenericLang,
    pub local_to_global: &'a [SymbolId],
    pub imports: &'a [RawGenericImport],
    pub inherits: &'a [RawInherit],
    pub type_bindings: &'a [RawTypeBinding],
    pub calls: &'a [RawGenericCall],
}

#[allow(clippy::too_many_arguments)] // explicit resolution context; a struct would only add plumbing
fn push_edge(
    graph: &mut SemanticGraph,
    intern: &mut FxHashMap<String, StringId>,
    source: SymbolId,
    target: SymbolId,
    relation: EdgeKind,
    evidence: EvidenceKind,
    resolution: ResolutionKind,
    file_id: FileId,
    line: u32,
    scope: AnalysisScope,
    ext_rule: &str,
    res_rule: &str,
    reason: &str,
) {
    let extraction_rule = graph.intern_with_map(intern, ext_rule);
    let resolution_rule = graph.intern_with_map(intern, res_rule);
    let reason_id = graph.intern_with_map(intern, reason);
    let l = line.max(1);
    graph.edges.push(SemanticEdge {
        source,
        target,
        relation,
        evidence,
        resolution,
        provenance: Provenance {
            location: SourceLocation {
                file_id,
                line: l,
                end_line: l,
            },
            extraction_rule,
            resolution_rule,
            scope,
            reason: reason_id,
            schema_version: SEM_SCHEMA_VER,
            alternative_targets: Vec::new(),
        },
    });
}

fn stem_of(path: &str) -> &str {
    let base = path.rsplit('/').next().unwrap_or(path);
    base.rsplit_once('.').map(|(s, _)| s).unwrap_or(base)
}

fn top_pkg(path: &str) -> &str {
    path.split_once('/').map(|(p, _)| p).unwrap_or("")
}

pub(crate) fn resolve_generic_semantics(
    graph: &mut SemanticGraph,
    intern: &mut FxHashMap<String, StringId>,
    inputs: &[GenericFileResolutionInput<'_>],
) {
    if inputs.is_empty() {
        return;
    }

    // Build global lookup indices over symbols belonging to generic-language files.
    let generic_files: HashSet<FileId> = inputs.iter().map(|i| i.file_id).collect();
    let mut mod_by_file: FxHashMap<FileId, SymbolId> = FxHashMap::default();
    let mut files_by_stem: FxHashMap<String, Vec<FileId>> = FxHashMap::default();
    let mut syms_by_name: FxHashMap<String, Vec<SymbolId>> = FxHashMap::default();
    let mut types_by_name: FxHashMap<String, Vec<SymbolId>> = FxHashMap::default();
    let mut methods_by_owner: FxHashMap<SymbolId, Vec<(String, SymbolId)>> = FxHashMap::default();
    let mut syms_by_file_name: FxHashMap<(FileId, String), Vec<SymbolId>> = FxHashMap::default();

    for inp in inputs {
        let stem = stem_of(inp.rel_path).to_string();
        files_by_stem.entry(stem).or_default().push(inp.file_id);
        if let Some(&mod_id) = inp.local_to_global.first() {
            mod_by_file.insert(inp.file_id, mod_id);
        }
    }

    for idx in 0..graph.table.symbols.len() {
        let sym = graph.table.symbols[idx];
        if !generic_files.contains(&sym.file_id) {
            continue;
        }
        let sid = SymbolId(idx as u32);
        let name = graph.table.str(sym.name).to_string();

        // 1. Syntactic DEFINES / OWNS
        if let Some(owner_id) = sym.owner {
            if let Some(owner_kind) = graph.table.symbol(owner_id).map(|o| o.kind) {
                let (rel, ext_r, reason) = match owner_kind {
                    SemanticSymbolKind::Module => (
                        EdgeKind::Defines,
                        "generic.scope.defines",
                        "module_defines_symbol",
                    ),
                    SemanticSymbolKind::Struct
                    | SemanticSymbolKind::Enum
                    | SemanticSymbolKind::Trait => (
                        EdgeKind::Owns,
                        "generic.scope.owns",
                        "owner_contains_member",
                    ),
                    _ => {
                        syms_by_name.entry(name.clone()).or_default().push(sid);
                        syms_by_file_name
                            .entry((sym.file_id, name))
                            .or_default()
                            .push(sid);
                        continue;
                    }
                };
                push_edge(
                    graph,
                    intern,
                    owner_id,
                    sid,
                    rel,
                    EvidenceKind::Exact,
                    ResolutionKind::SyntacticFact,
                    sym.file_id,
                    sym.declaration_start,
                    AnalysisScope::File,
                    ext_r,
                    "syntactic.lexical_owner",
                    reason,
                );
                if matches!(
                    sym.kind,
                    SemanticSymbolKind::ImplMethod | SemanticSymbolKind::Function
                ) && matches!(
                    owner_kind,
                    SemanticSymbolKind::Struct | SemanticSymbolKind::Trait
                ) {
                    methods_by_owner
                        .entry(owner_id)
                        .or_default()
                        .push((name.clone(), sid));
                }
            }
        }

        if sym.kind != SemanticSymbolKind::Module {
            syms_by_name.entry(name.clone()).or_default().push(sid);
            syms_by_file_name
                .entry((sym.file_id, name.clone()))
                .or_default()
                .push(sid);
        }
        if matches!(
            sym.kind,
            SemanticSymbolKind::Struct | SemanticSymbolKind::Trait
        ) {
            types_by_name.entry(name).or_default().push(sid);
        }
    }

    // 2. Resolve imports -> imported_files_by_file & imported_syms_by_file
    let mut imported_files_map: FxHashMap<FileId, HashSet<FileId>> = FxHashMap::default();
    let mut imported_names_map: FxHashMap<FileId, FxHashMap<String, SymbolId>> =
        FxHashMap::default();

    for inp in inputs {
        let Some(&src_mod) = mod_by_file.get(&inp.file_id) else {
            continue;
        };
        let src_pkg = top_pkg(inp.rel_path);
        for imp in inp.imports {
            let spec_norm = imp
                .module_spec
                .trim_start_matches('.')
                .trim_start_matches('/');
            let spec_stem = spec_norm.rsplit('/').next().unwrap_or(spec_norm);
            let mut matched_files: Vec<FileId> = Vec::new();
            if let Some(cands) = files_by_stem.get(spec_stem) {
                if cands.len() == 1 {
                    matched_files.push(cands[0]);
                } else {
                    for &fid in cands {
                        let fpath = graph.table.file_path(fid);
                        if !spec_norm.is_empty() && fpath.contains(spec_norm)
                            || (!src_pkg.is_empty() && top_pkg(fpath) == src_pkg)
                        {
                            matched_files.push(fid);
                        }
                    }
                }
            }
            for &tfid in &matched_files {
                if tfid == inp.file_id {
                    continue;
                }
                imported_files_map
                    .entry(inp.file_id)
                    .or_default()
                    .insert(tfid);
                if let Some(&tmod) = mod_by_file.get(&tfid) {
                    push_edge(
                        graph,
                        intern,
                        src_mod,
                        tmod,
                        EdgeKind::Imports,
                        EvidenceKind::Scoped,
                        ResolutionKind::ScopedImport,
                        inp.file_id,
                        imp.line,
                        AnalysisScope::Module,
                        "generic.import",
                        "import.module_stem",
                        "module_imports_file",
                    );
                }
                for name in &imp.imported_names {
                    if let Some(sids) = syms_by_file_name.get(&(tfid, name.clone())) {
                        if sids.len() == 1 {
                            imported_names_map
                                .entry(inp.file_id)
                                .or_default()
                                .insert(name.clone(), sids[0]);
                        }
                    }
                }
            }
            if matched_files.is_empty() {
                for name in &imp.imported_names {
                    if let Some(cands) = syms_by_name.get(name) {
                        if cands.len() == 1 {
                            imported_names_map
                                .entry(inp.file_id)
                                .or_default()
                                .insert(name.clone(), cands[0]);
                            let tfid = graph.table.symbols[cands[0].0 as usize].file_id;
                            if tfid != inp.file_id {
                                imported_files_map
                                    .entry(inp.file_id)
                                    .or_default()
                                    .insert(tfid);
                            }
                        }
                    }
                }
            }
        }
    }

    // 3. Resolve inheritance / interface implementation
    let mut subtypes_by_parent: FxHashMap<SymbolId, Vec<SymbolId>> = FxHashMap::default();
    let mut parents_by_child: FxHashMap<SymbolId, Vec<SymbolId>> = FxHashMap::default();

    for inp in inputs {
        let imp_files = imported_files_map.get(&inp.file_id);
        for inh in inp.inherits {
            let Some(&child_id) = inp.local_to_global.get(inh.child_local) else {
                continue;
            };
            let target = resolve_type_target(
                graph,
                inp.file_id,
                inp.rel_path,
                &inh.parent_name,
                &types_by_name,
                imp_files,
            );
            if let Some((parent_id, ev)) = target {
                subtypes_by_parent
                    .entry(parent_id)
                    .or_default()
                    .push(child_id);
                parents_by_child
                    .entry(child_id)
                    .or_default()
                    .push(parent_id);
                let _ = inh.is_interface;
                push_edge(
                    graph,
                    intern,
                    child_id,
                    parent_id,
                    EdgeKind::Implements,
                    ev,
                    ResolutionKind::DirectStatic,
                    inp.file_id,
                    inh.line,
                    AnalysisScope::Module,
                    "generic.inherit",
                    "inherit.name_scope",
                    "type_implements_or_extends",
                );
            }
        }
    }

    // 4. Build type bindings map: (owner_sym, var_name) -> SymbolId of type
    let mut var_types: FxHashMap<(SymbolId, String), SymbolId> = FxHashMap::default();
    for inp in inputs {
        let imp_files = imported_files_map.get(&inp.file_id);
        for tb in inp.type_bindings {
            let Some(&owner_id) = inp.local_to_global.get(tb.owner_local) else {
                continue;
            };
            if let Some((tid, _)) = resolve_type_target(
                graph,
                inp.file_id,
                inp.rel_path,
                &tb.type_name,
                &types_by_name,
                imp_files,
            ) {
                var_types.insert((owner_id, tb.var_name.clone()), tid);
            }
        }
    }

    // 5. Resolve calls, method calls, callbacks, and interface dispatch
    for inp in inputs {
        let imp_files = imported_files_map.get(&inp.file_id);
        let imp_names = imported_names_map.get(&inp.file_id);
        let src_pkg = top_pkg(inp.rel_path);
        for call in inp.calls {
            let Some(&caller_id) = inp.local_to_global.get(call.enclosing_local) else {
                continue;
            };
            let caller_owner = graph.table.symbols[caller_id.0 as usize].owner;

            if call.is_callback_ref {
                if let Some((tid, ev)) = resolve_free_sym(
                    graph,
                    inp.file_id,
                    src_pkg,
                    &call.callee,
                    &syms_by_file_name,
                    &syms_by_name,
                    imp_files,
                    imp_names,
                ) {
                    let tsym = graph.table.symbols[tid.0 as usize];
                    if matches!(
                        tsym.kind,
                        SemanticSymbolKind::Function | SemanticSymbolKind::ImplMethod
                    ) && tid != caller_id
                    {
                        push_edge(
                            graph,
                            intern,
                            caller_id,
                            tid,
                            EdgeKind::Callback,
                            ev,
                            ResolutionKind::CallbackDispatch,
                            inp.file_id,
                            call.line,
                            AnalysisScope::Module,
                            "generic.callback_ref",
                            "callback.unique_ref",
                            "function_passed_as_callback",
                        );
                    }
                }
                continue;
            }

            if let Some(ref recv) = call.receiver {
                let recv_type = if recv == "self" {
                    caller_owner
                } else {
                    var_types
                        .get(&(caller_id, recv.clone()))
                        .copied()
                        .or_else(|| {
                            caller_owner.and_then(|ow| var_types.get(&(ow, recv.clone())).copied())
                        })
                        .or_else(|| {
                            resolve_type_target(
                                graph,
                                inp.file_id,
                                inp.rel_path,
                                recv,
                                &types_by_name,
                                imp_files,
                            )
                            .map(|(t, _)| t)
                        })
                };
                if let Some(ty_id) = recv_type {
                    if let Some(mid) = find_method_on_hierarchy(
                        ty_id,
                        &call.callee,
                        &methods_by_owner,
                        &parents_by_child,
                    ) {
                        let ty_kind = graph.table.symbols[ty_id.0 as usize].kind;
                        if ty_kind == SemanticSymbolKind::Trait {
                            if let Some(subs) = subtypes_by_parent.get(&ty_id) {
                                let mut targets = Vec::new();
                                for &sub_id in subs {
                                    if let Some(sub_m) = find_method_on_hierarchy(
                                        sub_id,
                                        &call.callee,
                                        &methods_by_owner,
                                        &parents_by_child,
                                    ) {
                                        targets.push(sub_m);
                                    }
                                }
                                if !targets.is_empty() {
                                    let (ev, rel) = if targets.len() == 1 {
                                        (EvidenceKind::Scoped, EdgeKind::MethodCall)
                                    } else {
                                        (EvidenceKind::Ambiguous, EdgeKind::PossibleTarget)
                                    };
                                    for t in targets {
                                        push_edge(
                                            graph,
                                            intern,
                                            caller_id,
                                            t,
                                            rel,
                                            ev,
                                            ResolutionKind::TraitDispatch,
                                            inp.file_id,
                                            call.line,
                                            AnalysisScope::Module,
                                            "generic.method_call",
                                            "dispatch.interface_impl",
                                            "interface_dispatch_target",
                                        );
                                    }
                                    continue;
                                }
                            }
                        }
                        push_edge(
                            graph,
                            intern,
                            caller_id,
                            mid,
                            EdgeKind::MethodCall,
                            EvidenceKind::Scoped,
                            ResolutionKind::DirectStatic,
                            inp.file_id,
                            call.line,
                            AnalysisScope::Module,
                            "generic.method_call",
                            "receiver.type_binding",
                            "resolved_receiver_method",
                        );
                        continue;
                    }
                }
            } else if let Some((tid, ev)) = resolve_free_sym(
                graph,
                inp.file_id,
                src_pkg,
                &call.callee,
                &syms_by_file_name,
                &syms_by_name,
                imp_files,
                imp_names,
            ) {
                if tid != caller_id {
                    push_edge(
                        graph,
                        intern,
                        caller_id,
                        tid,
                        EdgeKind::Call,
                        ev,
                        ResolutionKind::ScopedImport,
                        inp.file_id,
                        call.line,
                        AnalysisScope::Module,
                        "generic.call",
                        "call.scoped_name",
                        "resolved_direct_call",
                    );
                }
                continue;
            }

            // Record unresolved cross-target only when receiver exists or name is known nowhere
            if call.receiver.is_some() {
                let raw_t = graph.intern_with_map(
                    intern,
                    &format!("{}.{}", call.receiver.as_deref().unwrap_or(""), call.callee),
                );
                let ext_r = graph.intern_with_map(intern, "generic.method_call");
                let res_r = graph.intern_with_map(intern, "unresolved.receiver_type");
                let reason = graph.intern_with_map(intern, "unknown_receiver_type");
                graph.unresolved.push(UnresolvedRef {
                    source: caller_id,
                    relation: EdgeKind::MethodCall,
                    raw_target: raw_t,
                    resolution: ResolutionKind::UnresolvedTarget,
                    provenance: Provenance {
                        location: SourceLocation {
                            file_id: inp.file_id,
                            line: call.line.max(1),
                            end_line: call.line.max(1),
                        },
                        extraction_rule: ext_r,
                        resolution_rule: res_r,
                        scope: AnalysisScope::File,
                        reason,
                        schema_version: SEM_SCHEMA_VER,
                        alternative_targets: Vec::new(),
                    },
                    candidate_targets: Vec::new(),
                });
            }
        }
    }
}

fn resolve_type_target(
    graph: &SemanticGraph,
    src_file: FileId,
    src_rel: &str,
    name: &str,
    types_by_name: &FxHashMap<String, Vec<SymbolId>>,
    imp_files: Option<&HashSet<FileId>>,
) -> Option<(SymbolId, EvidenceKind)> {
    let cands = types_by_name.get(name)?;
    if cands.len() == 1 {
        let tid = cands[0];
        let tfid = graph.table.symbols[tid.0 as usize].file_id;
        return Some((
            tid,
            if tfid == src_file {
                EvidenceKind::Exact
            } else {
                EvidenceKind::Scoped
            },
        ));
    }
    if let Some(&tid) = cands
        .iter()
        .find(|&&id| graph.table.symbols[id.0 as usize].file_id == src_file)
    {
        return Some((tid, EvidenceKind::Exact));
    }
    if let Some(imf) = imp_files {
        let hits: Vec<SymbolId> = cands
            .iter()
            .copied()
            .filter(|&id| imf.contains(&graph.table.symbols[id.0 as usize].file_id))
            .collect();
        if hits.len() == 1 {
            return Some((hits[0], EvidenceKind::Scoped));
        }
    }
    let pkg = top_pkg(src_rel);
    if !pkg.is_empty() {
        let hits: Vec<SymbolId> = cands
            .iter()
            .copied()
            .filter(|&id| {
                top_pkg(
                    graph
                        .table
                        .file_path(graph.table.symbols[id.0 as usize].file_id),
                ) == pkg
            })
            .collect();
        if hits.len() == 1 {
            return Some((hits[0], EvidenceKind::Scoped));
        }
    }
    None
}

#[allow(clippy::too_many_arguments)] // explicit resolution context; a struct would only add plumbing
fn resolve_free_sym(
    graph: &SemanticGraph,
    src_file: FileId,
    src_pkg: &str,
    name: &str,
    syms_by_file_name: &FxHashMap<(FileId, String), Vec<SymbolId>>,
    syms_by_name: &FxHashMap<String, Vec<SymbolId>>,
    imp_files: Option<&HashSet<FileId>>,
    imp_names: Option<&FxHashMap<String, SymbolId>>,
) -> Option<(SymbolId, EvidenceKind)> {
    if let Some(local) = syms_by_file_name.get(&(src_file, name.to_string())) {
        if local.len() == 1 {
            return Some((local[0], EvidenceKind::Exact));
        }
    }
    if let Some(imn) = imp_names {
        if let Some(&sid) = imn.get(name) {
            return Some((sid, EvidenceKind::Scoped));
        }
    }
    let cands = syms_by_name.get(name)?;
    if let Some(imf) = imp_files {
        let hits: Vec<SymbolId> = cands
            .iter()
            .copied()
            .filter(|&id| imf.contains(&graph.table.symbols[id.0 as usize].file_id))
            .collect();
        if hits.len() == 1 {
            return Some((hits[0], EvidenceKind::Scoped));
        }
    }
    if cands.len() == 1 {
        return Some((cands[0], EvidenceKind::Scoped));
    }
    if !src_pkg.is_empty() {
        let hits: Vec<SymbolId> = cands
            .iter()
            .copied()
            .filter(|&id| {
                top_pkg(
                    graph
                        .table
                        .file_path(graph.table.symbols[id.0 as usize].file_id),
                ) == src_pkg
            })
            .collect();
        if hits.len() == 1 {
            return Some((hits[0], EvidenceKind::Scoped));
        }
    }
    None
}

fn find_method_on_hierarchy(
    ty_id: SymbolId,
    method: &str,
    methods_by_owner: &FxHashMap<SymbolId, Vec<(String, SymbolId)>>,
    parents_by_child: &FxHashMap<SymbolId, Vec<SymbolId>>,
) -> Option<SymbolId> {
    let mut stack = vec![ty_id];
    let mut seen = HashSet::new();
    while let Some(cur) = stack.pop() {
        if !seen.insert(cur) {
            continue;
        }
        if let Some(ms) = methods_by_owner.get(&cur) {
            if let Some((_, mid)) = ms.iter().find(|(n, _)| n == method) {
                return Some(*mid);
            }
        }
        if let Some(parents) = parents_by_child.get(&cur) {
            stack.extend(parents.iter().copied());
        }
    }
    None
}
