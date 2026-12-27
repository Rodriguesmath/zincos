use super::codec::SEM_SCHEMA_VER;
use super::edges::{
    AnalysisScope, EdgeKind, EvidenceKind, Provenance, ResolutionKind, SemanticEdge, SemanticGraph,
    SourceLocation, UnresolvedRef,
};
use super::extract_c::{
    signatures_compatible, CCallbackAssign, CCallbackRegCall, CFieldMeta, CFnPtrTypedefMeta,
    CFnSignature, CFunctionMeta, CGlobalFnPtrMeta, CIncludeMeta, CIndirectCall,
};
use super::identity::{FileId, SemanticSymbolKind, StringId, SymbolId};
use crate::graph::FxHashMap;
use std::collections::{HashSet, VecDeque};

pub struct CFileResolutionInput<'a> {
    pub file_id: FileId,
    pub rel_path: &'a str,
    pub local_to_global: &'a [SymbolId],
    pub includes: &'a [CIncludeMeta],
    pub fn_ptr_typedefs: &'a [CFnPtrTypedefMeta],
    pub fields: &'a [CFieldMeta],
    pub global_fn_ptrs: &'a [CGlobalFnPtrMeta],
    pub functions: &'a [CFunctionMeta],
    pub callback_assigns: &'a [CCallbackAssign],
    pub callback_regs: &'a [CCallbackRegCall],
    pub indirect_calls: &'a [CIndirectCall],
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedCField {
    pub file_id: FileId,
    pub field_sym: SymbolId,
    pub owner_sym: SymbolId,
    pub field_name: String,
    pub type_text: String,
    pub is_fn_ptr: bool,
    pub fn_sig: Option<CFnSignature>,
    pub unresolved_type: Option<String>,
    pub line: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedCFnPtrTypedef {
    pub file_id: FileId,
    pub sym: SymbolId,
    pub name: String,
    pub sig: CFnSignature,
    pub line: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedCGlobalFnPtr {
    pub file_id: FileId,
    pub sym: SymbolId,
    pub name: String,
    pub type_text: String,
    pub sig: Option<CFnSignature>,
    pub line: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedCFunction {
    pub file_id: FileId,
    pub sym: SymbolId,
    pub name: String,
    pub sig: CFnSignature,
    pub is_decl_only: bool,
    pub line: u32,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ResolvedCData {
    pub fields: Vec<ResolvedCField>,
    pub fn_ptr_typedefs: Vec<ResolvedCFnPtrTypedef>,
    pub global_fn_ptrs: Vec<ResolvedCGlobalFnPtr>,
    pub functions: Vec<ResolvedCFunction>,
}

fn normalize_rel_path(path: &str) -> String {
    let norm = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in norm.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            parts.pop();
        } else {
            parts.push(seg);
        }
    }
    parts.join("/")
}

fn resolve_local_include(
    including_rel: &str,
    raw_path: &str,
    all_c_files: &[(String, FileId)],
) -> Option<FileId> {
    let norm_raw = normalize_rel_path(raw_path);
    if norm_raw.is_empty() {
        return None;
    }

    // 1. Relative to including file's directory
    if let Some(dir) = including_rel.rsplit_once('/').map(|(d, _)| d) {
        let joined = normalize_rel_path(&format!("{dir}/{norm_raw}"));
        if let Some((_, fid)) = all_c_files.iter().find(|(p, _)| *p == joined) {
            return Some(*fid);
        }
    }

    // 2. Exact repo-relative match
    if let Some((_, fid)) = all_c_files.iter().find(|(p, _)| *p == norm_raw) {
        return Some(*fid);
    }

    // 3. Unique suffix match (`/raw_path` or exact basename)
    let suffix = format!("/{norm_raw}");
    let mut matches: Vec<FileId> = all_c_files
        .iter()
        .filter(|(p, _)| p.ends_with(&suffix) || *p == norm_raw)
        .map(|(_, fid)| *fid)
        .collect();
    matches.sort();
    matches.dedup();
    if matches.len() == 1 {
        return Some(matches[0]);
    }

    None
}

fn collect_transitive_includes(
    start: FileId,
    direct: &FxHashMap<FileId, Vec<FileId>>,
) -> Vec<FileId> {
    let mut visited = HashSet::new();
    visited.insert(start);
    let mut queue = VecDeque::new();
    let mut out = Vec::new();
    if let Some(deps) = direct.get(&start) {
        for &d in deps {
            if visited.insert(d) {
                queue.push_back(d);
                out.push(d);
            }
        }
    }
    while let Some(cur) = queue.pop_front() {
        if let Some(deps) = direct.get(&cur) {
            for &d in deps {
                if visited.insert(d) {
                    queue.push_back(d);
                    out.push(d);
                }
            }
        }
    }
    out.sort();
    out
}

fn parse_canonical_fn_sig(canon: &str) -> Option<CFnSignature> {
    let marker = "(*)(";
    let idx = canon.find(marker)?;
    let ret_type = canon[..idx].trim().to_string();
    let rest = canon[idx + marker.len()..].strip_suffix(')')?;
    if ret_type.is_empty() {
        return None;
    }
    if rest.is_empty() {
        return Some(CFnSignature {
            ret_type,
            params: Vec::new(),
            is_variadic: false,
        });
    }
    let mut params = Vec::new();
    let mut is_variadic = false;
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, ch) in rest.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                let p = rest[start..i].trim();
                if p == "..." {
                    is_variadic = true;
                } else if !p.is_empty() {
                    params.push(p.to_string());
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let tail = rest[start..].trim();
    if tail == "..." {
        is_variadic = true;
    } else if !tail.is_empty() {
        params.push(tail.to_string());
    }
    Some(CFnSignature {
        ret_type,
        params,
        is_variadic,
    })
}

fn pick_scoped_unique<T: Copy>(
    items: &[(FileId, T)],
    file_id: FileId,
    transitive: &[FileId],
) -> Option<T> {
    let same_file: Vec<T> = items
        .iter()
        .filter(|(fid, _)| *fid == file_id)
        .map(|(_, v)| *v)
        .collect();
    if same_file.len() == 1 {
        return Some(same_file[0]);
    }
    let in_inc: Vec<T> = items
        .iter()
        .filter(|(fid, _)| transitive.contains(fid))
        .map(|(_, v)| *v)
        .collect();
    if in_inc.len() == 1 {
        return Some(in_inc[0]);
    }
    if items.len() == 1 {
        return Some(items[0].1);
    }
    None
}

fn resolve_unique_c_fn<'a>(
    resolved_fns: &'a [ResolvedCFunction],
    functions_by_name: &FxHashMap<String, Vec<usize>>,
    name: &str,
    caller_file_id: FileId,
) -> Result<&'a ResolvedCFunction, Vec<SymbolId>> {
    let Some(idxs) = functions_by_name.get(name) else {
        return Err(Vec::new());
    };
    let defs: Vec<usize> = idxs
        .iter()
        .copied()
        .filter(|&i| !resolved_fns[i].is_decl_only)
        .collect();
    let decls: Vec<usize> = idxs
        .iter()
        .copied()
        .filter(|&i| resolved_fns[i].is_decl_only)
        .collect();

    if defs.len() == 1 {
        return Ok(&resolved_fns[defs[0]]);
    }
    if defs.len() > 1 {
        let same: Vec<usize> = defs
            .iter()
            .copied()
            .filter(|&i| resolved_fns[i].file_id == caller_file_id)
            .collect();
        if same.len() == 1 {
            return Ok(&resolved_fns[same[0]]);
        }
        let mut cands: Vec<SymbolId> = defs.iter().map(|&i| resolved_fns[i].sym).collect();
        cands.sort();
        cands.dedup();
        return Err(cands);
    }
    if decls.len() == 1 {
        return Ok(&resolved_fns[decls[0]]);
    }
    if decls.len() > 1 {
        let same: Vec<usize> = decls
            .iter()
            .copied()
            .filter(|&i| resolved_fns[i].file_id == caller_file_id)
            .collect();
        if same.len() == 1 {
            return Ok(&resolved_fns[same[0]]);
        }
        let mut cands: Vec<SymbolId> = decls.iter().map(|&i| resolved_fns[i].sym).collect();
        cands.sort();
        cands.dedup();
        return Err(cands);
    }
    Err(Vec::new())
}

fn resolve_td_sig_in_scope(
    td_sigs_by_file: &FxHashMap<FileId, FxHashMap<String, Vec<CFnSignature>>>,
    lookup_name: &str,
    file_id: FileId,
    transitive: &[FileId],
) -> Option<CFnSignature> {
    let trimmed = lookup_name.trim();
    if let Some(sig) = td_sigs_by_file
        .get(&file_id)
        .and_then(|m| m.get(trimmed))
        .and_then(|sigs| {
            let mut uniq: Vec<&CFnSignature> = sigs.iter().collect();
            uniq.sort();
            uniq.dedup();
            if uniq.len() == 1 {
                Some(uniq[0].clone())
            } else {
                None
            }
        })
    {
        return Some(sig);
    }
    let mut scoped_sigs: Vec<CFnSignature> = Vec::new();
    for &dep_fid in transitive {
        if let Some(sigs) = td_sigs_by_file.get(&dep_fid).and_then(|m| m.get(trimmed)) {
            scoped_sigs.extend(sigs.iter().cloned());
        }
    }
    scoped_sigs.sort();
    scoped_sigs.dedup();
    if scoped_sigs.len() == 1 {
        return Some(scoped_sigs.remove(0));
    }
    parse_canonical_fn_sig(trimmed)
}

pub(crate) fn resolve_c_semantics(
    graph: &mut SemanticGraph,
    intern: &mut FxHashMap<String, StringId>,
    inputs: &[CFileResolutionInput<'_>],
) -> ResolvedCData {
    if inputs.is_empty() {
        return ResolvedCData::default();
    }

    // Pre-intern common provenance strings
    let rule_defines = graph.intern_with_map(intern, "c.scope.defines");
    let rule_field = graph.intern_with_map(intern, "c.struct.field");
    let rule_fn_ptr_field = graph.intern_with_map(intern, "c.struct.fn_ptr_field");
    let rule_fn_ptr_td_field = graph.intern_with_map(intern, "c.struct.fn_ptr_typedef_field");
    let rule_inc_local = graph.intern_with_map(intern, "c.include.local");
    let res_lexical = graph.intern_with_map(intern, "syntactic.lexical_owner");
    let res_inc = graph.intern_with_map(intern, "c.include.resolve");
    let res_td_fn_ptr = graph.intern_with_map(intern, "c.typedef.fn_ptr_resolve");
    let res_unresolved_type = graph.intern_with_map(intern, "c.type.unresolved");
    let reason_defines = graph.intern_with_map(intern, "module_defines_symbol");
    let reason_owns_field = graph.intern_with_map(intern, "struct_owns_field");
    let reason_owns_fn_ptr = graph.intern_with_map(intern, "struct_owns_fn_ptr_field");
    let reason_local_inc = graph.intern_with_map(intern, "c_local_include");
    let reason_unresolved_type = graph.intern_with_map(intern, "c_unresolved_type");

    let mut all_c_files: Vec<(String, FileId)> = inputs
        .iter()
        .map(|inp| (normalize_rel_path(inp.rel_path), inp.file_id))
        .collect();
    all_c_files.sort();

    // Map FileId -> Module SymbolId
    let mut module_by_file: FxHashMap<FileId, SymbolId> = FxHashMap::default();
    // Map FileId -> known type names (Struct, Enum, TypeAlias)
    let mut known_types_by_file: FxHashMap<FileId, HashSet<String>> = FxHashMap::default();
    // Map FileId -> fn-ptr typedef name -> signatures
    let mut td_sigs_by_file: FxHashMap<FileId, FxHashMap<String, Vec<CFnSignature>>> =
        FxHashMap::default();

    let mut resolved = ResolvedCData::default();

    for inp in inputs {
        for &sid in inp.local_to_global {
            let Some(sym) = graph.table.symbol(sid) else {
                continue;
            };
            if sym.kind == SemanticSymbolKind::Module {
                module_by_file.insert(inp.file_id, sid);
            }
            if matches!(
                sym.kind,
                SemanticSymbolKind::Struct
                    | SemanticSymbolKind::Enum
                    | SemanticSymbolKind::TypeAlias
            ) {
                let name = graph.table.str(sym.name).to_string();
                known_types_by_file
                    .entry(inp.file_id)
                    .or_default()
                    .insert(name);
            }
            // Emit DEFINES for Module -> top-level C symbols
            if let Some(owner_id) = sym.owner {
                if let Some(owner_sym) = graph.table.symbol(owner_id) {
                    if owner_sym.kind == SemanticSymbolKind::Module {
                        let line = sym.declaration_start.max(1);
                        graph.edges.push(SemanticEdge {
                            source: owner_id,
                            target: sid,
                            relation: EdgeKind::Defines,
                            evidence: EvidenceKind::Exact,
                            resolution: ResolutionKind::SyntacticFact,
                            provenance: Provenance {
                                location: SourceLocation {
                                    file_id: inp.file_id,
                                    line,
                                    end_line: line,
                                },
                                extraction_rule: rule_defines,
                                resolution_rule: res_lexical,
                                scope: AnalysisScope::File,
                                reason: reason_defines,
                                schema_version: SEM_SCHEMA_VER,
                                alternative_targets: Vec::new(),
                            },
                        });
                    }
                }
            }
        }

        for td in inp.fn_ptr_typedefs {
            if let Some(&sym) = inp.local_to_global.get(td.sym_local) {
                td_sigs_by_file
                    .entry(inp.file_id)
                    .or_default()
                    .entry(td.name.clone())
                    .or_default()
                    .push(td.sig.clone());
                resolved.fn_ptr_typedefs.push(ResolvedCFnPtrTypedef {
                    file_id: inp.file_id,
                    sym,
                    name: td.name.clone(),
                    sig: td.sig.clone(),
                    line: td.line.max(1),
                });
            }
        }

        for g in inp.global_fn_ptrs {
            if let Some(&sym) = inp.local_to_global.get(g.sym_local) {
                resolved.global_fn_ptrs.push(ResolvedCGlobalFnPtr {
                    file_id: inp.file_id,
                    sym,
                    name: g.name.clone(),
                    type_text: g.type_text.clone(),
                    sig: g.sig.clone(),
                    line: g.line.max(1),
                });
            }
        }

        for f in inp.functions {
            if let Some(&sym) = inp.local_to_global.get(f.sym_local) {
                resolved.functions.push(ResolvedCFunction {
                    file_id: inp.file_id,
                    sym,
                    name: f.name.clone(),
                    sig: f.sig.clone(),
                    is_decl_only: f.is_decl_only,
                    line: f.line.max(1),
                });
            }
        }
    }

    // Resolve local #include "..." -> IMPORTS edges
    let mut direct_includes: FxHashMap<FileId, Vec<FileId>> = FxHashMap::default();
    for inp in inputs {
        let Some(&src_mod) = module_by_file.get(&inp.file_id) else {
            continue;
        };
        let norm_rel = normalize_rel_path(inp.rel_path);
        for inc in inp.includes {
            if inc.is_system {
                continue;
            }
            if let Some(target_fid) = resolve_local_include(&norm_rel, &inc.raw_path, &all_c_files)
            {
                if target_fid == inp.file_id {
                    continue;
                }
                direct_includes
                    .entry(inp.file_id)
                    .or_default()
                    .push(target_fid);
                if let Some(&target_mod) = module_by_file.get(&target_fid) {
                    let line = inc.line.max(1);
                    graph.edges.push(SemanticEdge {
                        source: src_mod,
                        target: target_mod,
                        relation: EdgeKind::Imports,
                        evidence: EvidenceKind::Scoped,
                        resolution: ResolutionKind::ScopedImport,
                        provenance: Provenance {
                            location: SourceLocation {
                                file_id: inp.file_id,
                                line,
                                end_line: line,
                            },
                            extraction_rule: rule_inc_local,
                            resolution_rule: res_inc,
                            scope: AnalysisScope::Repository,
                            reason: reason_local_inc,
                            schema_version: SEM_SCHEMA_VER,
                            alternative_targets: Vec::new(),
                        },
                    });
                }
            }
        }
    }

    // Resolve struct fields (inline fn-ptr, typedef fn-ptr, normal field, unresolved type)
    let mut transitive_by_file: FxHashMap<FileId, Vec<FileId>> = FxHashMap::default();
    for inp in inputs {
        let transitive = collect_transitive_includes(inp.file_id, &direct_includes);
        transitive_by_file.insert(inp.file_id, transitive.clone());

        for field in inp.fields {
            let Some(&field_sym) = inp.local_to_global.get(field.field_sym_local) else {
                continue;
            };
            let Some(&owner_sym) = inp.local_to_global.get(field.owner_sym_local) else {
                continue;
            };
            let line = field.line.max(1);

            let mut is_fn_ptr = field.is_fn_ptr;
            let mut fn_sig = field.fn_sig.clone();
            let mut unresolved_type = field.unresolved_type.clone();

            if is_fn_ptr && fn_sig.is_some() {
                // Inline function pointer field
                graph.edges.push(SemanticEdge {
                    source: owner_sym,
                    target: field_sym,
                    relation: EdgeKind::Owns,
                    evidence: EvidenceKind::Exact,
                    resolution: ResolutionKind::SyntacticFact,
                    provenance: Provenance {
                        location: SourceLocation {
                            file_id: inp.file_id,
                            line,
                            end_line: line,
                        },
                        extraction_rule: rule_fn_ptr_field,
                        resolution_rule: res_lexical,
                        scope: AnalysisScope::File,
                        reason: reason_owns_fn_ptr,
                        schema_version: SEM_SCHEMA_VER,
                        alternative_targets: Vec::new(),
                    },
                });
                unresolved_type = None;
            } else {
                // Check if field.type_text matches a typedef'd function pointer in same-file or #include scope
                let lookup_name = field.type_text.trim();
                let same_file_match: Option<CFnSignature> = td_sigs_by_file
                    .get(&inp.file_id)
                    .and_then(|m| m.get(lookup_name))
                    .and_then(|sigs| {
                        let mut uniq: Vec<&CFnSignature> = sigs.iter().collect();
                        uniq.sort();
                        uniq.dedup();
                        if uniq.len() == 1 {
                            Some(uniq[0].clone())
                        } else {
                            None
                        }
                    });

                let (td_sig, evidence, scope) = if let Some(sig) = same_file_match {
                    (Some(sig), EvidenceKind::Exact, AnalysisScope::File)
                } else {
                    let mut scoped_sigs: Vec<CFnSignature> = Vec::new();
                    for &dep_fid in &transitive {
                        if let Some(sigs) = td_sigs_by_file
                            .get(&dep_fid)
                            .and_then(|m| m.get(lookup_name))
                        {
                            scoped_sigs.extend(sigs.iter().cloned());
                        }
                    }
                    scoped_sigs.sort();
                    scoped_sigs.dedup();
                    if scoped_sigs.len() == 1 {
                        (
                            Some(scoped_sigs.remove(0)),
                            EvidenceKind::Scoped,
                            AnalysisScope::Repository,
                        )
                    } else {
                        (None, EvidenceKind::Exact, AnalysisScope::File)
                    }
                };

                if let Some(sig) = td_sig {
                    is_fn_ptr = true;
                    fn_sig = Some(sig);
                    unresolved_type = None;
                    graph.edges.push(SemanticEdge {
                        source: owner_sym,
                        target: field_sym,
                        relation: EdgeKind::Owns,
                        evidence,
                        resolution: ResolutionKind::ScopedImport,
                        provenance: Provenance {
                            location: SourceLocation {
                                file_id: inp.file_id,
                                line,
                                end_line: line,
                            },
                            extraction_rule: rule_fn_ptr_td_field,
                            resolution_rule: res_td_fn_ptr,
                            scope,
                            reason: reason_owns_fn_ptr,
                            schema_version: SEM_SCHEMA_VER,
                            alternative_targets: Vec::new(),
                        },
                    });
                } else {
                    // Normal struct field
                    graph.edges.push(SemanticEdge {
                        source: owner_sym,
                        target: field_sym,
                        relation: EdgeKind::Owns,
                        evidence: EvidenceKind::Exact,
                        resolution: ResolutionKind::SyntacticFact,
                        provenance: Provenance {
                            location: SourceLocation {
                                file_id: inp.file_id,
                                line,
                                end_line: line,
                            },
                            extraction_rule: rule_field,
                            resolution_rule: res_lexical,
                            scope: AnalysisScope::File,
                            reason: reason_owns_field,
                            schema_version: SEM_SCHEMA_VER,
                            alternative_targets: Vec::new(),
                        },
                    });

                    // Check if unresolved_type is known in same-file or #include scope
                    if let Some(ref raw_ty) = unresolved_type {
                        let known_locally = known_types_by_file
                            .get(&inp.file_id)
                            .is_some_and(|s| s.contains(raw_ty));
                        let known_in_inc = transitive.iter().any(|dep_fid| {
                            known_types_by_file
                                .get(dep_fid)
                                .is_some_and(|s| s.contains(raw_ty))
                        });
                        if known_locally || known_in_inc {
                            unresolved_type = None;
                        } else if !raw_ty.is_empty() {
                            let raw_target = graph.intern_with_map(intern, raw_ty);
                            graph.unresolved.push(UnresolvedRef {
                                source: field_sym,
                                relation: EdgeKind::Reference,
                                raw_target,
                                resolution: ResolutionKind::UnresolvedTarget,
                                provenance: Provenance {
                                    location: SourceLocation {
                                        file_id: inp.file_id,
                                        line,
                                        end_line: line,
                                    },
                                    extraction_rule: rule_field,
                                    resolution_rule: res_unresolved_type,
                                    scope: AnalysisScope::File,
                                    reason: reason_unresolved_type,
                                    schema_version: SEM_SCHEMA_VER,
                                    alternative_targets: Vec::new(),
                                },
                                candidate_targets: Vec::new(),
                            });
                        }
                    }
                }
            }

            resolved.fields.push(ResolvedCField {
                file_id: inp.file_id,
                field_sym,
                owner_sym,
                field_name: field.field_name.clone(),
                type_text: field.type_text.clone(),
                is_fn_ptr,
                fn_sig,
                unresolved_type,
                line,
            });
        }
    }

    // ------------------------------------------------------------------------
    // Phase 6: Conservative C Callback Assignment, Registration & Indirect Call
    // ------------------------------------------------------------------------
    let rule_cb_assign = graph.intern_with_map(intern, "c.callback.assign");
    let rule_cb_reg = graph.intern_with_map(intern, "c.callback.reg_call");
    let rule_cb_indirect = graph.intern_with_map(intern, "c.callback.indirect_call");
    let res_cb_direct = graph.intern_with_map(intern, "c.callback.direct_assign");
    let res_cb_reg = graph.intern_with_map(intern, "c.callback.registration");
    let res_cb_ref = graph.intern_with_map(intern, "c.callback.fn_ptr_ref");
    let res_cb_dispatch = graph.intern_with_map(intern, "c.callback.dispatch_candidate");
    let res_cb_incompat = graph.intern_with_map(intern, "c.callback.signature_incompatible");
    let res_cb_unres = graph.intern_with_map(intern, "c.callback.target_unresolved");
    let res_cb_no_target = graph.intern_with_map(intern, "c.callback.no_compatible_target");
    let reason_direct_cb = graph.intern_with_map(intern, "direct_callback_assignment");
    let reason_cb_incompat = graph.intern_with_map(intern, "callback_signature_incompatible");
    let reason_cb_unres = graph.intern_with_map(intern, "callback_target_unresolved_or_ambiguous");
    let reason_cb_reg = graph.intern_with_map(intern, "callback_registered_via_call");
    let reason_indirect_ref = graph.intern_with_map(intern, "indirect_call_via_fn_ptr");
    let reason_indirect_dispatch = graph.intern_with_map(intern, "indirect_callback_dispatch");
    let reason_indirect_none = graph.intern_with_map(intern, "indirect_call_no_compatible_target");

    // Build lookup maps
    let mut structs_by_name: FxHashMap<String, Vec<(FileId, SymbolId)>> = FxHashMap::default();
    for inp in inputs {
        for &sid in inp.local_to_global {
            if let Some(sym) = graph.table.symbol(sid) {
                if sym.kind == SemanticSymbolKind::Struct {
                    let sname = graph.table.str(sym.name).to_string();
                    structs_by_name
                        .entry(sname)
                        .or_default()
                        .push((inp.file_id, sid));
                }
            }
        }
    }

    let mut fields_by_owner_name: FxHashMap<(SymbolId, String), usize> = FxHashMap::default();
    for (idx, f) in resolved.fields.iter().enumerate() {
        fields_by_owner_name.insert((f.owner_sym, f.field_name.clone()), idx);
    }

    let mut global_fn_ptrs_by_name: FxHashMap<String, Vec<(FileId, usize)>> = FxHashMap::default();
    for (idx, g) in resolved.global_fn_ptrs.iter().enumerate() {
        global_fn_ptrs_by_name
            .entry(g.name.clone())
            .or_default()
            .push((g.file_id, idx));
    }

    let mut functions_by_name: FxHashMap<String, Vec<usize>> = FxHashMap::default();
    for (idx, f) in resolved.functions.iter().enumerate() {
        functions_by_name
            .entry(f.name.clone())
            .or_default()
            .push(idx);
    }

    let resolve_fn_ptr_target = |file_id: FileId,
                                 transitive: &[FileId],
                                 target_var_type: Option<&str>,
                                 field_name: Option<&str>,
                                 lhs_var: &str|
     -> Option<(SymbolId, FileId, CFnSignature)> {
        if let Some(fname) = field_name {
            let owner_ty = target_var_type?;
            let candidates = structs_by_name.get(owner_ty)?;
            let owner_sym = pick_scoped_unique(candidates, file_id, transitive)?;
            let &field_idx = fields_by_owner_name.get(&(owner_sym, fname.to_string()))?;
            let field = &resolved.fields[field_idx];
            if !field.is_fn_ptr {
                return None;
            }
            let sig = field.fn_sig.clone()?;
            Some((field.field_sym, field.file_id, sig))
        } else {
            let candidates = global_fn_ptrs_by_name.get(lhs_var)?;
            let g_idx = pick_scoped_unique(candidates, file_id, transitive)?;
            let g = &resolved.global_fn_ptrs[g_idx];
            let sig = g.sig.clone()?;
            Some((g.sym, g.file_id, sig))
        }
    };

    // Pass 1: Direct Callback Assignments (C1, C2, C3)
    let mut compatible_targets_by_fn_ptr: FxHashMap<SymbolId, Vec<SymbolId>> = FxHashMap::default();

    for inp in inputs {
        let transitive = transitive_by_file
            .get(&inp.file_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        for assign in inp.callback_assigns {
            let Some((fn_ptr_sym, _fn_ptr_file, sig_lhs)) = resolve_fn_ptr_target(
                inp.file_id,
                transitive,
                assign.target_var_type.as_deref(),
                assign.field_name.as_deref(),
                &assign.lhs_var,
            ) else {
                // Normal struct field or unknown var — ignore silently!
                continue;
            };
            let line = assign.line.max(1);

            match resolve_unique_c_fn(
                &resolved.functions,
                &functions_by_name,
                &assign.rhs_fn_name,
                inp.file_id,
            ) {
                Ok(rhs_fn) => {
                    if signatures_compatible(&sig_lhs, &rhs_fn.sig) {
                        // C1: Compatible direct callback assignment
                        let same_file = rhs_fn.file_id == inp.file_id;
                        graph.edges.push(SemanticEdge {
                            source: fn_ptr_sym,
                            target: rhs_fn.sym,
                            relation: EdgeKind::Callback,
                            evidence: if same_file {
                                EvidenceKind::Exact
                            } else {
                                EvidenceKind::Scoped
                            },
                            resolution: ResolutionKind::CallbackDispatch,
                            provenance: Provenance {
                                location: SourceLocation {
                                    file_id: inp.file_id,
                                    line,
                                    end_line: line,
                                },
                                extraction_rule: rule_cb_assign,
                                resolution_rule: res_cb_direct,
                                scope: if same_file {
                                    AnalysisScope::File
                                } else {
                                    AnalysisScope::Repository
                                },
                                reason: reason_direct_cb,
                                schema_version: SEM_SCHEMA_VER,
                                alternative_targets: Vec::new(),
                            },
                        });
                        compatible_targets_by_fn_ptr
                            .entry(fn_ptr_sym)
                            .or_default()
                            .push(rhs_fn.sym);
                    } else {
                        // C2: Signature incompatible — NEVER emit Callback or PossibleTarget!
                        let raw_target = graph.intern_with_map(intern, &assign.rhs_fn_name);
                        graph.unresolved.push(UnresolvedRef {
                            source: fn_ptr_sym,
                            relation: EdgeKind::Callback,
                            raw_target,
                            resolution: ResolutionKind::UnresolvedTarget,
                            provenance: Provenance {
                                location: SourceLocation {
                                    file_id: inp.file_id,
                                    line,
                                    end_line: line,
                                },
                                extraction_rule: rule_cb_assign,
                                resolution_rule: res_cb_incompat,
                                scope: AnalysisScope::Repository,
                                reason: reason_cb_incompat,
                                schema_version: SEM_SCHEMA_VER,
                                alternative_targets: Vec::new(),
                            },
                            candidate_targets: Vec::new(),
                        });
                    }
                }
                Err(candidates) => {
                    // C3: Target unresolved or ambiguous on verified fn-ptr
                    let raw_target = graph.intern_with_map(intern, &assign.rhs_fn_name);
                    graph.unresolved.push(UnresolvedRef {
                        source: fn_ptr_sym,
                        relation: EdgeKind::Callback,
                        raw_target,
                        resolution: ResolutionKind::UnresolvedTarget,
                        provenance: Provenance {
                            location: SourceLocation {
                                file_id: inp.file_id,
                                line,
                                end_line: line,
                            },
                            extraction_rule: rule_cb_assign,
                            resolution_rule: res_cb_unres,
                            scope: AnalysisScope::Repository,
                            reason: reason_cb_unres,
                            schema_version: SEM_SCHEMA_VER,
                            alternative_targets: Vec::new(),
                        },
                        candidate_targets: candidates,
                    });
                }
            }
        }
    }

    for cands in compatible_targets_by_fn_ptr.values_mut() {
        cands.sort();
        cands.dedup();
    }

    // Pass 2: Registration Calls (C4, C5)
    for inp in inputs {
        for reg in inp.callback_regs {
            let Ok(callee_fn) = resolve_unique_c_fn(
                &resolved.functions,
                &functions_by_name,
                &reg.callee_name,
                inp.file_id,
            ) else {
                continue;
            };
            let Some(param_type) = callee_fn.sig.params.get(reg.arg_index) else {
                continue;
            };
            let callee_transitive = transitive_by_file
                .get(&callee_fn.file_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let Some(param_sig) = resolve_td_sig_in_scope(
                &td_sigs_by_file,
                param_type,
                callee_fn.file_id,
                callee_transitive,
            ) else {
                continue;
            };
            let Ok(arg_fn) = resolve_unique_c_fn(
                &resolved.functions,
                &functions_by_name,
                &reg.arg_fn_name,
                inp.file_id,
            ) else {
                continue;
            };
            let line = reg.line.max(1);
            if signatures_compatible(&param_sig, &arg_fn.sig) {
                // C4: Compatible registration call
                graph.edges.push(SemanticEdge {
                    source: callee_fn.sym,
                    target: arg_fn.sym,
                    relation: EdgeKind::Callback,
                    evidence: EvidenceKind::Scoped,
                    resolution: ResolutionKind::CallbackDispatch,
                    provenance: Provenance {
                        location: SourceLocation {
                            file_id: inp.file_id,
                            line,
                            end_line: line,
                        },
                        extraction_rule: rule_cb_reg,
                        resolution_rule: res_cb_reg,
                        scope: AnalysisScope::Repository,
                        reason: reason_cb_reg,
                        schema_version: SEM_SCHEMA_VER,
                        alternative_targets: Vec::new(),
                    },
                });
            } else {
                // C5: Incompatible registration call
                let raw_target = graph.intern_with_map(intern, &reg.arg_fn_name);
                graph.unresolved.push(UnresolvedRef {
                    source: callee_fn.sym,
                    relation: EdgeKind::Callback,
                    raw_target,
                    resolution: ResolutionKind::UnresolvedTarget,
                    provenance: Provenance {
                        location: SourceLocation {
                            file_id: inp.file_id,
                            line,
                            end_line: line,
                        },
                        extraction_rule: rule_cb_reg,
                        resolution_rule: res_cb_incompat,
                        scope: AnalysisScope::Repository,
                        reason: reason_cb_incompat,
                        schema_version: SEM_SCHEMA_VER,
                        alternative_targets: Vec::new(),
                    },
                    candidate_targets: Vec::new(),
                });
            }
        }
    }

    // Pass 3: Indirect Calls via fn-ptr (C6)
    for inp in inputs {
        let transitive = transitive_by_file
            .get(&inp.file_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        for ic in inp.indirect_calls {
            let Some(&caller_sym) = inp.local_to_global.get(ic.caller_sym_local) else {
                continue;
            };
            let Some((fn_ptr_sym, fn_ptr_file, _sig_lhs)) = resolve_fn_ptr_target(
                inp.file_id,
                transitive,
                ic.target_var_type.as_deref(),
                ic.field_name.as_deref(),
                &ic.lhs_var,
            ) else {
                continue;
            };
            let line = ic.line.max(1);
            let same_file = fn_ptr_file == inp.file_id;

            // (1) caller --REFERENCE--> fn_ptr_sym
            graph.edges.push(SemanticEdge {
                source: caller_sym,
                target: fn_ptr_sym,
                relation: EdgeKind::Reference,
                evidence: if same_file {
                    EvidenceKind::Exact
                } else {
                    EvidenceKind::Scoped
                },
                resolution: ResolutionKind::CallbackDispatch,
                provenance: Provenance {
                    location: SourceLocation {
                        file_id: inp.file_id,
                        line,
                        end_line: line,
                    },
                    extraction_rule: rule_cb_indirect,
                    resolution_rule: res_cb_ref,
                    scope: if same_file {
                        AnalysisScope::File
                    } else {
                        AnalysisScope::Repository
                    },
                    reason: reason_indirect_ref,
                    schema_version: SEM_SCHEMA_VER,
                    alternative_targets: Vec::new(),
                },
            });

            // (2) caller --POSSIBLE_TARGET--> rhs_fn_sym (NEVER Call / MethodCall!)
            if let Some(cands) = compatible_targets_by_fn_ptr.get(&fn_ptr_sym) {
                if !cands.is_empty() {
                    for &target_sym in cands {
                        graph.edges.push(SemanticEdge {
                            source: caller_sym,
                            target: target_sym,
                            relation: EdgeKind::PossibleTarget,
                            evidence: EvidenceKind::Ambiguous,
                            resolution: ResolutionKind::CallbackDispatch,
                            provenance: Provenance {
                                location: SourceLocation {
                                    file_id: inp.file_id,
                                    line,
                                    end_line: line,
                                },
                                extraction_rule: rule_cb_indirect,
                                resolution_rule: res_cb_dispatch,
                                scope: AnalysisScope::Repository,
                                reason: reason_indirect_dispatch,
                                schema_version: SEM_SCHEMA_VER,
                                alternative_targets: cands.clone(),
                            },
                        });
                    }
                    continue;
                }
            }

            let raw_name = ic.field_name.as_deref().unwrap_or(&ic.lhs_var);
            let raw_target = graph.intern_with_map(intern, raw_name);
            graph.unresolved.push(UnresolvedRef {
                source: caller_sym,
                relation: EdgeKind::PossibleTarget,
                raw_target,
                resolution: ResolutionKind::UnresolvedTarget,
                provenance: Provenance {
                    location: SourceLocation {
                        file_id: inp.file_id,
                        line,
                        end_line: line,
                    },
                    extraction_rule: rule_cb_indirect,
                    resolution_rule: res_cb_no_target,
                    scope: AnalysisScope::Repository,
                    reason: reason_indirect_none,
                    schema_version: SEM_SCHEMA_VER,
                    alternative_targets: Vec::new(),
                },
                candidate_targets: Vec::new(),
            });
        }
    }

    resolved
}
