#![allow(dead_code)]

pub mod codec;
pub mod edges;
pub mod extract_brace;
pub mod extract_c;
pub mod extract_indent;
pub mod extract_rust;
pub mod identity;
pub mod lang_ir;
pub mod query;
pub mod resolve_c;
pub mod resolve_dispatch;
pub mod resolve_generic;
pub mod resolve_rust;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_c_callbacks;
#[cfg(test)]
mod tests_c_structs;
#[cfg(test)]
mod tests_edges;
#[cfg(test)]
mod tests_multi_lang;
#[cfg(test)]
mod tests_rust_dispatch;
#[cfg(test)]
mod tests_rust_traits;
#[cfg(test)]
mod tests_surface;

#[allow(unused_imports)]
pub use codec::{
    check_compat, check_file_compat, decode, decode_graph, encode, encode_graph, load, load_graph,
    save_atomic, save_graph_atomic, CodecError, CompatibilityStatus, FileCompatibility, SEM_MAGIC,
    SEM_SCHEMA_VER, SEM_SCHEMA_VER_V1,
};
#[allow(unused_imports)]
pub use edges::*;
pub use identity::*;

use crate::graph::FxHashMap;
use crate::scan::{is_gitignored, is_skipped_dir, is_venv_dir, load_simple_gitignore};
use crate::security::{
    canonicalize_clean, is_git_internal_component, is_sensitive_secret_file, repo_rel_path,
};
use extract_brace::extract_brace_file;
use extract_c::{
    extract_c_file, CCallbackAssign, CCallbackRegCall, CFieldMeta, CFnPtrTypedefMeta,
    CFunctionMeta, CGlobalFnPtrMeta, CIncludeMeta, CIndirectCall,
};
use extract_indent::extract_indent_file;
use extract_rust::{
    extract_rust_file, extract_rust_symbols, RawCallSite, RawImplHeader, RawSymbol, RawUseImport,
};
use lang_ir::{detect_generic_lang, GenericFileFacts, GenericLang};
use resolve_c::{resolve_c_semantics, CFileResolutionInput};
use resolve_dispatch::resolve_calls_and_dispatch;
use resolve_generic::{resolve_generic_semantics, GenericFileResolutionInput};
use resolve_rust::{resolve_traits_and_impls, FileResolutionInput};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IncrementalStats {
    pub files_reused: usize,
    pub files_reparsed: usize,
    pub files_removed: usize,
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn is_c_rel_path(rel_path: &str) -> bool {
    rel_path.ends_with(".c") || rel_path.ends_with(".h")
}

fn extract_generic_file(rel_path: &str, content: &str, lang: GenericLang) -> GenericFileFacts {
    if lang.is_indent_or_end() {
        extract_indent_file(rel_path, content, lang)
    } else {
        extract_brace_file(rel_path, content, lang)
    }
}

fn collect_files_with_ext(
    canon_root: &Path,
    dir: &Path,
    ignored: &[String],
    include_c: bool,
    out: &mut Vec<(String, PathBuf)>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let local_ignored: Vec<String>;
    let eff_ignored: &[String] = if dir != canon_root && dir.join(".gitignore").is_file() {
        let mut merged = ignored.to_vec();
        let dir_rel = repo_rel_path(canon_root, dir).unwrap_or_default();
        for pat in load_simple_gitignore(dir) {
            if pat.contains('/') {
                merged.push(format!("{dir_rel}/{pat}"));
            } else {
                merged.push(pat);
            }
        }
        local_ignored = merged;
        &local_ignored
    } else {
        ignored
    };
    let has_ig = !eff_ignored.is_empty();
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if ft.is_dir() {
            if is_git_internal_component(name)
                || is_skipped_dir(name)
                || name.starts_with('.')
                || is_venv_dir(&p)
            {
                continue;
            }
            if has_ig {
                let rel_s = repo_rel_path(canon_root, &p).unwrap_or_default();
                if is_gitignored(eff_ignored, name, &rel_s) {
                    continue;
                }
            }
            subdirs.push(p);
        } else if ft.is_file() {
            let ext_ok = name.ends_with(".rs")
                || (include_c
                    && (name.ends_with(".c")
                        || name.ends_with(".h")
                        || detect_generic_lang(name).is_some()));
            if is_sensitive_secret_file(name) || !ext_ok {
                continue;
            }
            let rel_s = match repo_rel_path(canon_root, &p) {
                Some(r) => r,
                None => continue,
            };
            if has_ig && is_gitignored(eff_ignored, name, &rel_s) {
                continue;
            }
            out.push((rel_s, p));
        }
    }
    for sub in subdirs {
        collect_files_with_ext(canon_root, &sub, eff_ignored, include_c, out);
    }
}

fn collect_rs_files(
    canon_root: &Path,
    dir: &Path,
    ignored: &[String],
    out: &mut Vec<(String, PathBuf)>,
) {
    collect_files_with_ext(canon_root, dir, ignored, false, out);
}

fn collect_graph_files(
    canon_root: &Path,
    dir: &Path,
    ignored: &[String],
    out: &mut Vec<(String, PathBuf)>,
) {
    collect_files_with_ext(canon_root, dir, ignored, true, out);
}

struct FileEntry {
    rel_path: String,
    content_hash: u64,
    file_len: u64,
    raw_symbols: Vec<RawSymbol>,
}

fn assemble_table(repo_key: &str, mut entries: Vec<FileEntry>) -> SemanticSymbolTable {
    entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let mut strings: Vec<String> = Vec::new();
    let mut intern: FxHashMap<String, StringId> = FxHashMap::default();
    let mut intern_str = |s: &str| -> StringId {
        if let Some(&id) = intern.get(s) {
            return id;
        }
        let id = StringId(strings.len() as u32);
        strings.push(s.to_string());
        intern.insert(s.to_string(), id);
        id
    };

    let mut files: Vec<FileRecord> = Vec::with_capacity(entries.len());
    let mut symbols: Vec<SymbolIdentity> = Vec::new();
    let repo_id = RepoId(0);

    for (file_idx, entry) in entries.into_iter().enumerate() {
        let file_id = FileId(file_idx as u32);
        let rel_path_id = intern_str(&entry.rel_path);
        files.push(FileRecord {
            file_id,
            rel_path: rel_path_id,
            content_hash: entry.content_hash,
            file_len: entry.file_len,
        });

        let mut local_to_global: Vec<SymbolId> = Vec::with_capacity(entry.raw_symbols.len());
        let mut disambig: HashMap<(StringId, Option<SymbolId>, SemanticSymbolKind, StringId), u32> =
            HashMap::new();

        for raw in entry.raw_symbols {
            let module_path = intern_str(&raw.module_path);
            let name = intern_str(&raw.name);
            let owner = raw
                .owner_local
                .and_then(|ol| local_to_global.get(ol).copied());
            let counter = disambig
                .entry((module_path, owner, raw.kind, name))
                .or_insert(0);
            let disambiguator = *counter;
            *counter += 1;

            let sid = SymbolId(symbols.len() as u32);
            local_to_global.push(sid);
            symbols.push(SymbolIdentity {
                repo_id,
                file_id,
                module_path,
                owner,
                name,
                kind: raw.kind,
                declaration_start: raw.declaration_start,
                disambiguator,
                flags: raw.flags,
            });
        }
    }

    SemanticSymbolTable {
        schema_version: SEM_SCHEMA_VER_V1,
        repo_key: repo_key.to_string(),
        strings,
        files,
        symbols,
    }
}

pub fn build_full(root: &Path, repo_key: &str) -> Result<SemanticSymbolTable, io::Error> {
    let canon_root = canonicalize_clean(root)?;
    let ignored = load_simple_gitignore(&canon_root);
    let mut discovered = Vec::new();
    collect_rs_files(&canon_root, &canon_root, &ignored, &mut discovered);
    discovered.sort_by(|a, b| a.0.cmp(&b.0));

    let mut entries = Vec::with_capacity(discovered.len());
    for (rel_path, abs_path) in discovered {
        let bytes = fs::read(&abs_path)?;
        let file_len = bytes.len() as u64;
        let content_hash = fnv1a_64(&bytes);
        let content = String::from_utf8_lossy(&bytes);
        let raw_symbols = extract_rust_symbols(&rel_path, &content);
        entries.push(FileEntry {
            rel_path,
            content_hash,
            file_len,
            raw_symbols,
        });
    }

    Ok(assemble_table(repo_key, entries))
}

fn reconstruct_raw_symbols(prev: &SemanticSymbolTable, sym_indices: &[usize]) -> Vec<RawSymbol> {
    let mut global_to_local: HashMap<SymbolId, usize> = HashMap::with_capacity(sym_indices.len());
    for (local_idx, &global_idx) in sym_indices.iter().enumerate() {
        global_to_local.insert(SymbolId(global_idx as u32), local_idx);
    }
    let mut out = Vec::with_capacity(sym_indices.len());
    for &global_idx in sym_indices {
        let sym = &prev.symbols[global_idx];
        let owner_local = sym.owner.and_then(|oid| global_to_local.get(&oid).copied());
        out.push(RawSymbol {
            module_path: prev.str(sym.module_path).to_string(),
            owner_local,
            name: prev.str(sym.name).to_string(),
            kind: sym.kind,
            declaration_start: sym.declaration_start,
            flags: sym.flags,
        });
    }
    out
}

pub fn update_incremental(
    root: &Path,
    prev: &SemanticSymbolTable,
) -> Result<(SemanticSymbolTable, IncrementalStats), io::Error> {
    let canon_root = canonicalize_clean(root)?;
    let ignored = load_simple_gitignore(&canon_root);
    let mut discovered = Vec::new();
    collect_rs_files(&canon_root, &canon_root, &ignored, &mut discovered);
    discovered.sort_by(|a, b| a.0.cmp(&b.0));

    let mut prev_files: FxHashMap<&str, FileRecord> = FxHashMap::default();
    for f in &prev.files {
        prev_files.insert(prev.str(f.rel_path), *f);
    }
    let mut syms_by_file: FxHashMap<FileId, Vec<usize>> = FxHashMap::default();
    for (i, sym) in prev.symbols.iter().enumerate() {
        syms_by_file.entry(sym.file_id).or_default().push(i);
    }

    let mut stats = IncrementalStats {
        files_reused: 0,
        files_reparsed: 0,
        files_removed: 0,
    };
    let mut seen_prev: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut entries = Vec::with_capacity(discovered.len());

    for (rel_path, abs_path) in discovered {
        let bytes = fs::read(&abs_path)?;
        let file_len = bytes.len() as u64;
        let content_hash = fnv1a_64(&bytes);

        if let Some((prev_key, prev_rec)) = prev_files.get_key_value(rel_path.as_str()) {
            seen_prev.insert(*prev_key);
            if prev_rec.file_len == file_len && prev_rec.content_hash == content_hash {
                let raw_symbols = syms_by_file
                    .get(&prev_rec.file_id)
                    .map(|idxs| reconstruct_raw_symbols(prev, idxs))
                    .unwrap_or_default();
                stats.files_reused += 1;
                entries.push(FileEntry {
                    rel_path,
                    content_hash,
                    file_len,
                    raw_symbols,
                });
                continue;
            }
        }

        let content = String::from_utf8_lossy(&bytes);
        let raw_symbols = extract_rust_symbols(&rel_path, &content);
        stats.files_reparsed += 1;
        entries.push(FileEntry {
            rel_path,
            content_hash,
            file_len,
            raw_symbols,
        });
    }

    stats.files_removed = prev_files.len().saturating_sub(seen_prev.len());
    let table = assemble_table(&prev.repo_key, entries);
    Ok((table, stats))
}

struct FileGraphEntry {
    rel_path: String,
    content_hash: u64,
    file_len: u64,
    raw_symbols: Vec<RawSymbol>,
    imports: Vec<RawUseImport>,
    impl_headers: Vec<RawImplHeader>,
    call_sites: Vec<RawCallSite>,
    is_c: bool,
    c_includes: Vec<CIncludeMeta>,
    c_fn_ptr_typedefs: Vec<CFnPtrTypedefMeta>,
    c_fields: Vec<CFieldMeta>,
    c_global_fn_ptrs: Vec<CGlobalFnPtrMeta>,
    c_functions: Vec<CFunctionMeta>,
    c_callback_assigns: Vec<CCallbackAssign>,
    c_callback_regs: Vec<CCallbackRegCall>,
    c_indirect_calls: Vec<CIndirectCall>,
    c_global_struct_vars: Vec<(String, String)>,
    generic: Option<GenericFileFacts>,
}

struct FileMeta {
    file_id: FileId,
    rel_path: String,
    local_to_global: Vec<SymbolId>,
    imports: Vec<RawUseImport>,
    impl_headers: Vec<RawImplHeader>,
    call_sites: Vec<RawCallSite>,
    is_c: bool,
    c_includes: Vec<CIncludeMeta>,
    c_fn_ptr_typedefs: Vec<CFnPtrTypedefMeta>,
    c_fields: Vec<CFieldMeta>,
    c_global_fn_ptrs: Vec<CGlobalFnPtrMeta>,
    c_functions: Vec<CFunctionMeta>,
    c_callback_assigns: Vec<CCallbackAssign>,
    c_callback_regs: Vec<CCallbackRegCall>,
    c_indirect_calls: Vec<CIndirectCall>,
    c_global_struct_vars: Vec<(String, String)>,
    generic: Option<GenericFileFacts>,
}

fn assemble_table_with_maps(
    repo_key: &str,
    mut entries: Vec<FileGraphEntry>,
) -> (
    SemanticSymbolTable,
    FxHashMap<String, StringId>,
    Vec<FileMeta>,
) {
    entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));

    let mut strings: Vec<String> = Vec::new();
    let mut intern: FxHashMap<String, StringId> = FxHashMap::default();
    let mut intern_str = |s: &str| -> StringId {
        if let Some(&id) = intern.get(s) {
            return id;
        }
        let id = StringId(strings.len() as u32);
        strings.push(s.to_string());
        intern.insert(s.to_string(), id);
        id
    };

    let mut files: Vec<FileRecord> = Vec::with_capacity(entries.len());
    let mut symbols: Vec<SymbolIdentity> = Vec::new();
    let mut file_meta = Vec::with_capacity(entries.len());
    let repo_id = RepoId(0);

    for (file_idx, entry) in entries.into_iter().enumerate() {
        let file_id = FileId(file_idx as u32);
        let rel_path_id = intern_str(&entry.rel_path);
        files.push(FileRecord {
            file_id,
            rel_path: rel_path_id,
            content_hash: entry.content_hash,
            file_len: entry.file_len,
        });

        let mut local_to_global: Vec<SymbolId> = Vec::with_capacity(entry.raw_symbols.len());
        let mut disambig: HashMap<(StringId, Option<SymbolId>, SemanticSymbolKind, StringId), u32> =
            HashMap::new();

        for raw in entry.raw_symbols {
            let module_path = intern_str(&raw.module_path);
            let name = intern_str(&raw.name);
            let owner = raw
                .owner_local
                .and_then(|ol| local_to_global.get(ol).copied());
            let counter = disambig
                .entry((module_path, owner, raw.kind, name))
                .or_insert(0);
            let disambiguator = *counter;
            *counter += 1;

            let sid = SymbolId(symbols.len() as u32);
            local_to_global.push(sid);
            symbols.push(SymbolIdentity {
                repo_id,
                file_id,
                module_path,
                owner,
                name,
                kind: raw.kind,
                declaration_start: raw.declaration_start,
                disambiguator,
                flags: raw.flags,
            });
        }

        file_meta.push(FileMeta {
            file_id,
            rel_path: entry.rel_path,
            local_to_global,
            imports: entry.imports,
            impl_headers: entry.impl_headers,
            call_sites: entry.call_sites,
            is_c: entry.is_c,
            c_includes: entry.c_includes,
            c_fn_ptr_typedefs: entry.c_fn_ptr_typedefs,
            c_fields: entry.c_fields,
            c_global_fn_ptrs: entry.c_global_fn_ptrs,
            c_functions: entry.c_functions,
            c_callback_assigns: entry.c_callback_assigns,
            c_callback_regs: entry.c_callback_regs,
            c_indirect_calls: entry.c_indirect_calls,
            c_global_struct_vars: entry.c_global_struct_vars,
            generic: entry.generic,
        });
    }

    let table = SemanticSymbolTable {
        schema_version: SEM_SCHEMA_VER,
        repo_key: repo_key.to_string(),
        strings,
        files,
        symbols,
    };
    (table, intern, file_meta)
}

fn build_graph_from_entries(repo_key: &str, entries: Vec<FileGraphEntry>) -> SemanticGraph {
    let (table, mut intern, file_meta) = assemble_table_with_maps(repo_key, entries);
    let mut graph = SemanticGraph {
        table,
        edges: Vec::new(),
        unresolved: Vec::new(),
        cached_rust_meta: Vec::new(),
        cached_c_meta: Vec::new(),
        cached_generic_meta: Vec::new(),
    };

    let c_file_ids: std::collections::HashSet<FileId> = file_meta
        .iter()
        .filter(|m| m.is_c)
        .map(|m| m.file_id)
        .collect();
    let generic_file_ids: std::collections::HashSet<FileId> = file_meta
        .iter()
        .filter(|m| m.generic.is_some())
        .map(|m| m.file_id)
        .collect();

    let n_sym = graph.table.symbols.len();
    for idx in 0..n_sym {
        let sym = graph.table.symbols[idx];
        if c_file_ids.contains(&sym.file_id) || generic_file_ids.contains(&sym.file_id) {
            continue;
        }
        let Some(owner_id) = sym.owner else {
            continue;
        };
        let Some(owner_sym) = graph.table.symbol(owner_id) else {
            continue;
        };

        let (relation, ext_rule, res_rule, reason) = match owner_sym.kind {
            SemanticSymbolKind::Module => (
                EdgeKind::Defines,
                "rust.scope.defines",
                "syntactic.lexical_owner",
                "module_defines_symbol",
            ),
            SemanticSymbolKind::Struct
            | SemanticSymbolKind::Enum
            | SemanticSymbolKind::Trait
            | SemanticSymbolKind::Impl
            | SemanticSymbolKind::TraitImpl => (
                EdgeKind::Owns,
                "rust.scope.owns",
                "syntactic.lexical_owner",
                "owner_contains_member",
            ),
            _ => continue,
        };

        let extraction_rule = graph.intern_with_map(&mut intern, ext_rule);
        let resolution_rule = graph.intern_with_map(&mut intern, res_rule);
        let reason_id = graph.intern_with_map(&mut intern, reason);
        let line = sym.declaration_start.max(1);

        graph.edges.push(SemanticEdge {
            source: owner_id,
            target: SymbolId(idx as u32),
            relation,
            evidence: EvidenceKind::Exact,
            resolution: ResolutionKind::SyntacticFact,
            provenance: Provenance {
                location: SourceLocation {
                    file_id: sym.file_id,
                    line,
                    end_line: line,
                },
                extraction_rule,
                resolution_rule,
                scope: AnalysisScope::File,
                reason: reason_id,
                schema_version: SEM_SCHEMA_VER,
                alternative_targets: Vec::new(),
            },
        });
    }

    let inputs: Vec<FileResolutionInput<'_>> = file_meta
        .iter()
        .filter(|m| !m.is_c && m.generic.is_none())
        .map(|m| FileResolutionInput {
            file_id: m.file_id,
            local_to_global: m.local_to_global.as_slice(),
            imports: m.imports.as_slice(),
            impl_headers: m.impl_headers.as_slice(),
            call_sites: m.call_sites.as_slice(),
        })
        .collect();
    resolve_traits_and_impls(&mut graph, &mut intern, &inputs);
    resolve_calls_and_dispatch(&mut graph, &mut intern, &inputs);

    let g_inputs: Vec<GenericFileResolutionInput<'_>> = file_meta
        .iter()
        .filter_map(|m| {
            let gf = m.generic.as_ref()?;
            Some(GenericFileResolutionInput {
                file_id: m.file_id,
                rel_path: m.rel_path.as_str(),
                _lang: gf.lang,
                local_to_global: m.local_to_global.as_slice(),
                imports: gf.imports.as_slice(),
                inherits: gf.inherits.as_slice(),
                type_bindings: gf.type_bindings.as_slice(),
                calls: gf.calls.as_slice(),
            })
        })
        .collect();
    resolve_generic_semantics(&mut graph, &mut intern, &g_inputs);

    let c_inputs: Vec<CFileResolutionInput<'_>> = file_meta
        .iter()
        .filter(|m| m.is_c)
        .map(|m| CFileResolutionInput {
            file_id: m.file_id,
            rel_path: m.rel_path.as_str(),
            local_to_global: m.local_to_global.as_slice(),
            includes: m.c_includes.as_slice(),
            fn_ptr_typedefs: m.c_fn_ptr_typedefs.as_slice(),
            fields: m.c_fields.as_slice(),
            global_fn_ptrs: m.c_global_fn_ptrs.as_slice(),
            functions: m.c_functions.as_slice(),
            callback_assigns: m.c_callback_assigns.as_slice(),
            callback_regs: m.c_callback_regs.as_slice(),
            indirect_calls: m.c_indirect_calls.as_slice(),
        })
        .collect();
    let _resolved_c = resolve_c_semantics(&mut graph, &mut intern, &c_inputs);

    for m in file_meta {
        if m.is_c {
            graph.cached_c_meta.push(edges::CachedCFileMeta {
                rel_path: m.rel_path,
                includes: m.c_includes,
                fn_ptr_typedefs: m.c_fn_ptr_typedefs,
                fields: m.c_fields,
                global_fn_ptrs: m.c_global_fn_ptrs,
                functions: m.c_functions,
                callback_assigns: m.c_callback_assigns,
                callback_regs: m.c_callback_regs,
                indirect_calls: m.c_indirect_calls,
                global_struct_vars: m.c_global_struct_vars,
            });
        } else if let Some(gf) = m.generic {
            graph
                .cached_generic_meta
                .push(edges::CachedGenericFileMeta {
                    rel_path: m.rel_path,
                    lang: gf.lang,
                    imports: gf.imports,
                    inherits: gf.inherits,
                    type_bindings: gf.type_bindings,
                    calls: gf.calls,
                });
        } else {
            graph.cached_rust_meta.push(edges::CachedRustFileMeta {
                rel_path: m.rel_path,
                imports: m.imports,
                impl_headers: m.impl_headers,
                call_sites: m.call_sites,
            });
        }
    }

    graph.canonicalize();
    debug_assert!(
        graph.validate().is_ok(),
        "semantic graph validation failed: {:?}",
        graph.validate().err()
    );
    graph
}

pub fn build_graph_full(root: &Path, repo_key: &str) -> Result<SemanticGraph, io::Error> {
    let canon_root = canonicalize_clean(root)?;
    let ignored = load_simple_gitignore(&canon_root);
    let mut discovered = Vec::new();
    collect_graph_files(&canon_root, &canon_root, &ignored, &mut discovered);
    discovered.sort_by(|a, b| a.0.cmp(&b.0));

    let mut entries = Vec::with_capacity(discovered.len());
    for (rel_path, abs_path) in discovered {
        let bytes = fs::read(&abs_path)?;
        let file_len = bytes.len() as u64;
        let content_hash = fnv1a_64(&bytes);
        let content = String::from_utf8_lossy(&bytes);
        if is_c_rel_path(&rel_path) {
            let parsed = extract_c_file(&rel_path, &content);
            entries.push(FileGraphEntry {
                rel_path,
                content_hash,
                file_len,
                raw_symbols: parsed.symbols,
                imports: Vec::new(),
                impl_headers: Vec::new(),
                call_sites: Vec::new(),
                is_c: true,
                c_includes: parsed.includes,
                c_fn_ptr_typedefs: parsed.fn_ptr_typedefs,
                c_fields: parsed.fields,
                c_global_fn_ptrs: parsed.global_fn_ptrs,
                c_functions: parsed.functions,
                c_callback_assigns: parsed.callback_assigns,
                c_callback_regs: parsed.callback_regs,
                c_indirect_calls: parsed.indirect_calls,
                c_global_struct_vars: parsed.global_struct_vars,
                generic: None,
            });
        } else if let Some(glang) = detect_generic_lang(&rel_path) {
            let parsed = extract_generic_file(&rel_path, &content, glang);
            let raw_symbols = parsed.symbols.clone();
            entries.push(FileGraphEntry {
                rel_path,
                content_hash,
                file_len,
                raw_symbols,
                imports: Vec::new(),
                impl_headers: Vec::new(),
                call_sites: Vec::new(),
                is_c: false,
                c_includes: Vec::new(),
                c_fn_ptr_typedefs: Vec::new(),
                c_fields: Vec::new(),
                c_global_fn_ptrs: Vec::new(),
                c_functions: Vec::new(),
                c_callback_assigns: Vec::new(),
                c_callback_regs: Vec::new(),
                c_indirect_calls: Vec::new(),
                c_global_struct_vars: Vec::new(),
                generic: Some(parsed),
            });
        } else {
            let parsed = extract_rust_file(&rel_path, &content);
            entries.push(FileGraphEntry {
                rel_path,
                content_hash,
                file_len,
                raw_symbols: parsed.symbols,
                imports: parsed.imports,
                impl_headers: parsed.impl_headers,
                call_sites: parsed.call_sites,
                is_c: false,
                c_includes: Vec::new(),
                c_fn_ptr_typedefs: Vec::new(),
                c_fields: Vec::new(),
                c_global_fn_ptrs: Vec::new(),
                c_functions: Vec::new(),
                c_callback_assigns: Vec::new(),
                c_callback_regs: Vec::new(),
                c_indirect_calls: Vec::new(),
                c_global_struct_vars: Vec::new(),
                generic: None,
            });
        }
    }

    Ok(build_graph_from_entries(repo_key, entries))
}

pub fn update_graph_incremental(
    root: &Path,
    prev: &SemanticGraph,
) -> Result<(SemanticGraph, IncrementalStats), io::Error> {
    let canon_root = canonicalize_clean(root)?;
    let ignored = load_simple_gitignore(&canon_root);
    let mut discovered = Vec::new();
    collect_graph_files(&canon_root, &canon_root, &ignored, &mut discovered);
    discovered.sort_by(|a, b| a.0.cmp(&b.0));

    let mut prev_files: FxHashMap<&str, FileRecord> = FxHashMap::default();
    for f in &prev.table.files {
        prev_files.insert(prev.table.str(f.rel_path), *f);
    }
    let mut syms_by_file: FxHashMap<FileId, Vec<usize>> = FxHashMap::default();
    for (i, sym) in prev.table.symbols.iter().enumerate() {
        syms_by_file.entry(sym.file_id).or_default().push(i);
    }
    let mut cached_meta: FxHashMap<&str, &edges::CachedRustFileMeta> = FxHashMap::default();
    for m in &prev.cached_rust_meta {
        cached_meta.insert(m.rel_path.as_str(), m);
    }
    let mut cached_c: FxHashMap<&str, &edges::CachedCFileMeta> = FxHashMap::default();
    for m in &prev.cached_c_meta {
        cached_c.insert(m.rel_path.as_str(), m);
    }
    let mut cached_generic: FxHashMap<&str, &edges::CachedGenericFileMeta> = FxHashMap::default();
    for m in &prev.cached_generic_meta {
        cached_generic.insert(m.rel_path.as_str(), m);
    }

    let mut stats = IncrementalStats {
        files_reused: 0,
        files_reparsed: 0,
        files_removed: 0,
    };
    let mut seen_prev: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut entries = Vec::with_capacity(discovered.len());

    for (rel_path, abs_path) in discovered {
        let bytes = fs::read(&abs_path)?;
        let file_len = bytes.len() as u64;
        let content_hash = fnv1a_64(&bytes);
        let is_c = is_c_rel_path(&rel_path);
        let glang = if is_c {
            None
        } else {
            detect_generic_lang(&rel_path)
        };

        if let Some((prev_key, prev_rec)) = prev_files.get_key_value(rel_path.as_str()) {
            seen_prev.insert(*prev_key);
            if prev_rec.file_len == file_len && prev_rec.content_hash == content_hash {
                let raw_symbols = syms_by_file
                    .get(&prev_rec.file_id)
                    .map(|idxs| reconstruct_raw_symbols(&prev.table, idxs))
                    .unwrap_or_default();
                if is_c {
                    let (
                        c_includes,
                        c_fn_ptr_typedefs,
                        c_fields,
                        c_global_fn_ptrs,
                        c_functions,
                        c_callback_assigns,
                        c_callback_regs,
                        c_indirect_calls,
                        c_global_struct_vars,
                    ) = if let Some(cm) = cached_c.get(rel_path.as_str()) {
                        (
                            cm.includes.clone(),
                            cm.fn_ptr_typedefs.clone(),
                            cm.fields.clone(),
                            cm.global_fn_ptrs.clone(),
                            cm.functions.clone(),
                            cm.callback_assigns.clone(),
                            cm.callback_regs.clone(),
                            cm.indirect_calls.clone(),
                            cm.global_struct_vars.clone(),
                        )
                    } else {
                        let content = String::from_utf8_lossy(&bytes);
                        let meta = extract_c_file(&rel_path, &content);
                        (
                            meta.includes,
                            meta.fn_ptr_typedefs,
                            meta.fields,
                            meta.global_fn_ptrs,
                            meta.functions,
                            meta.callback_assigns,
                            meta.callback_regs,
                            meta.indirect_calls,
                            meta.global_struct_vars,
                        )
                    };
                    stats.files_reused += 1;
                    entries.push(FileGraphEntry {
                        rel_path,
                        content_hash,
                        file_len,
                        raw_symbols,
                        imports: Vec::new(),
                        impl_headers: Vec::new(),
                        call_sites: Vec::new(),
                        is_c: true,
                        c_includes,
                        c_fn_ptr_typedefs,
                        c_fields,
                        c_global_fn_ptrs,
                        c_functions,
                        c_callback_assigns,
                        c_callback_regs,
                        c_indirect_calls,
                        c_global_struct_vars,
                        generic: None,
                    });
                    continue;
                } else if let Some(lang) = glang {
                    let gf = if let Some(cm) = cached_generic.get(rel_path.as_str()) {
                        GenericFileFacts {
                            lang: cm.lang,
                            symbols: raw_symbols.clone(),
                            imports: cm.imports.clone(),
                            inherits: cm.inherits.clone(),
                            type_bindings: cm.type_bindings.clone(),
                            calls: cm.calls.clone(),
                        }
                    } else {
                        let content = String::from_utf8_lossy(&bytes);
                        extract_generic_file(&rel_path, &content, lang)
                    };
                    let syms = gf.symbols.clone();
                    stats.files_reused += 1;
                    entries.push(FileGraphEntry {
                        rel_path,
                        content_hash,
                        file_len,
                        raw_symbols: syms,
                        imports: Vec::new(),
                        impl_headers: Vec::new(),
                        call_sites: Vec::new(),
                        is_c: false,
                        c_includes: Vec::new(),
                        c_fn_ptr_typedefs: Vec::new(),
                        c_fields: Vec::new(),
                        c_global_fn_ptrs: Vec::new(),
                        c_functions: Vec::new(),
                        c_callback_assigns: Vec::new(),
                        c_callback_regs: Vec::new(),
                        c_indirect_calls: Vec::new(),
                        c_global_struct_vars: Vec::new(),
                        generic: Some(gf),
                    });
                    continue;
                } else {
                    let (imports, impl_headers, call_sites) =
                        if let Some(cm) = cached_meta.get(rel_path.as_str()) {
                            (
                                cm.imports.clone(),
                                cm.impl_headers.clone(),
                                cm.call_sites.clone(),
                            )
                        } else {
                            let content = String::from_utf8_lossy(&bytes);
                            let meta = extract_rust_file(&rel_path, &content);
                            (meta.imports, meta.impl_headers, meta.call_sites)
                        };
                    stats.files_reused += 1;
                    entries.push(FileGraphEntry {
                        rel_path,
                        content_hash,
                        file_len,
                        raw_symbols,
                        imports,
                        impl_headers,
                        call_sites,
                        is_c: false,
                        c_includes: Vec::new(),
                        c_fn_ptr_typedefs: Vec::new(),
                        c_fields: Vec::new(),
                        c_global_fn_ptrs: Vec::new(),
                        c_functions: Vec::new(),
                        c_callback_assigns: Vec::new(),
                        c_callback_regs: Vec::new(),
                        c_indirect_calls: Vec::new(),
                        c_global_struct_vars: Vec::new(),
                        generic: None,
                    });
                    continue;
                }
            }
        }

        let content = String::from_utf8_lossy(&bytes);
        if is_c {
            let parsed = extract_c_file(&rel_path, &content);
            stats.files_reparsed += 1;
            entries.push(FileGraphEntry {
                rel_path,
                content_hash,
                file_len,
                raw_symbols: parsed.symbols,
                imports: Vec::new(),
                impl_headers: Vec::new(),
                call_sites: Vec::new(),
                is_c: true,
                c_includes: parsed.includes,
                c_fn_ptr_typedefs: parsed.fn_ptr_typedefs,
                c_fields: parsed.fields,
                c_global_fn_ptrs: parsed.global_fn_ptrs,
                c_functions: parsed.functions,
                c_callback_assigns: parsed.callback_assigns,
                c_callback_regs: parsed.callback_regs,
                c_indirect_calls: parsed.indirect_calls,
                c_global_struct_vars: parsed.global_struct_vars,
                generic: None,
            });
        } else if let Some(lang) = glang {
            let parsed = extract_generic_file(&rel_path, &content, lang);
            let raw_symbols = parsed.symbols.clone();
            stats.files_reparsed += 1;
            entries.push(FileGraphEntry {
                rel_path,
                content_hash,
                file_len,
                raw_symbols,
                imports: Vec::new(),
                impl_headers: Vec::new(),
                call_sites: Vec::new(),
                is_c: false,
                c_includes: Vec::new(),
                c_fn_ptr_typedefs: Vec::new(),
                c_fields: Vec::new(),
                c_global_fn_ptrs: Vec::new(),
                c_functions: Vec::new(),
                c_callback_assigns: Vec::new(),
                c_callback_regs: Vec::new(),
                c_indirect_calls: Vec::new(),
                c_global_struct_vars: Vec::new(),
                generic: Some(parsed),
            });
        } else {
            let parsed = extract_rust_file(&rel_path, &content);
            stats.files_reparsed += 1;
            entries.push(FileGraphEntry {
                rel_path,
                content_hash,
                file_len,
                raw_symbols: parsed.symbols,
                imports: parsed.imports,
                impl_headers: parsed.impl_headers,
                call_sites: parsed.call_sites,
                is_c: false,
                c_includes: Vec::new(),
                c_fn_ptr_typedefs: Vec::new(),
                c_fields: Vec::new(),
                c_global_fn_ptrs: Vec::new(),
                c_functions: Vec::new(),
                c_callback_assigns: Vec::new(),
                c_callback_regs: Vec::new(),
                c_indirect_calls: Vec::new(),
                c_global_struct_vars: Vec::new(),
                generic: None,
            });
        }
    }

    stats.files_removed = prev_files.len().saturating_sub(seen_prev.len());
    Ok((
        build_graph_from_entries(&prev.table.repo_key, entries),
        stats,
    ))
}
