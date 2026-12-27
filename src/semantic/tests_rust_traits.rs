use super::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

static TMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempRepo {
    root: PathBuf,
}

impl TempRepo {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("zincos_f3_{tag}_{pid}_{id}"));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("create temp repo");
        Self { root }
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(full, content).expect("write temp file");
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn find_sym(
    graph: &SemanticGraph,
    name: &str,
    kind: SemanticSymbolKind,
    mod_contains: Option<&str>,
) -> SymbolId {
    let matches: Vec<SymbolId> = graph
        .table
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            s.kind == kind
                && graph.table.str(s.name) == name
                && mod_contains.is_none_or(|sub| graph.table.str(s.module_path).contains(sub))
        })
        .map(|(i, _)| SymbolId(i as u32))
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected exactly 1 symbol ({name}, {kind:?}, mod~={mod_contains:?}), found {}",
        matches.len()
    );
    matches[0]
}

fn find_owned_method(
    graph: &SemanticGraph,
    owner_name: &str,
    owner_kind: SemanticSymbolKind,
    method_name: &str,
    method_kind: SemanticSymbolKind,
) -> SymbolId {
    let matches: Vec<SymbolId> = graph
        .table
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            s.kind == method_kind
                && graph.table.str(s.name) == method_name
                && s.owner.is_some_and(|oid| {
                    graph.table.symbol(oid).is_some_and(|o| {
                        o.kind == owner_kind && graph.table.str(o.name) == owner_name
                    })
                })
        })
        .map(|(i, _)| SymbolId(i as u32))
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected 1 method {owner_name}::{method_name} ({method_kind:?}), found {}",
        matches.len()
    );
    matches[0]
}

fn has_edge(
    graph: &SemanticGraph,
    source: SymbolId,
    target: SymbolId,
    relation: EdgeKind,
) -> Option<&SemanticEdge> {
    graph
        .edges
        .iter()
        .find(|e| e.source == source && e.target == target && e.relation == relation)
}

fn sym_file_rel(graph: &SemanticGraph, sid: SymbolId) -> &str {
    let fid = graph.table.symbols[sid.0 as usize].file_id;
    graph
        .table
        .files
        .iter()
        .find(|f| f.file_id == fid)
        .map(|f| graph.table.str(f.rel_path))
        .unwrap_or("")
}

fn edge_file_rel<'a>(graph: &'a SemanticGraph, edge: &SemanticEdge) -> &'a str {
    let fid = edge.provenance.location.file_id;
    graph
        .table
        .files
        .iter()
        .find(|f| f.file_id == fid)
        .map(|f| graph.table.str(f.rel_path))
        .unwrap_or("")
}

fn p50_ms(samples: &mut [f64]) -> f64 {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    samples[samples.len() / 2]
}

#[test]
fn f3_pos_decoder_h264_vp9_and_methods() {
    let repo = TempRepo::new("decoder_h264_vp9");
    repo.write(
        "src/lib.rs",
        "pub trait Decoder {\n    fn decode(&self, data: &[u8]) -> usize;\n}\n\npub struct H264;\npub struct Vp9;\n\nimpl Decoder for H264 {\n    fn decode(&self, data: &[u8]) -> usize {\n        data.len()\n    }\n}\n\nimpl Decoder for Vp9 {\n    fn decode(&self, data: &[u8]) -> usize {\n        data.len() + 1\n    }\n}\n",
    );

    let g = build_graph_full(repo.path(), "f3-pos-dec").expect("build");
    g.validate().expect("valid graph");

    let decoder = find_sym(&g, "Decoder", SemanticSymbolKind::Trait, None);
    let h264 = find_sym(&g, "H264", SemanticSymbolKind::Struct, None);
    let vp9 = find_sym(&g, "Vp9", SemanticSymbolKind::Struct, None);
    let trait_decode = find_owned_method(
        &g,
        "Decoder",
        SemanticSymbolKind::Trait,
        "decode",
        SemanticSymbolKind::TraitMethod,
    );
    let h264_decode = find_owned_method(
        &g,
        "<H264 as Decoder>",
        SemanticSymbolKind::TraitImpl,
        "decode",
        SemanticSymbolKind::TraitImplMethod,
    );
    let vp9_decode = find_owned_method(
        &g,
        "<Vp9 as Decoder>",
        SemanticSymbolKind::TraitImpl,
        "decode",
        SemanticSymbolKind::TraitImplMethod,
    );

    // Type --IMPLEMENTS--> Trait
    let e_h264 =
        has_edge(&g, h264, decoder, EdgeKind::Implements).expect("H264 IMPLEMENTS Decoder");
    assert_eq!(e_h264.evidence, EvidenceKind::Exact);
    assert_eq!(edge_file_rel(&g, e_h264), "src/lib.rs");
    assert_eq!(e_h264.provenance.location.line, 8);

    let e_vp9 = has_edge(&g, vp9, decoder, EdgeKind::Implements).expect("Vp9 IMPLEMENTS Decoder");
    assert_eq!(e_vp9.evidence, EvidenceKind::Exact);
    assert_eq!(edge_file_rel(&g, e_vp9), "src/lib.rs");
    assert_eq!(e_vp9.provenance.location.line, 14);

    // OWNS: trait -> method, type -> impl_method
    assert!(has_edge(&g, decoder, trait_decode, EdgeKind::Owns).is_some());
    assert!(has_edge(&g, h264, h264_decode, EdgeKind::Owns).is_some());
    assert!(has_edge(&g, vp9, vp9_decode, EdgeKind::Owns).is_some());

    // impl_method --IMPLEMENTS--> trait_method
    let em_h264 = has_edge(&g, h264_decode, trait_decode, EdgeKind::Implements)
        .expect("H264::decode -> Decoder::decode");
    assert_eq!(em_h264.evidence, EvidenceKind::Exact);
    assert_eq!(em_h264.provenance.location.line, 9);

    let em_vp9 = has_edge(&g, vp9_decode, trait_decode, EdgeKind::Implements)
        .expect("Vp9::decode -> Decoder::decode");
    assert_eq!(em_vp9.evidence, EvidenceKind::Exact);
    assert_eq!(em_vp9.provenance.location.line, 15);
}

#[test]
fn f3_pos_default_method_not_fabricated() {
    let repo = TempRepo::new("default_method");
    repo.write(
        "src/lib.rs",
        "pub trait Codec {\n    fn name(&self) -> &'static str { \"codec\" }\n    fn decode(&self);\n}\n\npub struct Dummy;\n\nimpl Codec for Dummy {\n    fn decode(&self) {}\n}\n",
    );

    let g = build_graph_full(repo.path(), "f3-default").expect("build");
    g.validate().expect("valid graph");

    let codec = find_sym(&g, "Codec", SemanticSymbolKind::Trait, None);
    let dummy = find_sym(&g, "Dummy", SemanticSymbolKind::Struct, None);
    let codec_decode = find_owned_method(
        &g,
        "Codec",
        SemanticSymbolKind::Trait,
        "decode",
        SemanticSymbolKind::TraitMethod,
    );
    let dummy_decode = find_owned_method(
        &g,
        "<Dummy as Codec>",
        SemanticSymbolKind::TraitImpl,
        "decode",
        SemanticSymbolKind::TraitImplMethod,
    );

    assert!(has_edge(&g, dummy, codec, EdgeKind::Implements).is_some());
    assert!(has_edge(&g, dummy_decode, codec_decode, EdgeKind::Implements).is_some());

    // Ensure no fabricated `Dummy::name` TraitImplMethod exists.
    let fabricated_name =
        g.table.symbols.iter().any(|s| {
            s.kind == SemanticSymbolKind::TraitImplMethod && g.table.str(s.name) == "name"
        });
    assert!(
        !fabricated_name,
        "default trait method `name` must not be fabricated on Dummy"
    );
}

#[test]
fn f3_pos_qualified_paths_crate_super_self() {
    let repo = TempRepo::new("qualified_paths");
    repo.write("src/codec.rs", "pub trait Decoder { fn run(&self); }\n");
    repo.write("src/h264.rs", "pub struct H264;\n");
    repo.write(
        "src/lib.rs",
        "pub mod codec;\npub mod h264;\n\nimpl crate::codec::Decoder for crate::h264::H264 {\n    fn run(&self) {}\n}\n\npub mod outer {\n    pub trait OuterTrait { fn go(&self); }\n    pub mod inner {\n        pub struct InnerType;\n        impl super::OuterTrait for self::InnerType {\n            fn go(&self) {}\n        }\n    }\n}\n",
    );

    let g = build_graph_full(repo.path(), "f3-qual").expect("build");
    g.validate().expect("valid graph");

    let decoder = find_sym(&g, "Decoder", SemanticSymbolKind::Trait, Some("codec"));
    let h264 = find_sym(&g, "H264", SemanticSymbolKind::Struct, Some("h264"));
    let e1 = has_edge(&g, h264, decoder, EdgeKind::Implements).expect("crate:: impl");
    assert_eq!(e1.evidence, EvidenceKind::Exact);
    assert_eq!(e1.resolution, ResolutionKind::DirectStatic);

    let outer_t = find_sym(&g, "OuterTrait", SemanticSymbolKind::Trait, Some("outer"));
    let inner_ty = find_sym(&g, "InnerType", SemanticSymbolKind::Struct, Some("inner"));
    let e2 = has_edge(&g, inner_ty, outer_t, EdgeKind::Implements).expect("super/self impl");
    assert_eq!(e2.evidence, EvidenceKind::Exact);
    assert_eq!(e2.resolution, ResolutionKind::DirectStatic);
}

#[test]
fn f3_pos_use_aliases_nested_groups_and_imports() {
    let repo = TempRepo::new("use_aliases");
    repo.write(
        "src/codec.rs",
        "pub trait Decoder { fn dec(&self); }\npub struct H264;\n",
    );
    repo.write(
        "src/impls.rs",
        "use crate::codec::{Decoder as Dec, H264 as H};\n\nimpl Dec for H {\n    fn dec(&self) {}\n}\n",
    );
    repo.write("src/lib.rs", "pub mod codec;\npub mod impls;\n");

    let g = build_graph_full(repo.path(), "f3-alias").expect("build");
    g.validate().expect("valid graph");

    let decoder = find_sym(&g, "Decoder", SemanticSymbolKind::Trait, Some("codec"));
    let h264 = find_sym(&g, "H264", SemanticSymbolKind::Struct, Some("codec"));
    let impls_mod = find_sym(&g, "impls", SemanticSymbolKind::Module, Some("impls"));

    // Module --IMPORTS--> Decoder and H264
    assert!(
        has_edge(&g, impls_mod, decoder, EdgeKind::Imports).is_some(),
        "expected impls Module --IMPORTS--> Decoder"
    );
    assert!(
        has_edge(&g, impls_mod, h264, EdgeKind::Imports).is_some(),
        "expected impls Module --IMPORTS--> H264"
    );

    // H264 --IMPLEMENTS--> Decoder (Scoped / ScopedImport via alias)
    let e = has_edge(&g, h264, decoder, EdgeKind::Implements)
        .expect("H264 IMPLEMENTS Decoder via alias");
    assert_eq!(e.evidence, EvidenceKind::Scoped);
    assert_eq!(e.resolution, ResolutionKind::ScopedImport);
}

#[test]
fn f3_pos_inherent_and_trait_impl_empty_and_generic_bounds() {
    let repo = TempRepo::new("inherent_generic");
    repo.write(
        "src/lib.rs",
        "pub trait Renderable { fn render(&self); }\npub trait Marker {}\npub trait Decoder { fn decode(&self); }\n\npub struct Player;\npub struct Wrapper<T>(pub T);\n\nimpl Player {\n    pub fn play(&self) {}\n}\n\nimpl Renderable for Player {\n    fn render(&self) {}\n}\n\nimpl Marker for Player {}\n\nimpl<T: Send> Decoder for Wrapper<T> where T: Sync {\n    fn decode(&self) {}\n}\n",
    );

    let g = build_graph_full(repo.path(), "f3-inherent-gen").expect("build");
    g.validate().expect("valid graph");

    let player = find_sym(&g, "Player", SemanticSymbolKind::Struct, None);
    let play = find_owned_method(
        &g,
        "Player",
        SemanticSymbolKind::Impl,
        "play",
        SemanticSymbolKind::ImplMethod,
    );
    let renderable = find_sym(&g, "Renderable", SemanticSymbolKind::Trait, None);
    let marker = find_sym(&g, "Marker", SemanticSymbolKind::Trait, None);
    let decoder = find_sym(&g, "Decoder", SemanticSymbolKind::Trait, None);
    let wrapper = find_sym(&g, "Wrapper", SemanticSymbolKind::Struct, None);

    assert!(has_edge(&g, player, play, EdgeKind::Owns).is_some());
    assert!(has_edge(&g, player, renderable, EdgeKind::Implements).is_some());
    assert!(has_edge(&g, player, marker, EdgeKind::Implements).is_some());
    assert!(has_edge(&g, wrapper, decoder, EdgeKind::Implements).is_some());
}

#[test]
fn f3_pos_workspace_multicrate_resolution() {
    let repo = TempRepo::new("workspace_multicrate");
    repo.write(
        "crates/app-core/src/player.rs",
        "pub trait PlayerEngine { fn start(&self); }\n",
    );
    repo.write("crates/app-core/src/lib.rs", "pub mod player;\n");
    repo.write(
        "crates/player-engine/src/lib.rs",
        "use app_core::player::PlayerEngine;\n\npub struct MpvPlayer;\n\nimpl PlayerEngine for MpvPlayer {\n    fn start(&self) {}\n}\n",
    );
    repo.write(
        "crates/player-engine/src/local.rs",
        "pub trait LocalOnly { fn ping(&self); }\npub struct LocalType;\nimpl crate::local::LocalOnly for crate::local::LocalType {\n    fn ping(&self) {}\n}\n",
    );

    let g = build_graph_full(repo.path(), "f3-ws").expect("build");
    g.validate().expect("valid graph");

    let engine = find_sym(
        &g,
        "PlayerEngine",
        SemanticSymbolKind::Trait,
        Some("app-core"),
    );
    let mpv = find_sym(
        &g,
        "MpvPlayer",
        SemanticSymbolKind::Struct,
        Some("player-engine"),
    );
    let e_ws =
        has_edge(&g, mpv, engine, EdgeKind::Implements).expect("MpvPlayer IMPLEMENTS PlayerEngine");
    assert_eq!(e_ws.evidence, EvidenceKind::Scoped);
    assert_eq!(e_ws.resolution, ResolutionKind::ScopedImport);

    // Ensure crate:: inside player-engine stays scoped inside player-engine.
    let local_trait = find_sym(
        &g,
        "LocalOnly",
        SemanticSymbolKind::Trait,
        Some("player-engine"),
    );
    let local_type = find_sym(
        &g,
        "LocalType",
        SemanticSymbolKind::Struct,
        Some("player-engine"),
    );
    let e_local =
        has_edge(&g, local_type, local_trait, EdgeKind::Implements).expect("local crate:: impl");
    assert_eq!(e_local.evidence, EvidenceKind::Exact);
}

#[test]
fn f3_ambiguous_homonymous_traits_and_types() {
    let repo = TempRepo::new("ambiguous_homonyms");
    repo.write("src/a.rs", "pub trait Decoder {}\npub struct Frame;\n");
    repo.write("src/b.rs", "pub trait Decoder {}\npub struct Frame;\n");
    repo.write("src/c.rs", "impl Decoder for Frame {}\n");
    repo.write("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n");

    let g = build_graph_full(repo.path(), "f3-ambig").expect("build");
    g.validate().expect("valid graph");

    let resolved_impls = g
        .edges
        .iter()
        .filter(|e| e.relation == EdgeKind::Implements)
        .count();
    assert_eq!(
        resolved_impls, 0,
        "ambiguous homonyms must produce 0 IMPLEMENTS edges"
    );

    let ambig_ref = g
        .unresolved
        .iter()
        .find(|u| {
            u.relation == EdgeKind::Implements
                && g.table.str(u.provenance.resolution_rule) == "rust.scope.ambiguous"
        })
        .expect("expected unresolved ambiguous ref");
    let mut sorted = ambig_ref.candidate_targets.clone();
    sorted.sort();
    assert_eq!(ambig_ref.candidate_targets, sorted);
    assert!(
        ambig_ref.candidate_targets.len() >= 2,
        "expected >= 2 candidate targets, got {}",
        ambig_ref.candidate_targets.len()
    );
    // Specifically check that both Frame structs and/or both Decoder traits are captured.
    let frame_cands: usize = ambig_ref
        .candidate_targets
        .iter()
        .filter(|&&sid| g.table.str(g.table.symbols[sid.0 as usize].name) == "Frame")
        .count();
    let dec_cands: usize = ambig_ref
        .candidate_targets
        .iter()
        .filter(|&&sid| g.table.str(g.table.symbols[sid.0 as usize].name) == "Decoder")
        .count();
    assert!(
        frame_cands == 2 || dec_cands == 2,
        "expected 2 homonymous candidates"
    );
}

#[test]
fn f3_negative_std_blanket_macros_unimported_zero_false_exact() {
    let repo = TempRepo::new("negative_zero_false");
    repo.write("src/solo.rs", "pub trait Solo { fn solo(&self); }\n");
    repo.write(
        "src/lib.rs",
        "pub mod solo;\n\npub trait LocalTrait {}\npub trait Runner {}\n\n#[derive(Debug, Clone)]\npub struct Foo;\n\nimpl std::fmt::Display for Foo {\n    fn fmt(&self, _f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { Ok(()) }\n}\n\nimpl Default for Foo {\n    fn default() -> Self { Foo }\n}\n\nimpl From<std::io::Error> for Foo {\n    fn from(_: std::io::Error) -> Self { Foo }\n}\n\nimpl LocalTrait for u32 {}\nimpl LocalTrait for Option<Foo> {}\nimpl<T: LocalTrait> Runner for T {}\n\nmacro_rules! gen_impl {\n    ($t:ty) => { impl LocalTrait for $t {} };\n}\ngen_impl!(Foo);\n\nimpl Solo for Foo {\n    fn solo(&self) {}\n}\n",
    );

    let g = build_graph_full(repo.path(), "f3-neg").expect("build");
    g.validate().expect("valid graph");

    let impl_edges: Vec<&SemanticEdge> = g
        .edges
        .iter()
        .filter(|e| {
            e.relation == EdgeKind::Implements
                && matches!(e.evidence, EvidenceKind::Exact | EvidenceKind::Scoped)
        })
        .collect();
    assert!(
        impl_edges.is_empty(),
        "expected ZERO false EXACT/SCOPED IMPLEMENTS edges, found {}",
        impl_edges.len()
    );
}

#[test]
fn f3_cross_file_incremental_equals_full() {
    let repo = TempRepo::new("cross_file_inc");
    repo.write(
        "src/traits.rs",
        "pub trait Decoder {\n    fn decode(&self);\n}\n",
    );
    repo.write(
        "src/h264.rs",
        "use crate::traits::Decoder;\n\npub struct H264;\n\nimpl Decoder for H264 {\n    fn decode(&self) {}\n}\n",
    );
    repo.write("src/lib.rs", "pub mod traits;\npub mod h264;\n");

    let g0 = build_graph_full(repo.path(), "f3-inc").expect("initial build");
    g0.validate().expect("g0 valid");

    let h264_0 = find_sym(&g0, "H264", SemanticSymbolKind::Struct, Some("h264"));
    let dec_0 = find_sym(&g0, "Decoder", SemanticSymbolKind::Trait, Some("traits"));
    assert!(has_edge(&g0, h264_0, dec_0, EdgeKind::Implements).is_some());

    // Modify ONLY src/traits.rs: rename method `decode` -> `decode_frame` and add extra method.
    repo.write(
        "src/traits.rs",
        "pub trait Decoder {\n    fn decode_frame(&self);\n    fn flush(&self);\n}\n",
    );

    let (g_inc, stats) = update_graph_incremental(repo.path(), &g0).expect("inc build");
    g_inc.validate().expect("g_inc valid");
    assert!(
        stats.files_reused >= 1,
        "unchanged src/h264.rs must be reused"
    );
    assert_eq!(
        stats.files_reparsed, 1,
        "only src/traits.rs should be reparsed"
    );
    assert_eq!(stats.files_removed, 0);

    let g_full = build_graph_full(repo.path(), "f3-inc").expect("full rebuild");
    g_full.validate().expect("g_full valid");

    let b_inc = encode_graph(&g_inc);
    let b_full = encode_graph(&g_full);
    assert_eq!(
        b_inc, b_full,
        "incremental graph must match full byte-for-byte"
    );

    // Cross-file TraitImplMethod `decode` no longer matches trait decl `decode_frame`.
    let dangling_method_ref = g_inc.unresolved.iter().any(|u| {
        u.relation == EdgeKind::Implements
            && g_inc.table.str(u.provenance.reason) == "trait_method_decl_not_found"
    });
    assert!(
        dangling_method_ref,
        "expected unresolved trait method after trait edit"
    );
}

struct AnnotatedEval {
    tp: usize,
    fp: usize,
    fn_count: usize,
    false_exact: usize,
    precision: f64,
    recall: f64,
}

fn eval_annotated_fixture() -> AnnotatedEval {
    let repo = TempRepo::new("annotated_eval");
    repo.write(
        "src/codec.rs",
        "pub trait Decoder {\n    fn decode(&self);\n    fn info(&self) {}\n}\npub struct H264;\n",
    );
    repo.write(
        "src/player.rs",
        "use crate::codec::{Decoder as Dec, H264};\nimpl Dec for H264 {\n    fn decode(&self) {}\n}\n\npub trait Local {}\npub struct Boxed;\nimpl Local for Boxed {}\nimpl std::fmt::Debug for Boxed {\n    fn fmt(&self, _f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { Ok(()) }\n}\nimpl<T: Local> Dec for T {\n    fn decode(&self) {}\n}\n",
    );
    repo.write("src/lib.rs", "pub mod codec;\npub mod player;\n");

    let g = build_graph_full(repo.path(), "f3-eval").expect("eval build");
    g.validate().expect("eval valid");

    // Ground-truth positive Type --IMPLEMENTS--> Trait pairs: (type_name, trait_name).
    let expected_pos: &[(&str, &str)] = &[("H264", "Decoder"), ("Boxed", "Local")];
    // Ground-truth negative/forbidden pairs: (type_name, trait_name).
    let forbidden_neg: &[(&str, &str)] = &[("Boxed", "Debug"), ("Boxed", "Decoder")];

    let actual_pairs: Vec<(String, String, EvidenceKind)> = g
        .edges
        .iter()
        .filter(|e| e.relation == EdgeKind::Implements)
        .filter_map(|e| {
            let s = g.table.symbol(e.source)?;
            let t = g.table.symbol(e.target)?;
            if matches!(
                s.kind,
                SemanticSymbolKind::Struct
                    | SemanticSymbolKind::Enum
                    | SemanticSymbolKind::TypeAlias
            ) && t.kind == SemanticSymbolKind::Trait
            {
                Some((
                    g.table.str(s.name).to_string(),
                    g.table.str(t.name).to_string(),
                    e.evidence,
                ))
            } else {
                None
            }
        })
        .collect();

    let mut tp = 0usize;
    let mut fp = 0usize;
    let mut fn_count = 0usize;
    let mut false_exact = 0usize;

    for (ty, tr) in expected_pos {
        if actual_pairs.iter().any(|(a, b, _)| a == ty && b == tr) {
            tp += 1;
        } else {
            fn_count += 1;
        }
    }
    for (a, b, ev) in &actual_pairs {
        let is_expected = expected_pos.iter().any(|(ty, tr)| a == ty && b == tr);
        if !is_expected {
            fp += 1;
            if *ev == EvidenceKind::Exact {
                false_exact += 1;
            }
        }
        if forbidden_neg.iter().any(|(ty, tr)| a == ty && b == tr) && *ev == EvidenceKind::Exact {
            false_exact = false_exact.max(1);
        }
    }

    let precision = if tp + fp == 0 {
        1.0
    } else {
        tp as f64 / (tp + fp) as f64
    };
    let recall = if tp + fn_count == 0 {
        1.0
    } else {
        tp as f64 / (tp + fn_count) as f64
    };

    AnnotatedEval {
        tp,
        fp,
        fn_count,
        false_exact,
        precision,
        recall,
    }
}

#[test]
fn f3_annotated_fixture_precision_recall_and_zero_false_exact() {
    let ev = eval_annotated_fixture();
    assert_eq!(ev.tp, 2);
    assert_eq!(ev.fp, 0);
    assert_eq!(ev.fn_count, 0);
    assert_eq!(ev.false_exact, 0);
    assert!((ev.precision - 1.0).abs() < 1e-9);
    assert!((ev.recall - 1.0).abs() < 1e-9);
}

#[test]
fn f3_real_repo_zincos_traits_and_no_std_false_exact() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let g1 = build_graph_full(root, "zincos").expect("zincos full build 1");
    g1.validate().expect("zincos g1 valid");
    let g2 = build_graph_full(root, "zincos").expect("zincos full build 2");
    g2.validate().expect("zincos g2 valid");

    let b1 = encode_graph(&g1);
    let b2 = encode_graph(&g2);
    assert_eq!(
        b1, b2,
        "Zincos graph encoding must be deterministic byte-for-byte"
    );

    // Verify RamPool --IMPLEMENTS--> RamStore is resolved.
    let ram_pool = find_sym(&g1, "RamPool", SemanticSymbolKind::Struct, None);
    let ram_store = find_sym(&g1, "RamStore", SemanticSymbolKind::Trait, None);
    assert!(
        has_edge(&g1, ram_pool, ram_store, EdgeKind::Implements).is_some(),
        "expected RamPool --IMPLEMENTS--> RamStore in Zincos"
    );

    // Ensure zero IMPLEMENTS edges target std traits (by name in Zincos, which defines none of them locally).
    let std_targets = [
        "Display",
        "Debug",
        "Clone",
        "Copy",
        "Default",
        "Drop",
        "From",
        "Into",
        "PartialEq",
        "Eq",
        "Hash",
        "Send",
        "Sync",
    ];
    let bad_std = g1.edges.iter().any(|e| {
        if e.relation != EdgeKind::Implements {
            return false;
        }
        let target_sym = &g1.table.symbols[e.target.0 as usize];
        let tname = g1.table.str(target_sym.name);
        std_targets.contains(&tname)
    });
    assert!(!bad_std, "no IMPLEMENTS edge should target std/core traits");
}

#[test]
fn f3_deserialized_incremental_and_negative_impl_hardening() {
    let tmp = TempRepo::new("f3_hardening");
    tmp.write(
        "src/traits.rs",
        "pub trait LocalMarker {}\npub trait Decoder { fn decode(&self); }\n",
    );
    tmp.write(
        "src/impls.rs",
        "use crate::traits::*;\npub struct Foo;\nimpl !LocalMarker for Foo {}\nimpl Decoder for Foo { fn decode(&self) {} }\n",
    );

    let full = build_graph_full(tmp.path(), "hard").expect("full");
    full.validate().expect("valid");

    // Negative trait impl `impl !LocalMarker for Foo` must NEVER emit positive IMPLEMENTS.
    let foo = find_sym(&full, "Foo", SemanticSymbolKind::Struct, Some("impls"));
    let marker = find_sym(
        &full,
        "LocalMarker",
        SemanticSymbolKind::Trait,
        Some("traits"),
    );
    let decoder = find_sym(&full, "Decoder", SemanticSymbolKind::Trait, Some("traits"));
    assert!(
        has_edge(&full, foo, marker, EdgeKind::Implements).is_none(),
        "negative impl !LocalMarker must NOT emit positive IMPLEMENTS edge"
    );
    // Glob import `use crate::traits::*;` resolves Decoder uniquely as Scoped (R6).
    let dec_edge = has_edge(&full, foo, decoder, EdgeKind::Implements)
        .expect("glob import should resolve unique Decoder");
    assert_eq!(dec_edge.evidence, EvidenceKind::Scoped);

    // Deserialized ZSEM v2 graph (empty cached_rust_meta) must still yield inc == full byte-for-byte!
    let roundtripped = decode_graph(&encode_graph(&full)).expect("decode_graph");
    assert!(roundtripped.cached_rust_meta.is_empty());
    tmp.write(
        "src/traits.rs",
        "pub trait LocalMarker {}\npub trait Decoder { fn decode(&self); fn flush(&self) {} }\n",
    );
    let (inc, stats) = update_graph_incremental(tmp.path(), &roundtripped).expect("inc");
    let full2 = build_graph_full(tmp.path(), "hard").expect("full2");
    assert_eq!(stats.files_reused, 1);
    assert_eq!(stats.files_reparsed, 1);
    assert_eq!(inc, full2);
    assert_eq!(encode_graph(&inc), encode_graph(&full2));
}

#[test]
#[ignore]
fn bench_f3_metrics() {
    let ev = eval_annotated_fixture();
    let mut corpora_json = Vec::new();

    let candidates: &[(&str, &str)] = &[
        ("zincos", env!("CARGO_MANIFEST_DIR")),
        ("ferrum-media-center", "/home/rodrigues/ferrum-media-center"),
    ];

    for &(name, path_str) in candidates {
        let root = Path::new(path_str);
        if !root.is_dir() {
            continue;
        }
        let mut full_samples = Vec::with_capacity(5);
        let mut inc_samples = Vec::with_capacity(5);
        let mut last_graph = None;

        for _ in 0..5 {
            let t0 = Instant::now();
            let g = build_graph_full(root, name).expect("bench full build");
            full_samples.push(t0.elapsed().as_secs_f64() * 1000.0);

            let t1 = Instant::now();
            let (gi, _stats) = update_graph_incremental(root, &g).expect("bench inc build");
            inc_samples.push(t1.elapsed().as_secs_f64() * 1000.0);

            last_graph = Some((g, gi));
        }

        let (g, gi) = last_graph.expect("at least 1 sample");
        let det_equal = encode_graph(&g) == encode_graph(&gi);

        let defines = g
            .edges
            .iter()
            .filter(|e| e.relation == EdgeKind::Defines)
            .count();
        let owns = g
            .edges
            .iter()
            .filter(|e| e.relation == EdgeKind::Owns)
            .count();
        let imports = g
            .edges
            .iter()
            .filter(|e| e.relation == EdgeKind::Imports)
            .count();
        let implements = g
            .edges
            .iter()
            .filter(|e| e.relation == EdgeKind::Implements)
            .count();

        corpora_json.push(format!(
            "{{\"name\":\"{name}\",\"symbols\":{},\"defines\":{defines},\"owns\":{owns},\"imports\":{imports},\"implements\":{implements},\"unresolved\":{},\"full_ms_p50\":{:.3},\"inc_ms_p50\":{:.3},\"det_equal\":{det_equal}}}",
            g.table.symbols.len(),
            g.unresolved.len(),
            p50_ms(&mut full_samples),
            p50_ms(&mut inc_samples),
        ));
    }

    println!(
        "F3_METRICS_JSON:{{\"fixture\":{{\"tp\":{},\"fp\":{},\"fn\":{},\"precision\":{:.4},\"recall\":{:.4},\"false_exact\":{}}},\"corpora\":[{}]}}",
        ev.tp,
        ev.fp,
        ev.fn_count,
        ev.precision,
        ev.recall,
        ev.false_exact,
        corpora_json.join(",")
    );
}
