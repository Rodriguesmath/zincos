use super::codec::SEM_SCHEMA_VER;
use super::edges::{
    AnalysisScope, EdgeKind, EvidenceKind, Provenance, ResolutionKind, SemanticEdge, SemanticGraph,
    SourceLocation, UnresolvedRef,
};
use super::extract_rust::{RawCallSite, RawImplHeader, RawUseImport};
use super::identity::{FileId, SemanticSymbolKind, StringId, SymbolId};
use crate::graph::FxHashMap;

pub struct FileResolutionInput<'a> {
    pub file_id: FileId,
    pub local_to_global: &'a [SymbolId],
    pub imports: &'a [RawUseImport],
    pub impl_headers: &'a [RawImplHeader],
    pub call_sites: &'a [RawCallSite],
}

#[derive(Clone, Debug)]
pub(super) enum ResolveOutcome {
    Resolved {
        target: SymbolId,
        evidence: EvidenceKind,
        resolution: ResolutionKind,
        scope: AnalysisScope,
        rule: &'static str,
    },
    Unresolved {
        rule: &'static str,
        reason: &'static str,
        candidates: Vec<SymbolId>,
    },
}

pub(super) fn is_std_or_external_prefix(path: &str) -> bool {
    (path.starts_with("::") && !path.starts_with("::crate::"))
        || path == "std"
        || path.starts_with("std::")
        || path == "core"
        || path.starts_with("core::")
        || path == "alloc"
        || path.starts_with("alloc::")
}

fn crate_root_of(module_path: &str) -> &str {
    if module_path == "crate" || module_path.starts_with("crate::") {
        return "crate";
    }
    if let Some(pos) = module_path.find("::crate::") {
        return &module_path[..pos + "::crate".len()];
    }
    if module_path.ends_with("::crate") {
        return module_path;
    }
    "crate"
}

fn normalize_qualified_path(enclosing_mod: &str, raw_path: &str) -> Option<(String, String)> {
    let segs: Vec<&str> = raw_path.split("::").filter(|s| !s.is_empty()).collect();
    let first = *segs.first()?;
    if first != "crate" && first != "super" && first != "self" {
        return None;
    }

    let crate_root = crate_root_of(enclosing_mod);
    let root_segs: Vec<&str> = crate_root.split("::").filter(|s| !s.is_empty()).collect();
    let min_len = root_segs.len();

    let mut cur: Vec<&str> = match first {
        "crate" => root_segs,
        "self" | "super" => enclosing_mod
            .split("::")
            .filter(|s| !s.is_empty())
            .collect(),
        _ => unreachable!(),
    };

    let mut idx = 0usize;
    if first == "crate" || first == "self" {
        idx = 1;
    }
    while idx < segs.len() {
        match segs[idx] {
            "super" => {
                if cur.len() <= min_len {
                    return None;
                }
                cur.pop();
            }
            "self" => {}
            other => cur.push(other),
        }
        idx += 1;
    }

    if cur.is_empty() {
        return None;
    }
    if cur.len() == 1 {
        return Some((cur[0].to_string(), cur[0].to_string()));
    }
    let item = cur.pop()?.to_string();
    Some((cur.join("::"), item))
}

pub(super) fn is_trait_kind(k: SemanticSymbolKind) -> bool {
    matches!(k, SemanticSymbolKind::Trait)
}

pub(super) fn is_type_kind(k: SemanticSymbolKind) -> bool {
    matches!(
        k,
        SemanticSymbolKind::Struct | SemanticSymbolKind::Enum | SemanticSymbolKind::TypeAlias
    )
}

fn is_import_kind(k: SemanticSymbolKind) -> bool {
    matches!(
        k,
        SemanticSymbolKind::Module
            | SemanticSymbolKind::Struct
            | SemanticSymbolKind::Enum
            | SemanticSymbolKind::Trait
            | SemanticSymbolKind::TypeAlias
            | SemanticSymbolKind::Function
            | SemanticSymbolKind::Const
            | SemanticSymbolKind::Static
    )
}

pub(super) struct SymbolIndex {
    kinds: Vec<SemanticSymbolKind>,
    by_mod_name: FxHashMap<(String, String), Vec<SymbolId>>,
    by_name: FxHashMap<String, Vec<SymbolId>>,
    children_by_owner_name: FxHashMap<(SymbolId, String), Vec<SymbolId>>,
    children_by_owner: FxHashMap<SymbolId, Vec<SymbolId>>,
    /// Maps normalized crate name (e.g. `app_core`) -> Vec of crate root module paths (e.g. `crates::app-core::crate`).
    workspace_crates: FxHashMap<String, Vec<String>>,
    /// Maps `(file_id, module_path)` -> Module SymbolId for `Module --IMPORTS--> Symbol`.
    file_mod_sym: FxHashMap<(FileId, String), SymbolId>,
    /// Fallback maps `module_path` -> Module SymbolId when `mod foo;` is declared in a parent file.
    mod_sym_by_path: FxHashMap<String, SymbolId>,
    imports_by_mod: FxHashMap<String, Vec<RawUseImport>>,
}

impl SymbolIndex {
    pub(super) fn build(graph: &SemanticGraph, inputs: &[FileResolutionInput<'_>]) -> Self {
        let n_sym = graph.table.symbols.len();
        let mut kinds = Vec::with_capacity(n_sym);
        let mut by_mod_name: FxHashMap<(String, String), Vec<SymbolId>> = FxHashMap::default();
        let mut by_name: FxHashMap<String, Vec<SymbolId>> = FxHashMap::default();
        let mut children_by_owner_name: FxHashMap<(SymbolId, String), Vec<SymbolId>> =
            FxHashMap::default();
        let mut children_by_owner: FxHashMap<SymbolId, Vec<SymbolId>> = FxHashMap::default();
        let mut crate_roots_seen: std::collections::HashSet<String> =
            std::collections::HashSet::new();
        let mut file_mod_sym: FxHashMap<(FileId, String), SymbolId> = FxHashMap::default();
        let mut mod_sym_by_path: FxHashMap<String, SymbolId> = FxHashMap::default();

        for (i, sym) in graph.table.symbols.iter().enumerate() {
            let sid = SymbolId(i as u32);
            kinds.push(sym.kind);
            let mod_path = graph.table.str(sym.module_path).to_string();
            let name = graph.table.str(sym.name).to_string();

            if sym.kind == SemanticSymbolKind::Module {
                let root = crate_root_of(&mod_path);
                if root != "crate" {
                    crate_roots_seen.insert(root.to_string());
                }
                let full_mod = if sym.owner.is_none() {
                    mod_path.clone()
                } else {
                    format!("{mod_path}::{name}")
                };
                file_mod_sym
                    .entry((sym.file_id, full_mod.clone()))
                    .or_insert(sid);
                mod_sym_by_path.entry(full_mod).or_insert(sid);
            }

            by_mod_name
                .entry((mod_path, name.clone()))
                .or_default()
                .push(sid);
            by_name.entry(name.clone()).or_default().push(sid);

            if let Some(owner) = sym.owner {
                children_by_owner.entry(owner).or_default().push(sid);
                children_by_owner_name
                    .entry((owner, name))
                    .or_default()
                    .push(sid);
            }
        }

        let mut workspace_crates: FxHashMap<String, Vec<String>> = FxHashMap::default();
        for root in crate_roots_seen {
            // root looks like `crates::app-core::crate`
            let segs: Vec<&str> = root.split("::").collect();
            if segs.len() >= 2 {
                let dir_name = segs[segs.len() - 2];
                let norm = dir_name.replace('-', "_");
                workspace_crates.entry(norm).or_default().push(root);
            }
        }
        for v in workspace_crates.values_mut() {
            v.sort();
            v.dedup();
        }

        let mut imports_by_mod: FxHashMap<String, Vec<RawUseImport>> = FxHashMap::default();
        for inp in inputs {
            for imp in inp.imports {
                imports_by_mod
                    .entry(imp.module_path.clone())
                    .or_default()
                    .push(imp.clone());
            }
        }

        Self {
            kinds,
            by_mod_name,
            by_name,
            children_by_owner_name,
            children_by_owner,
            workspace_crates,
            file_mod_sym,
            mod_sym_by_path,
            imports_by_mod,
        }
    }

    fn filter_kinds(
        &self,
        ids: &[SymbolId],
        allow: fn(SemanticSymbolKind) -> bool,
    ) -> Vec<SymbolId> {
        let mut out: Vec<SymbolId> = ids
            .iter()
            .copied()
            .filter(|sid| allow(self.kinds[sid.0 as usize]))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    fn lookup_mod_item(
        &self,
        mod_path: &str,
        item: &str,
        allow: fn(SemanticSymbolKind) -> bool,
    ) -> Vec<SymbolId> {
        let key = (mod_path.to_string(), item.to_string());
        self.by_mod_name
            .get(&key)
            .map(|v| self.filter_kinds(v, allow))
            .unwrap_or_default()
    }

    fn lookup_workspace_crate_path(
        &self,
        raw_path: &str,
        allow: fn(SemanticSymbolKind) -> bool,
    ) -> Vec<SymbolId> {
        let segs: Vec<&str> = raw_path.split("::").filter(|s| !s.is_empty()).collect();
        if segs.len() < 2 {
            return Vec::new();
        }
        let first = segs[0].replace('-', "_");
        let Some(roots) = self.workspace_crates.get(&first) else {
            return Vec::new();
        };
        let mut cands = Vec::new();
        for root in roots {
            let item = segs[segs.len() - 1];
            let mod_path = if segs.len() == 2 {
                root.clone()
            } else {
                format!("{root}::{}", segs[1..segs.len() - 1].join("::"))
            };
            cands.extend(self.lookup_mod_item(&mod_path, item, allow));
        }
        cands.sort();
        cands.dedup();
        cands
    }

    fn lookup_direct_path(
        &self,
        enclosing_mod: &str,
        raw_path: &str,
        allow: fn(SemanticSymbolKind) -> bool,
    ) -> Vec<SymbolId> {
        if let Some((target_mod, item)) = normalize_qualified_path(enclosing_mod, raw_path) {
            return self.lookup_mod_item(&target_mod, &item, allow);
        }
        // Check workspace crate prefix (e.g. `app_core::player::PlayerEngine`).
        let ws = self.lookup_workspace_crate_path(raw_path, allow);
        if !ws.is_empty() {
            return ws;
        }
        // Check relative child module path (`sub::Item`).
        if let Some((prefix, item)) = raw_path.rsplit_once("::") {
            let child_mod = format!("{enclosing_mod}::{prefix}");
            let rel = self.lookup_mod_item(&child_mod, item, allow);
            if !rel.is_empty() {
                return rel;
            }
            // Exact module path match (for files outside `src/`).
            return self.lookup_mod_item(prefix, item, allow);
        }
        Vec::new()
    }

    fn resolve_glob_mod_paths(&self, enclosing_mod: &str, glob_raw_path: &str) -> Vec<String> {
        let mut mods = Vec::new();
        if let Some((parent, last)) = normalize_qualified_path(enclosing_mod, glob_raw_path) {
            if parent == last {
                mods.push(parent);
            } else {
                mods.push(format!("{parent}::{last}"));
            }
            return mods;
        }
        let segs: Vec<&str> = glob_raw_path
            .split("::")
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(first) = segs.first() {
            let norm = first.replace('-', "_");
            if let Some(roots) = self.workspace_crates.get(&norm) {
                for root in roots {
                    if segs.len() == 1 {
                        mods.push(root.clone());
                    } else {
                        mods.push(format!("{root}::{}", segs[1..].join("::")));
                    }
                }
            }
        }
        if !segs.is_empty() {
            mods.push(format!("{enclosing_mod}::{}", segs.join("::")));
            mods.push(segs.join("::"));
        }
        mods.sort();
        mods.dedup();
        mods
    }

    pub(super) fn resolve_path(
        &self,
        enclosing_mod: &str,
        raw_path: &str,
        is_generic_param: bool,
        is_non_nominal: bool,
        allow: fn(SemanticSymbolKind) -> bool,
    ) -> ResolveOutcome {
        // R1: out-of-scope external/std/blanket/primitive
        if is_generic_param
            || is_non_nominal
            || raw_path.is_empty()
            || is_std_or_external_prefix(raw_path)
        {
            return ResolveOutcome::Unresolved {
                rule: "rust.scope.out_of_scope",
                reason: "out_of_scope_target",
                candidates: Vec::new(),
            };
        }

        // R2: qualified local path (`crate::` / `super::` / `self::`)
        if let Some((target_mod, item)) = normalize_qualified_path(enclosing_mod, raw_path) {
            let cands = self.lookup_mod_item(&target_mod, &item, allow);
            return match cands.len() {
                1 => ResolveOutcome::Resolved {
                    target: cands[0],
                    evidence: EvidenceKind::Exact,
                    resolution: ResolutionKind::DirectStatic,
                    scope: AnalysisScope::Repository,
                    rule: "rust.path.qualified_exact",
                },
                0 => ResolveOutcome::Unresolved {
                    rule: "rust.scope.unresolved",
                    reason: "qualified_target_not_found",
                    candidates: Vec::new(),
                },
                _ => ResolveOutcome::Unresolved {
                    rule: "rust.scope.ambiguous",
                    reason: "ambiguous_qualified_path",
                    candidates: cands,
                },
            };
        }

        let is_bare = !raw_path.contains("::");

        // R3: same-module bare name unique
        if is_bare {
            let cands = self.lookup_mod_item(enclosing_mod, raw_path, allow);
            if cands.len() == 1 {
                return ResolveOutcome::Resolved {
                    target: cands[0],
                    evidence: EvidenceKind::Exact,
                    resolution: ResolutionKind::DirectStatic,
                    scope: AnalysisScope::Module,
                    rule: "rust.scope.same_module",
                };
            }
            if cands.len() > 1 {
                return ResolveOutcome::Unresolved {
                    rule: "rust.scope.ambiguous",
                    reason: "ambiguous_same_module",
                    candidates: cands,
                };
            }
        }

        // R4: explicit non-glob `use` / `as` alias in enclosing_mod
        if let Some(imps) = self.imports_by_mod.get(enclosing_mod) {
            let (head, tail_opt) = match raw_path.split_once("::") {
                Some((h, t)) => (h, Some(t)),
                None => (raw_path, None),
            };
            let mut cands = Vec::new();
            let mut matched_alias = false;
            let mut saw_external_alias = false;
            for imp in imps {
                if imp.is_glob || imp.local_alias != head {
                    continue;
                }
                matched_alias = true;
                let expanded = match tail_opt {
                    Some(tail) => format!("{}::{tail}", imp.raw_path),
                    None => imp.raw_path.clone(),
                };
                if is_std_or_external_prefix(&expanded) {
                    saw_external_alias = true;
                    continue;
                }
                cands.extend(self.lookup_direct_path(enclosing_mod, &expanded, allow));
            }
            if matched_alias {
                cands.sort();
                cands.dedup();
                if cands.len() == 1 && !saw_external_alias {
                    return ResolveOutcome::Resolved {
                        target: cands[0],
                        evidence: EvidenceKind::Scoped,
                        resolution: ResolutionKind::ScopedImport,
                        scope: AnalysisScope::Repository,
                        rule: "rust.import.scoped_unique",
                    };
                }
                if cands.len() > 1 || (cands.len() == 1 && saw_external_alias) {
                    return ResolveOutcome::Unresolved {
                        rule: "rust.scope.ambiguous",
                        reason: "ambiguous_import_binding",
                        candidates: cands,
                    };
                }
                if saw_external_alias {
                    return ResolveOutcome::Unresolved {
                        rule: "rust.scope.out_of_scope",
                        reason: "out_of_scope_target",
                        candidates: Vec::new(),
                    };
                }
                return ResolveOutcome::Unresolved {
                    rule: "rust.scope.unresolved",
                    reason: "imported_target_not_found",
                    candidates: Vec::new(),
                };
            }
        }

        // R5: relative child multi-segment path `sub::Item`
        if !is_bare {
            if let Some((prefix, item)) = raw_path.rsplit_once("::") {
                let child_mod = format!("{enclosing_mod}::{prefix}");
                let cands = self.lookup_mod_item(&child_mod, item, allow);
                if cands.len() == 1 {
                    return ResolveOutcome::Resolved {
                        target: cands[0],
                        evidence: EvidenceKind::Exact,
                        resolution: ResolutionKind::DirectStatic,
                        scope: AnalysisScope::Repository,
                        rule: "rust.path.relative_child_exact",
                    };
                }
                if cands.len() > 1 {
                    return ResolveOutcome::Unresolved {
                        rule: "rust.scope.ambiguous",
                        reason: "ambiguous_relative_path",
                        candidates: cands,
                    };
                }
            }
        }

        // R6: glob import unique (bare name only)
        if is_bare {
            if let Some(imps) = self.imports_by_mod.get(enclosing_mod) {
                let mut cands = Vec::new();
                for imp in imps {
                    if !imp.is_glob || is_std_or_external_prefix(&imp.raw_path) {
                        continue;
                    }
                    for gmod in self.resolve_glob_mod_paths(enclosing_mod, &imp.raw_path) {
                        cands.extend(self.lookup_mod_item(&gmod, raw_path, allow));
                    }
                }
                cands.sort();
                cands.dedup();
                if cands.len() == 1 {
                    return ResolveOutcome::Resolved {
                        target: cands[0],
                        evidence: EvidenceKind::Scoped,
                        resolution: ResolutionKind::ScopedImport,
                        scope: AnalysisScope::Repository,
                        rule: "rust.import.glob_unique",
                    };
                }
                if cands.len() > 1 {
                    return ResolveOutcome::Unresolved {
                        rule: "rust.scope.ambiguous",
                        reason: "ambiguous_glob_import",
                        candidates: cands,
                    };
                }
            }
        }

        // R7: ambiguous homonyms in repo (never promote unimported bare name!)
        let last_seg = raw_path.rsplit("::").next().unwrap_or(raw_path);
        let homonyms = self
            .by_name
            .get(last_seg)
            .map(|v| self.filter_kinds(v, allow))
            .unwrap_or_default();
        if homonyms.len() > 1 {
            return ResolveOutcome::Unresolved {
                rule: "rust.scope.ambiguous",
                reason: "ambiguous_homonym",
                candidates: homonyms,
            };
        }

        // R8: unimported bare name (even if 1 repo symbol shares the name!) or missing target
        ResolveOutcome::Unresolved {
            rule: "rust.scope.unresolved",
            reason: "unimported_or_missing_target",
            candidates: Vec::new(),
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn make_edge(
    graph: &mut SemanticGraph,
    intern: &mut FxHashMap<String, StringId>,
    source: SymbolId,
    target: SymbolId,
    relation: EdgeKind,
    evidence: EvidenceKind,
    resolution: ResolutionKind,
    file_id: FileId,
    line: u32,
    ext_rule: &str,
    res_rule: &str,
    scope: AnalysisScope,
    reason: &str,
) -> SemanticEdge {
    let line = line.max(1);
    let extraction_rule = graph.intern_with_map(intern, ext_rule);
    let resolution_rule = graph.intern_with_map(intern, res_rule);
    let reason_id = graph.intern_with_map(intern, reason);
    SemanticEdge {
        source,
        target,
        relation,
        evidence,
        resolution,
        provenance: Provenance {
            location: SourceLocation {
                file_id,
                line,
                end_line: line,
            },
            extraction_rule,
            resolution_rule,
            scope,
            reason: reason_id,
            schema_version: SEM_SCHEMA_VER,
            alternative_targets: Vec::new(),
        },
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn make_unresolved(
    graph: &mut SemanticGraph,
    intern: &mut FxHashMap<String, StringId>,
    source: SymbolId,
    relation: EdgeKind,
    raw_target_str: &str,
    file_id: FileId,
    line: u32,
    ext_rule: &str,
    res_rule: &str,
    reason: &str,
    mut candidates: Vec<SymbolId>,
) -> UnresolvedRef {
    let line = line.max(1);
    let safe_target = if raw_target_str.is_empty() {
        "<non-nominal>"
    } else {
        raw_target_str
    };
    let raw_target = graph.intern_with_map(intern, safe_target);
    let extraction_rule = graph.intern_with_map(intern, ext_rule);
    let resolution_rule = graph.intern_with_map(intern, res_rule);
    let reason_id = graph.intern_with_map(intern, reason);
    candidates.sort();
    candidates.dedup();
    UnresolvedRef {
        source,
        relation,
        raw_target,
        resolution: ResolutionKind::UnresolvedTarget,
        provenance: Provenance {
            location: SourceLocation {
                file_id,
                line,
                end_line: line,
            },
            extraction_rule,
            resolution_rule,
            scope: AnalysisScope::Repository,
            reason: reason_id,
            schema_version: SEM_SCHEMA_VER,
            alternative_targets: Vec::new(),
        },
        candidate_targets: candidates,
    }
}

pub fn resolve_traits_and_impls(
    graph: &mut SemanticGraph,
    intern: &mut FxHashMap<String, StringId>,
    inputs: &[FileResolutionInput<'_>],
) {
    let idx = SymbolIndex::build(graph, inputs);
    let mut new_edges = Vec::new();
    let mut new_unresolved = Vec::new();

    // 1. Module --IMPORTS--> Symbol (non-glob `use` statements)
    for inp in inputs {
        for imp in inp.imports {
            if imp.is_glob || is_std_or_external_prefix(&imp.raw_path) {
                continue;
            }
            let Some(&mod_sym) = idx
                .file_mod_sym
                .get(&(inp.file_id, imp.module_path.clone()))
                .or_else(|| idx.mod_sym_by_path.get(&imp.module_path))
            else {
                continue;
            };
            let cands = idx.lookup_direct_path(&imp.module_path, &imp.raw_path, is_import_kind);
            if cands.len() == 1 {
                let target = cands[0];
                if target != mod_sym {
                    let is_qualified = imp.raw_path.starts_with("crate::")
                        || imp.raw_path.starts_with("super::")
                        || imp.raw_path.starts_with("self::");
                    let (ev, res, rule) = if is_qualified {
                        (
                            EvidenceKind::Exact,
                            ResolutionKind::DirectStatic,
                            "rust.path.qualified_exact",
                        )
                    } else {
                        (
                            EvidenceKind::Scoped,
                            ResolutionKind::ScopedImport,
                            "rust.import.scoped_unique",
                        )
                    };
                    new_edges.push(make_edge(
                        graph,
                        intern,
                        mod_sym,
                        target,
                        EdgeKind::Imports,
                        ev,
                        res,
                        inp.file_id,
                        imp.line,
                        "rust.use.item",
                        rule,
                        AnalysisScope::Repository,
                        "module_imports_symbol",
                    ));
                }
            }
        }
    }

    // 2. Impl headers (inherent & trait impls)
    for inp in inputs {
        for hdr in inp.impl_headers {
            let Some(&impl_sym) = inp.local_to_global.get(hdr.impl_sym_local) else {
                continue;
            };
            let type_outcome = idx.resolve_path(
                &hdr.module_path,
                &hdr.target_path,
                hdr.target_is_generic_param,
                hdr.target_is_non_nominal,
                is_type_kind,
            );

            if !hdr.is_trait_impl {
                // Inherent impl: Type --OWNS--> ImplMethod
                match type_outcome {
                    ResolveOutcome::Resolved {
                        target: type_sym,
                        evidence,
                        resolution,
                        scope,
                        rule,
                    } => {
                        if let Some(children) = idx.children_by_owner.get(&impl_sym) {
                            for &method_sym in children {
                                if idx.kinds[method_sym.0 as usize]
                                    != SemanticSymbolKind::ImplMethod
                                {
                                    continue;
                                }
                                let m_line = graph.table.symbols[method_sym.0 as usize]
                                    .declaration_start
                                    .max(1);
                                new_edges.push(make_edge(
                                    graph,
                                    intern,
                                    type_sym,
                                    method_sym,
                                    EdgeKind::Owns,
                                    evidence,
                                    resolution,
                                    inp.file_id,
                                    m_line,
                                    "rust.impl.inherent_method",
                                    rule,
                                    scope,
                                    "inherent_impl_method_owned_by_type",
                                ));
                            }
                        }
                    }
                    ResolveOutcome::Unresolved {
                        rule,
                        reason,
                        candidates,
                    } => {
                        new_unresolved.push(make_unresolved(
                            graph,
                            intern,
                            impl_sym,
                            EdgeKind::Owns,
                            &hdr.target_path,
                            inp.file_id,
                            hdr.line,
                            "rust.impl.inherent_method",
                            rule,
                            reason,
                            candidates,
                        ));
                    }
                }
            } else {
                // Trait impl: `impl Trait for Type`
                let trait_path_str = hdr.trait_path.as_deref().unwrap_or("");
                let trait_outcome = idx.resolve_path(
                    &hdr.module_path,
                    trait_path_str,
                    false,
                    trait_path_str.is_empty(),
                    is_trait_kind,
                );

                // (a) Type --IMPLEMENTS--> Trait
                match (&type_outcome, &trait_outcome) {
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
                        let evidence = if *type_ev == EvidenceKind::Exact
                            && *trait_ev == EvidenceKind::Exact
                        {
                            EvidenceKind::Exact
                        } else {
                            EvidenceKind::Scoped
                        };
                        let resolution = if evidence == EvidenceKind::Exact {
                            ResolutionKind::DirectStatic
                        } else {
                            ResolutionKind::ScopedImport
                        };
                        let res_rule = if *trait_ev != EvidenceKind::Exact {
                            *trait_rule
                        } else if *type_ev != EvidenceKind::Exact {
                            *type_rule
                        } else {
                            *trait_rule
                        };
                        let scope = if *type_scope == AnalysisScope::Repository
                            || *trait_scope == AnalysisScope::Repository
                        {
                            AnalysisScope::Repository
                        } else {
                            AnalysisScope::Module
                        };
                        new_edges.push(make_edge(
                            graph,
                            intern,
                            *type_sym,
                            *trait_sym,
                            EdgeKind::Implements,
                            evidence,
                            resolution,
                            inp.file_id,
                            hdr.line,
                            "rust.impl.trait_for_type",
                            res_rule,
                            scope,
                            "type_implements_trait",
                        ));
                    }
                    (
                        ResolveOutcome::Resolved {
                            target: type_sym, ..
                        },
                        ResolveOutcome::Unresolved {
                            rule,
                            reason,
                            candidates,
                        },
                    ) => {
                        new_unresolved.push(make_unresolved(
                            graph,
                            intern,
                            *type_sym,
                            EdgeKind::Implements,
                            trait_path_str,
                            inp.file_id,
                            hdr.line,
                            "rust.impl.trait_for_type",
                            rule,
                            reason,
                            candidates.clone(),
                        ));
                    }
                    (
                        ResolveOutcome::Unresolved {
                            rule,
                            reason,
                            candidates,
                        },
                        ResolveOutcome::Resolved { .. },
                    ) => {
                        new_unresolved.push(make_unresolved(
                            graph,
                            intern,
                            impl_sym,
                            EdgeKind::Implements,
                            &hdr.target_path,
                            inp.file_id,
                            hdr.line,
                            "rust.impl.trait_for_type",
                            rule,
                            reason,
                            candidates.clone(),
                        ));
                    }
                    (
                        ResolveOutcome::Unresolved {
                            rule: t_rule,
                            reason: t_reason,
                            candidates: t_cands,
                        },
                        ResolveOutcome::Unresolved {
                            candidates: tr_cands,
                            ..
                        },
                    ) => {
                        let pair = format!(
                            "{} for {}",
                            if trait_path_str.is_empty() {
                                "<unknown>"
                            } else {
                                trait_path_str
                            },
                            if hdr.target_path.is_empty() {
                                "<non-nominal>"
                            } else {
                                &hdr.target_path
                            }
                        );
                        let mut cands = t_cands.clone();
                        cands.extend(tr_cands.iter().copied());
                        new_unresolved.push(make_unresolved(
                            graph,
                            intern,
                            impl_sym,
                            EdgeKind::Implements,
                            &pair,
                            inp.file_id,
                            hdr.line,
                            "rust.impl.trait_for_type",
                            t_rule,
                            t_reason,
                            cands,
                        ));
                    }
                }

                // (b) Type --OWNS--> TraitImplMethod
                if let ResolveOutcome::Resolved {
                    target: type_sym,
                    evidence,
                    resolution,
                    scope,
                    rule,
                } = &type_outcome
                {
                    if let Some(children) = idx.children_by_owner.get(&impl_sym) {
                        for &method_sym in children {
                            if idx.kinds[method_sym.0 as usize]
                                != SemanticSymbolKind::TraitImplMethod
                            {
                                continue;
                            }
                            let m_line = graph.table.symbols[method_sym.0 as usize]
                                .declaration_start
                                .max(1);
                            new_edges.push(make_edge(
                                graph,
                                intern,
                                *type_sym,
                                method_sym,
                                EdgeKind::Owns,
                                *evidence,
                                *resolution,
                                inp.file_id,
                                m_line,
                                "rust.impl.trait_method_owner",
                                rule,
                                *scope,
                                "trait_impl_method_owned_by_type",
                            ));
                        }
                    }
                }

                // (c) TraitImplMethod --IMPLEMENTS--> TraitMethod
                if let ResolveOutcome::Resolved {
                    target: trait_sym,
                    evidence: trait_ev,
                    resolution: trait_res,
                    scope: trait_scope,
                    rule: trait_rule,
                } = &trait_outcome
                {
                    let trait_name_str = graph
                        .table
                        .str(graph.table.symbols[trait_sym.0 as usize].name)
                        .to_string();
                    if let Some(children) = idx.children_by_owner.get(&impl_sym) {
                        for &method_sym in children {
                            if idx.kinds[method_sym.0 as usize]
                                != SemanticSymbolKind::TraitImplMethod
                            {
                                continue;
                            }
                            let m_sym = graph.table.symbols[method_sym.0 as usize];
                            let m_name = graph.table.str(m_sym.name).to_string();
                            let m_line = m_sym.declaration_start.max(1);
                            let decl_cands: Vec<SymbolId> = idx
                                .children_by_owner_name
                                .get(&(*trait_sym, m_name.clone()))
                                .map(|v| {
                                    v.iter()
                                        .copied()
                                        .filter(|sid| {
                                            idx.kinds[sid.0 as usize]
                                                == SemanticSymbolKind::TraitMethod
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            match decl_cands.len() {
                                1 => {
                                    new_edges.push(make_edge(
                                        graph,
                                        intern,
                                        method_sym,
                                        decl_cands[0],
                                        EdgeKind::Implements,
                                        *trait_ev,
                                        *trait_res,
                                        inp.file_id,
                                        m_line,
                                        "rust.impl.method_implements_trait_decl",
                                        trait_rule,
                                        *trait_scope,
                                        "impl_method_matches_trait_declaration",
                                    ));
                                }
                                0 => {
                                    let raw = format!("{trait_name_str}::{m_name}");
                                    new_unresolved.push(make_unresolved(
                                        graph,
                                        intern,
                                        method_sym,
                                        EdgeKind::Implements,
                                        &raw,
                                        inp.file_id,
                                        m_line,
                                        "rust.impl.method_implements_trait_decl",
                                        "rust.scope.unresolved",
                                        "trait_method_decl_not_found",
                                        Vec::new(),
                                    ));
                                }
                                _ => {
                                    let raw = format!("{trait_name_str}::{m_name}");
                                    new_unresolved.push(make_unresolved(
                                        graph,
                                        intern,
                                        method_sym,
                                        EdgeKind::Implements,
                                        &raw,
                                        inp.file_id,
                                        m_line,
                                        "rust.impl.method_implements_trait_decl",
                                        "rust.scope.ambiguous",
                                        "ambiguous_trait_method_decl",
                                        decl_cands,
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    graph.edges.extend(new_edges);
    graph.unresolved.extend(new_unresolved);
}
