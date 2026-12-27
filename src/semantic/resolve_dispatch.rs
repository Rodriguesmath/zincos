use super::edges::{AnalysisScope, EdgeKind, EvidenceKind, ResolutionKind, SemanticGraph};
use super::extract_rust::{RawCallKind, RawCallSite};
use super::identity::{SemanticSymbolKind, StringId, SymbolId, SYM_FLAG_HAS_DEFAULT_BODY};
use super::resolve_rust::{
    is_trait_kind, is_type_kind, make_edge, make_unresolved, FileResolutionInput, ResolveOutcome,
    SymbolIndex,
};
use crate::graph::FxHashMap;

struct DispatchIndex {
    inherent_methods: FxHashMap<(SymbolId, String), Vec<SymbolId>>,
    trait_impl_methods: FxHashMap<(SymbolId, String), Vec<SymbolId>>,
    trait_decls: FxHashMap<(SymbolId, String), Vec<SymbolId>>,
    type_implements: FxHashMap<SymbolId, Vec<(SymbolId, EvidenceKind)>>,
    trait_implementors: FxHashMap<SymbolId, Vec<(SymbolId, EvidenceKind)>>,
    method_implements_decl: FxHashMap<SymbolId, Vec<SymbolId>>,
}

impl DispatchIndex {
    fn build(graph: &SemanticGraph) -> Self {
        let mut inherent_methods: FxHashMap<(SymbolId, String), Vec<SymbolId>> =
            FxHashMap::default();
        let mut trait_impl_methods: FxHashMap<(SymbolId, String), Vec<SymbolId>> =
            FxHashMap::default();
        let mut trait_decls: FxHashMap<(SymbolId, String), Vec<SymbolId>> = FxHashMap::default();
        let mut type_implements: FxHashMap<SymbolId, Vec<(SymbolId, EvidenceKind)>> =
            FxHashMap::default();
        let mut trait_implementors: FxHashMap<SymbolId, Vec<(SymbolId, EvidenceKind)>> =
            FxHashMap::default();
        let mut method_implements_decl: FxHashMap<SymbolId, Vec<SymbolId>> = FxHashMap::default();

        for edge in &graph.edges {
            let src_sym = &graph.table.symbols[edge.source.0 as usize];
            let tgt_sym = &graph.table.symbols[edge.target.0 as usize];
            match edge.relation {
                EdgeKind::Owns => {
                    if is_type_kind(src_sym.kind) {
                        let mname = graph.table.str(tgt_sym.name).to_string();
                        if tgt_sym.kind == SemanticSymbolKind::ImplMethod {
                            inherent_methods
                                .entry((edge.source, mname))
                                .or_default()
                                .push(edge.target);
                        } else if tgt_sym.kind == SemanticSymbolKind::TraitImplMethod {
                            trait_impl_methods
                                .entry((edge.source, mname))
                                .or_default()
                                .push(edge.target);
                        }
                    } else if src_sym.kind == SemanticSymbolKind::Trait
                        && tgt_sym.kind == SemanticSymbolKind::TraitMethod
                    {
                        let mname = graph.table.str(tgt_sym.name).to_string();
                        trait_decls
                            .entry((edge.source, mname))
                            .or_default()
                            .push(edge.target);
                    }
                }
                EdgeKind::Implements => {
                    // Only concrete types linked via `Type --IMPLEMENTS--> Trait` enter
                    // `trait_implementors`; blanket `impl<T>` without concrete `Type` are
                    // never emitted as `Type --IMPLEMENTS--> Trait` edges.
                    if is_type_kind(src_sym.kind) && tgt_sym.kind == SemanticSymbolKind::Trait {
                        type_implements
                            .entry(edge.source)
                            .or_default()
                            .push((edge.target, edge.evidence));
                        trait_implementors
                            .entry(edge.target)
                            .or_default()
                            .push((edge.source, edge.evidence));
                    } else if src_sym.kind == SemanticSymbolKind::TraitImplMethod
                        && tgt_sym.kind == SemanticSymbolKind::TraitMethod
                    {
                        method_implements_decl
                            .entry(edge.source)
                            .or_default()
                            .push(edge.target);
                    }
                }
                _ => {}
            }
        }

        for v in inherent_methods.values_mut() {
            v.sort();
            v.dedup();
        }
        for v in trait_impl_methods.values_mut() {
            v.sort();
            v.dedup();
        }
        for v in trait_decls.values_mut() {
            v.sort();
            v.dedup();
        }
        for v in method_implements_decl.values_mut() {
            v.sort();
            v.dedup();
        }
        for v in type_implements.values_mut() {
            v.sort_by_key(|&(tid, ev)| (tid, ev));
            v.dedup_by_key(|item| item.0);
        }
        for v in trait_implementors.values_mut() {
            v.sort_by_key(|&(tid, ev)| (tid, ev));
            v.dedup_by_key(|item| item.0);
        }

        Self {
            inherent_methods,
            trait_impl_methods,
            trait_decls,
            type_implements,
            trait_implementors,
            method_implements_decl,
        }
    }

    /// Resolve a specific `(type_sym, trait_sym, method_name)` to either an overriding
    /// `TraitImplMethod` (`is_default = false`) or the default `TraitMethod` (`is_default = true`).
    fn find_type_trait_method(
        &self,
        graph: &SemanticGraph,
        type_sym: SymbolId,
        trait_sym: SymbolId,
        method_name: &str,
    ) -> Option<(SymbolId, bool)> {
        let decls = self
            .trait_decls
            .get(&(trait_sym, method_name.to_string()))?;
        if decls.len() != 1 {
            return None;
        }
        let decl_sym = decls[0];

        if let Some(overrides) = self
            .trait_impl_methods
            .get(&(type_sym, method_name.to_string()))
        {
            let matching: Vec<SymbolId> = overrides
                .iter()
                .copied()
                .filter(|mid| {
                    self.method_implements_decl
                        .get(mid)
                        .is_some_and(|ds| ds.contains(&decl_sym))
                })
                .collect();
            if matching.len() == 1 {
                return Some((matching[0], false));
            }
            if matching.len() > 1 {
                return None;
            }
        }

        let flags = graph.table.symbols[decl_sym.0 as usize].flags;
        if flags & SYM_FLAG_HAS_DEFAULT_BODY != 0 {
            Some((decl_sym, true))
        } else {
            None
        }
    }

    fn collect_trait_dispatch_targets(
        &self,
        graph: &SemanticGraph,
        trait_sym: SymbolId,
        method_name: &str,
    ) -> (Option<SymbolId>, Vec<SymbolId>) {
        let decl_opt = self
            .trait_decls
            .get(&(trait_sym, method_name.to_string()))
            .and_then(|v| (v.len() == 1).then(|| v[0]));

        let mut targets = Vec::new();
        if let Some(impls) = self.trait_implementors.get(&trait_sym) {
            for &(type_sym, _ev) in impls {
                if let Some((sym, _is_default)) =
                    self.find_type_trait_method(graph, type_sym, trait_sym, method_name)
                {
                    targets.push(sym);
                }
            }
        }
        targets.sort();
        targets.dedup();
        (decl_opt, targets)
    }
}

fn format_raw_call_target(cs: &RawCallSite) -> String {
    match cs.kind {
        RawCallKind::MethodCall => format!("{}.{}", cs.receiver_expr, cs.method_name),
        RawCallKind::UfcsType | RawCallKind::UfcsTrait => {
            format!("{}::{}", cs.receiver_expr, cs.method_name)
        }
    }
}

pub fn resolve_calls_and_dispatch(
    graph: &mut SemanticGraph,
    intern: &mut FxHashMap<String, StringId>,
    inputs: &[FileResolutionInput<'_>],
) {
    let sym_idx = SymbolIndex::build(graph, inputs);
    let disp_idx = DispatchIndex::build(graph);
    let mut new_edges = Vec::new();
    let mut new_unresolved = Vec::new();

    for inp in inputs {
        for cs in inp.call_sites {
            let Some(&caller_sym) = inp.local_to_global.get(cs.caller_sym_local) else {
                continue;
            };
            let raw_target = format_raw_call_target(cs);

            // D5 (trait object) & D6 (generic bound): NEVER emit Exact Call/MethodCall!
            if cs.receiver_is_dyn || cs.receiver_is_generic {
                let Some(trait_path) = cs.trait_path.as_deref() else {
                    new_unresolved.push(make_unresolved(
                        graph,
                        intern,
                        caller_sym,
                        EdgeKind::MethodCall,
                        &raw_target,
                        inp.file_id,
                        cs.line,
                        "rust.call.dispatch",
                        "rust.scope.unresolved",
                        "unknown_receiver_type",
                        Vec::new(),
                    ));
                    continue;
                };
                let ext_rule = if cs.receiver_is_dyn {
                    "rust.call.dyn_dispatch"
                } else {
                    "rust.call.generic_dispatch"
                };
                let reason = if cs.receiver_is_dyn {
                    "trait_dispatch"
                } else {
                    "generic_bound_dispatch"
                };
                match sym_idx.resolve_path(&cs.module_path, trait_path, false, false, is_trait_kind)
                {
                    ResolveOutcome::Resolved {
                        target: trait_sym,
                        evidence: trait_ev,
                        resolution: trait_res,
                        scope: trait_scope,
                        rule: trait_rule,
                    } => {
                        let (decl_opt, targets) = disp_idx.collect_trait_dispatch_targets(
                            graph,
                            trait_sym,
                            &cs.method_name,
                        );
                        if decl_opt.is_none() && targets.is_empty() {
                            new_unresolved.push(make_unresolved(
                                graph,
                                intern,
                                caller_sym,
                                EdgeKind::MethodCall,
                                &raw_target,
                                inp.file_id,
                                cs.line,
                                ext_rule,
                                "rust.scope.unresolved",
                                "unresolved_or_external_target",
                                Vec::new(),
                            ));
                            continue;
                        }
                        if let Some(decl_sym) = decl_opt {
                            new_edges.push(make_edge(
                                graph,
                                intern,
                                caller_sym,
                                decl_sym,
                                EdgeKind::Reference,
                                trait_ev,
                                trait_res,
                                inp.file_id,
                                cs.line,
                                ext_rule,
                                trait_rule,
                                trait_scope,
                                reason,
                            ));
                        }
                        for &target_sym in &targets {
                            let mut edge = make_edge(
                                graph,
                                intern,
                                caller_sym,
                                target_sym,
                                EdgeKind::PossibleTarget,
                                EvidenceKind::Ambiguous,
                                ResolutionKind::TraitDispatch,
                                inp.file_id,
                                cs.line,
                                ext_rule,
                                "rust.dispatch.trait_implementors",
                                AnalysisScope::Repository,
                                reason,
                            );
                            edge.provenance.alternative_targets = targets.clone();
                            new_edges.push(edge);
                        }
                    }
                    ResolveOutcome::Unresolved {
                        rule, candidates, ..
                    } => {
                        new_unresolved.push(make_unresolved(
                            graph,
                            intern,
                            caller_sym,
                            EdgeKind::MethodCall,
                            &raw_target,
                            inp.file_id,
                            cs.line,
                            ext_rule,
                            rule,
                            "unresolved_or_external_target",
                            candidates,
                        ));
                    }
                }
                continue;
            }

            // D4: Explicit UFCS `<Type as Trait>::method`
            if cs.kind == RawCallKind::UfcsTrait {
                let (Some(type_path), Some(trait_path)) =
                    (cs.receiver_type_path.as_deref(), cs.trait_path.as_deref())
                else {
                    new_unresolved.push(make_unresolved(
                        graph,
                        intern,
                        caller_sym,
                        EdgeKind::MethodCall,
                        &raw_target,
                        inp.file_id,
                        cs.line,
                        "rust.call.ufcs_trait",
                        "rust.scope.unresolved",
                        "unresolved_or_external_target",
                        Vec::new(),
                    ));
                    continue;
                };
                let type_res =
                    sym_idx.resolve_path(&cs.module_path, type_path, false, false, is_type_kind);
                let trait_res =
                    sym_idx.resolve_path(&cs.module_path, trait_path, false, false, is_trait_kind);
                match (type_res, trait_res) {
                    (
                        ResolveOutcome::Resolved {
                            target: type_sym,
                            evidence: type_ev,
                            scope: type_scope,
                            rule: type_rule,
                            ..
                        },
                        ResolveOutcome::Resolved {
                            target: trait_sym,
                            evidence: trait_ev,
                            scope: trait_scope,
                            rule: trait_rule,
                            ..
                        },
                    ) => {
                        let impl_ev_opt = disp_idx.type_implements.get(&type_sym).and_then(|ts| {
                            ts.iter().find(|&&(t, _)| t == trait_sym).map(|&(_, e)| e)
                        });
                        if let (Some(impl_ev), Some((target_sym, is_default))) = (
                            impl_ev_opt,
                            disp_idx.find_type_trait_method(
                                graph,
                                type_sym,
                                trait_sym,
                                &cs.method_name,
                            ),
                        ) {
                            let evidence = if type_ev == EvidenceKind::Exact
                                && trait_ev == EvidenceKind::Exact
                                && impl_ev == EvidenceKind::Exact
                            {
                                EvidenceKind::Exact
                            } else {
                                EvidenceKind::Scoped
                            };
                            let resolution = ResolutionKind::DirectStatic;
                            let res_rule = if type_ev != EvidenceKind::Exact {
                                type_rule
                            } else {
                                trait_rule
                            };
                            let scope = if type_scope == AnalysisScope::Repository
                                || trait_scope == AnalysisScope::Repository
                            {
                                AnalysisScope::Repository
                            } else {
                                AnalysisScope::Module
                            };
                            let reason = if is_default {
                                "default_trait_method_fallback"
                            } else {
                                "ufcs_trait_method"
                            };
                            new_edges.push(make_edge(
                                graph,
                                intern,
                                caller_sym,
                                target_sym,
                                EdgeKind::MethodCall,
                                evidence,
                                resolution,
                                inp.file_id,
                                cs.line,
                                "rust.call.ufcs_trait",
                                res_rule,
                                scope,
                                reason,
                            ));
                        } else {
                            new_unresolved.push(make_unresolved(
                                graph,
                                intern,
                                caller_sym,
                                EdgeKind::MethodCall,
                                &raw_target,
                                inp.file_id,
                                cs.line,
                                "rust.call.ufcs_trait",
                                "rust.scope.unresolved",
                                "unresolved_or_external_target",
                                Vec::new(),
                            ));
                        }
                    }
                    (t_out, tr_out) => {
                        let mut cands = Vec::new();
                        if let ResolveOutcome::Unresolved { candidates, .. } = t_out {
                            cands.extend(candidates);
                        }
                        if let ResolveOutcome::Unresolved { candidates, .. } = tr_out {
                            cands.extend(candidates);
                        }
                        new_unresolved.push(make_unresolved(
                            graph,
                            intern,
                            caller_sym,
                            EdgeKind::MethodCall,
                            &raw_target,
                            inp.file_id,
                            cs.line,
                            "rust.call.ufcs_trait",
                            "rust.scope.unresolved",
                            "unresolved_or_external_target",
                            cands,
                        ));
                    }
                }
                continue;
            }

            // D1 / D2 / D3 / D7: Concrete receiver (`MethodCall` or `UfcsType`)
            let Some(type_path) = cs.receiver_type_path.as_deref() else {
                new_unresolved.push(make_unresolved(
                    graph,
                    intern,
                    caller_sym,
                    EdgeKind::MethodCall,
                    &raw_target,
                    inp.file_id,
                    cs.line,
                    "rust.call.method",
                    "rust.scope.unresolved",
                    "unknown_receiver_type",
                    Vec::new(),
                ));
                continue;
            };
            let ext_rule = match cs.kind {
                RawCallKind::UfcsType => "rust.call.ufcs_type",
                _ => "rust.call.method",
            };
            match sym_idx.resolve_path(&cs.module_path, type_path, false, false, is_type_kind) {
                ResolveOutcome::Resolved {
                    target: type_sym,
                    evidence: type_ev,
                    scope: type_scope,
                    rule: type_rule,
                    ..
                } => {
                    let mut cands: Vec<(SymbolId, EvidenceKind, &'static str)> = Vec::new();
                    if let Some(inherent) = disp_idx
                        .inherent_methods
                        .get(&(type_sym, cs.method_name.clone()))
                    {
                        for &msym in inherent {
                            cands.push((msym, type_ev, "direct_concrete_method"));
                        }
                    }
                    if let Some(impls) = disp_idx.type_implements.get(&type_sym) {
                        for &(trait_sym, impl_ev) in impls {
                            if let Some((msym, is_default)) = disp_idx.find_type_trait_method(
                                graph,
                                type_sym,
                                trait_sym,
                                &cs.method_name,
                            ) {
                                let ev = if type_ev == EvidenceKind::Exact
                                    && impl_ev == EvidenceKind::Exact
                                {
                                    EvidenceKind::Exact
                                } else {
                                    EvidenceKind::Scoped
                                };
                                let reason = if is_default {
                                    "default_trait_method_fallback"
                                } else {
                                    "trait_impl_concrete_method"
                                };
                                cands.push((msym, ev, reason));
                            }
                        }
                    }
                    cands.sort_by_key(|&(sid, ev, _)| (sid, ev));
                    cands.dedup_by_key(|item| item.0);

                    match cands.len() {
                        1 => {
                            let (target_sym, ev, reason) = cands[0];
                            let resolution = ResolutionKind::DirectStatic;
                            new_edges.push(make_edge(
                                graph,
                                intern,
                                caller_sym,
                                target_sym,
                                EdgeKind::MethodCall,
                                ev,
                                resolution,
                                inp.file_id,
                                cs.line,
                                ext_rule,
                                type_rule,
                                type_scope,
                                reason,
                            ));
                        }
                        0 => {
                            new_unresolved.push(make_unresolved(
                                graph,
                                intern,
                                caller_sym,
                                EdgeKind::MethodCall,
                                &raw_target,
                                inp.file_id,
                                cs.line,
                                ext_rule,
                                "rust.scope.unresolved",
                                "unresolved_or_external_target",
                                Vec::new(),
                            ));
                        }
                        _ => {
                            let cand_ids: Vec<SymbolId> =
                                cands.iter().map(|&(sid, _, _)| sid).collect();
                            new_unresolved.push(make_unresolved(
                                graph,
                                intern,
                                caller_sym,
                                EdgeKind::MethodCall,
                                &raw_target,
                                inp.file_id,
                                cs.line,
                                ext_rule,
                                "rust.scope.ambiguous",
                                "ambiguous_method_on_type",
                                cand_ids,
                            ));
                        }
                    }
                }
                ResolveOutcome::Unresolved {
                    rule, candidates, ..
                } => {
                    new_unresolved.push(make_unresolved(
                        graph,
                        intern,
                        caller_sym,
                        EdgeKind::MethodCall,
                        &raw_target,
                        inp.file_id,
                        cs.line,
                        ext_rule,
                        rule,
                        "unresolved_or_external_target",
                        candidates,
                    ));
                }
            }
        }
    }

    graph.edges.extend(new_edges);
    graph.unresolved.extend(new_unresolved);
}
