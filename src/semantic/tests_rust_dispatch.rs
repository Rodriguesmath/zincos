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
        let root = std::env::temp_dir().join(format!("zincos_f4_{tag}_{pid}_{id}"));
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

fn find_edges(graph: &SemanticGraph, source: SymbolId, relation: EdgeKind) -> Vec<&SemanticEdge> {
    graph
        .edges
        .iter()
        .filter(|e| e.source == source && e.relation == relation)
        .collect()
}

fn p50_ms(samples: &mut [f64]) -> f64 {
    samples.sort_by(|a, b| a.total_cmp(b));
    let mid = samples.len() / 2;
    if samples.len() % 2 == 1 {
        samples[mid]
    } else {
        (samples[mid - 1] + samples[mid]) * 0.5
    }
}

#[test]
fn f4_direct_known_receiver_self_and_param() {
    let tmp = TempRepo::new("direct_self_param");
    tmp.write(
        "src/lib.rs",
        r#"
pub struct H264;

impl H264 {
    pub fn decode(&self) {
        self.helper();
    }

    pub fn helper(&self) {}
}

pub fn run_h264(d: &H264) {
    d.decode();
}
"#,
    );

    let g = build_graph_full(tmp.path(), "direct_self_param").expect("build graph");
    g.validate().expect("valid graph");

    let decode_fn = find_owned_method(
        &g,
        "H264",
        SemanticSymbolKind::Impl,
        "decode",
        SemanticSymbolKind::ImplMethod,
    );
    let helper_fn = find_owned_method(
        &g,
        "H264",
        SemanticSymbolKind::Impl,
        "helper",
        SemanticSymbolKind::ImplMethod,
    );
    let run_fn = find_sym(&g, "run_h264", SemanticSymbolKind::Function, None);

    let e_param = has_edge(&g, run_fn, decode_fn, EdgeKind::MethodCall)
        .expect("d.decode() should emit MethodCall");
    assert_eq!(e_param.evidence, EvidenceKind::Exact);
    assert_eq!(e_param.resolution, ResolutionKind::DirectStatic);

    let e_self = has_edge(&g, decode_fn, helper_fn, EdgeKind::MethodCall)
        .expect("self.helper() should emit MethodCall");
    assert_eq!(e_self.evidence, EvidenceKind::Exact);
    assert_eq!(e_self.resolution, ResolutionKind::DirectStatic);
}

#[test]
fn f4_constructor_let_binding_and_ufcs_type() {
    let tmp = TempRepo::new("ctor_ufcs_type");
    tmp.write(
        "src/lib.rs",
        r#"
pub struct Player;

impl Player {
    pub fn new() -> Self {
        Self::helper();
        Self
    }

    pub fn helper() {}

    pub fn render(&self) {}
}

pub fn play() {
    let p = Player::new();
    p.render();
}
"#,
    );

    let g = build_graph_full(tmp.path(), "ctor_ufcs_type").expect("build graph");
    g.validate().expect("valid graph");

    let new_fn = find_owned_method(
        &g,
        "Player",
        SemanticSymbolKind::Impl,
        "new",
        SemanticSymbolKind::ImplMethod,
    );
    let helper_fn = find_owned_method(
        &g,
        "Player",
        SemanticSymbolKind::Impl,
        "helper",
        SemanticSymbolKind::ImplMethod,
    );
    let render_fn = find_owned_method(
        &g,
        "Player",
        SemanticSymbolKind::Impl,
        "render",
        SemanticSymbolKind::ImplMethod,
    );
    let play_fn = find_sym(&g, "play", SemanticSymbolKind::Function, None);

    let e_new = has_edge(&g, play_fn, new_fn, EdgeKind::MethodCall)
        .expect("Player::new() should emit MethodCall");
    assert_eq!(e_new.evidence, EvidenceKind::Exact);
    assert_eq!(e_new.resolution, ResolutionKind::DirectStatic);

    let e_render = has_edge(&g, play_fn, render_fn, EdgeKind::MethodCall)
        .expect("p.render() after let p = Player::new() should emit MethodCall");
    assert_eq!(e_render.evidence, EvidenceKind::Exact);
    assert_eq!(e_render.resolution, ResolutionKind::DirectStatic);

    let e_self_ufcs = has_edge(&g, new_fn, helper_fn, EdgeKind::MethodCall)
        .expect("Self::helper() should emit MethodCall");
    assert_eq!(e_self_ufcs.evidence, EvidenceKind::Exact);
    assert_eq!(e_self_ufcs.resolution, ResolutionKind::DirectStatic);
}

#[test]
fn f4_ufcs_explicit_type_as_trait() {
    let tmp = TempRepo::new("ufcs_type_as_trait");
    tmp.write(
        "src/traits.rs",
        r#"
pub trait Decoder {
    fn decode(&self);
}
"#,
    );
    tmp.write(
        "src/lib.rs",
        r#"
pub mod traits;
use crate::traits::Decoder;

pub struct H264;

impl Decoder for H264 {
    fn decode(&self) {}
}

pub fn call_local(d: &H264) {
    <H264 as Decoder>::decode(d);
}

pub fn call_qual(d: &H264) {
    <H264 as crate::traits::Decoder>::decode(d);
}
"#,
    );

    let g = build_graph_full(tmp.path(), "ufcs_type_as_trait").expect("build graph");
    g.validate().expect("valid graph");

    let h264_decode = find_owned_method(
        &g,
        "<H264 as Decoder>",
        SemanticSymbolKind::TraitImpl,
        "decode",
        SemanticSymbolKind::TraitImplMethod,
    );
    let call_local = find_sym(&g, "call_local", SemanticSymbolKind::Function, None);
    let call_qual = find_sym(&g, "call_qual", SemanticSymbolKind::Function, None);

    let e_local = has_edge(&g, call_local, h264_decode, EdgeKind::MethodCall)
        .expect("<H264 as Decoder>::decode should emit MethodCall");
    assert!(
        matches!(e_local.evidence, EvidenceKind::Exact | EvidenceKind::Scoped),
        "expected Exact or Scoped, got {:?}",
        e_local.evidence
    );
    assert_eq!(e_local.resolution, ResolutionKind::DirectStatic);

    let e_qual = has_edge(&g, call_qual, h264_decode, EdgeKind::MethodCall)
        .expect("<H264 as crate::traits::Decoder>::decode should emit MethodCall");
    assert!(
        matches!(e_qual.evidence, EvidenceKind::Exact | EvidenceKind::Scoped),
        "expected Exact or Scoped, got {:?}",
        e_qual.evidence
    );
    assert_eq!(e_qual.resolution, ResolutionKind::DirectStatic);
}

#[test]
fn f4_default_trait_method_fallback() {
    let tmp = TempRepo::new("default_trait_fallback");
    tmp.write(
        "src/lib.rs",
        r#"
pub trait Codec {
    fn name(&self) -> &'static str {
        "default"
    }
    fn decode(&self);
}

pub struct Dummy;

impl Codec for Dummy {
    fn decode(&self) {}
}

pub fn use_default(d: &Dummy) {
    let _ = d.name();
}
"#,
    );

    let g = build_graph_full(tmp.path(), "default_trait_fallback").expect("build graph");
    g.validate().expect("valid graph");

    let trait_name_fn = find_owned_method(
        &g,
        "Codec",
        SemanticSymbolKind::Trait,
        "name",
        SemanticSymbolKind::TraitMethod,
    );
    let use_default_fn = find_sym(&g, "use_default", SemanticSymbolKind::Function, None);

    let e = has_edge(&g, use_default_fn, trait_name_fn, EdgeKind::MethodCall)
        .expect("d.name() should fall back to Codec::name");
    assert_eq!(e.evidence, EvidenceKind::Exact);
    assert_eq!(e.resolution, ResolutionKind::DirectStatic);
    assert_eq!(
        g.table.str(e.provenance.reason),
        "default_trait_method_fallback"
    );

    // Must never fabricate Dummy::name as TraitImplMethod.
    let fabricated = g.table.symbols.iter().any(|s| {
        s.kind == SemanticSymbolKind::TraitImplMethod
            && g.table.str(s.name) == "name"
            && s.owner
                .is_some_and(|oid| g.table.str(g.table.symbols[oid.0 as usize].name) == "Dummy")
    });
    assert!(
        !fabricated,
        "must NOT fabricate TraitImplMethod Dummy::name for default trait method"
    );
}

#[test]
fn f4_dyn_trait_object_never_exact_call() {
    let tmp = TempRepo::new("dyn_trait_object");
    tmp.write(
        "src/lib.rs",
        r#"
pub trait Decoder {
    fn decode(&self);
}

pub struct H264;
pub struct VP9;

impl Decoder for H264 {
    fn decode(&self) {}
}

impl Decoder for VP9 {
    fn decode(&self) {}
}

pub fn run_ref(d: &dyn Decoder) {
    d.decode();
}

pub fn run_box(d: Box<dyn Decoder>) {
    d.decode();
}

pub fn run_arc(d: std::sync::Arc<dyn Decoder>) {
    d.decode();
}
"#,
    );

    let g = build_graph_full(tmp.path(), "dyn_trait_object").expect("build graph");
    g.validate().expect("valid graph");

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
        "<VP9 as Decoder>",
        SemanticSymbolKind::TraitImpl,
        "decode",
        SemanticSymbolKind::TraitImplMethod,
    );

    let mut expected_targets = vec![h264_decode, vp9_decode];
    expected_targets.sort();

    for fn_name in ["run_ref", "run_box", "run_arc"] {
        let caller = find_sym(&g, fn_name, SemanticSymbolKind::Function, None);

        // ZERO Exact or Scoped Call/MethodCall to concrete impls!
        let bad_direct = g.edges.iter().any(|e| {
            e.source == caller
                && matches!(e.relation, EdgeKind::Call | EdgeKind::MethodCall)
                && matches!(e.evidence, EvidenceKind::Exact | EvidenceKind::Scoped)
                && (e.target == h264_decode || e.target == vp9_decode)
        });
        assert!(
            !bad_direct,
            "{fn_name}: dyn dispatch MUST NOT emit Exact/Scoped Call/MethodCall to concrete impl"
        );

        // Reference to Decoder::decode
        assert!(
            has_edge(&g, caller, trait_decode, EdgeKind::Reference).is_some(),
            "{fn_name}: expected Reference edge to Decoder::decode"
        );

        // PossibleTarget edges for BOTH H264::decode and VP9::decode
        let possibles = find_edges(&g, caller, EdgeKind::PossibleTarget);
        assert_eq!(
            possibles.len(),
            2,
            "{fn_name}: expected 2 PossibleTarget edges, got {}",
            possibles.len()
        );
        let actual_targets: Vec<SymbolId> = possibles.iter().map(|e| e.target).collect();
        assert_eq!(
            actual_targets, expected_targets,
            "{fn_name}: sorted targets"
        );

        for pe in possibles {
            assert_eq!(pe.evidence, EvidenceKind::Ambiguous);
            assert_eq!(pe.resolution, ResolutionKind::TraitDispatch);
            assert_eq!(g.table.str(pe.provenance.reason), "trait_dispatch");
            assert_eq!(pe.provenance.alternative_targets.len(), 2);
            assert_eq!(pe.provenance.alternative_targets, expected_targets);
        }
    }
}

#[test]
fn f4_generic_bound_and_impl_trait_never_exact_call() {
    let tmp = TempRepo::new("generic_bound_impl_trait");
    tmp.write(
        "src/lib.rs",
        r#"
pub trait Decoder {
    fn decode(&self);
}

pub struct H264;
pub struct VP9;

impl Decoder for H264 {
    fn decode(&self) {}
}

impl Decoder for VP9 {
    fn decode(&self) {}
}

pub fn run_gen<T: Decoder>(d: &T) {
    d.decode();
}

pub fn run_impl(d: &impl Decoder) {
    d.decode();
}
"#,
    );

    let g = build_graph_full(tmp.path(), "generic_bound_impl_trait").expect("build graph");
    g.validate().expect("valid graph");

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
        "<VP9 as Decoder>",
        SemanticSymbolKind::TraitImpl,
        "decode",
        SemanticSymbolKind::TraitImplMethod,
    );

    let mut expected_targets = vec![h264_decode, vp9_decode];
    expected_targets.sort();

    for fn_name in ["run_gen", "run_impl"] {
        let caller = find_sym(&g, fn_name, SemanticSymbolKind::Function, None);

        let bad_direct = g.edges.iter().any(|e| {
            e.source == caller
                && matches!(e.relation, EdgeKind::Call | EdgeKind::MethodCall)
                && matches!(e.evidence, EvidenceKind::Exact | EvidenceKind::Scoped)
                && (e.target == h264_decode || e.target == vp9_decode)
        });
        assert!(
            !bad_direct,
            "{fn_name}: generic/impl trait dispatch MUST NOT emit Exact/Scoped Call/MethodCall"
        );

        assert!(
            has_edge(&g, caller, trait_decode, EdgeKind::Reference).is_some(),
            "{fn_name}: expected Reference edge to Decoder::decode"
        );

        let possibles = find_edges(&g, caller, EdgeKind::PossibleTarget);
        assert_eq!(
            possibles.len(),
            2,
            "{fn_name}: expected 2 PossibleTarget edges, got {}",
            possibles.len()
        );
        let actual_targets: Vec<SymbolId> = possibles.iter().map(|e| e.target).collect();
        assert_eq!(actual_targets, expected_targets);

        for pe in possibles {
            assert_eq!(pe.evidence, EvidenceKind::Ambiguous);
            assert_eq!(pe.resolution, ResolutionKind::TraitDispatch);
            assert_eq!(g.table.str(pe.provenance.reason), "generic_bound_dispatch");
            assert_eq!(pe.provenance.alternative_targets, expected_targets);
        }
    }
}

#[test]
fn f4_ambiguous_method_on_concrete_type() {
    let tmp = TempRepo::new("ambiguous_concrete");
    tmp.write(
        "src/lib.rs",
        r#"
pub trait Renderable {
    fn render(&self);
}

pub struct Player;

impl Player {
    pub fn render(&self) {}
}

impl Renderable for Player {
    fn render(&self) {}
}

pub fn draw(p: &Player) {
    p.render();
}
"#,
    );

    let g = build_graph_full(tmp.path(), "ambiguous_concrete").expect("build graph");
    g.validate().expect("valid graph");

    let draw_fn = find_sym(&g, "draw", SemanticSymbolKind::Function, None);
    let inherent_render = find_owned_method(
        &g,
        "Player",
        SemanticSymbolKind::Impl,
        "render",
        SemanticSymbolKind::ImplMethod,
    );
    let trait_render = find_owned_method(
        &g,
        "<Player as Renderable>",
        SemanticSymbolKind::TraitImpl,
        "render",
        SemanticSymbolKind::TraitImplMethod,
    );

    let exact_method_call = g.edges.iter().any(|e| {
        e.source == draw_fn
            && e.relation == EdgeKind::MethodCall
            && matches!(e.evidence, EvidenceKind::Exact | EvidenceKind::Scoped)
    });
    assert!(
        !exact_method_call,
        "ambiguous method on concrete type must NEVER silently pick one as Exact/Scoped"
    );

    let mut expected_candidates = vec![inherent_render, trait_render];
    expected_candidates.sort();

    let uref = g
        .unresolved
        .iter()
        .find(|u| {
            u.source == draw_fn
                && u.relation == EdgeKind::MethodCall
                && g.table.str(u.provenance.reason) == "ambiguous_method_on_type"
        })
        .expect("expected UnresolvedRef with reason == ambiguous_method_on_type");
    assert_eq!(uref.candidate_targets.len(), 2);
    assert_eq!(uref.candidate_targets, expected_candidates);
}

#[test]
fn f4_unknown_external_and_leading_cc_negative() {
    let tmp = TempRepo::new("unknown_ext_leading_cc");
    tmp.write(
        "src/lib.rs",
        r#"
pub trait Decoder {
    fn decode(&self);
}

pub struct Concrete;

impl Decoder for Concrete {
    fn decode(&self) {}
}

// Blanket impl must NOT pollute trait_implementors for dyn Decoder.
impl<T> Decoder for T {
    fn decode(&self) {}
}

pub mod ext {
    pub struct Foo;
    impl Foo {
        pub fn bar() {}
    }
}

pub fn negative_calls(unknown_var: UnknownType) {
    unknown_var.do_thing();
    let _v = std::vec::Vec::new();
    ::ext::Foo::bar();
}

pub fn dyn_check(d: &dyn Decoder) {
    d.decode();
}
"#,
    );

    let g = build_graph_full(tmp.path(), "unknown_ext_leading_cc").expect("build graph");
    g.validate().expect("valid graph");

    let neg_fn = find_sym(&g, "negative_calls", SemanticSymbolKind::Function, None);
    let any_exact_or_scoped = g.edges.iter().any(|e| {
        e.source == neg_fn
            && matches!(e.relation, EdgeKind::Call | EdgeKind::MethodCall)
            && matches!(e.evidence, EvidenceKind::Exact | EvidenceKind::Scoped)
    });
    assert!(
        !any_exact_or_scoped,
        "unknown/std/leading-:: calls must produce ZERO Exact/Scoped edges"
    );

    let urefs: Vec<&UnresolvedRef> = g
        .unresolved
        .iter()
        .filter(|u| u.source == neg_fn && u.relation == EdgeKind::MethodCall)
        .collect();
    assert!(
        urefs.len() >= 2,
        "expected UnresolvedRef entries for negative_calls, got {}",
        urefs.len()
    );

    // Blanket impl `impl<T> Decoder for T` must NOT add a bogus implementor beyond Concrete.
    let dyn_fn = find_sym(&g, "dyn_check", SemanticSymbolKind::Function, None);
    let concrete_decode = find_owned_method(
        &g,
        "<Concrete as Decoder>",
        SemanticSymbolKind::TraitImpl,
        "decode",
        SemanticSymbolKind::TraitImplMethod,
    );
    let possibles = find_edges(&g, dyn_fn, EdgeKind::PossibleTarget);
    assert_eq!(
        possibles.len(),
        1,
        "blanket impl must NOT pollute trait_implementors; expected only Concrete::decode"
    );
    assert_eq!(possibles[0].target, concrete_decode);
    assert_eq!(possibles[0].evidence, EvidenceKind::Ambiguous);
    assert_eq!(possibles[0].resolution, ResolutionKind::TraitDispatch);
}

#[test]
fn f4_incremental_equals_full_in_memory_and_deserialized() {
    let tmp = TempRepo::new("inc_eq_full");
    tmp.write(
        "src/traits.rs",
        r#"
pub trait Decoder {
    fn decode(&self);
    fn tag(&self) -> &'static str { "v1" }
}
"#,
    );
    tmp.write(
        "src/impls.rs",
        r#"
use crate::traits::Decoder;

pub struct H264;
impl Decoder for H264 {
    fn decode(&self) {}
}
"#,
    );
    tmp.write(
        "src/caller.rs",
        r#"
use crate::impls::H264;
use crate::traits::Decoder;

pub fn call_dyn(d: &dyn Decoder) {
    d.decode();
}

pub fn call_concrete(h: &H264) {
    h.decode();
    let _ = h.tag();
}
"#,
    );

    let g0 = build_graph_full(tmp.path(), "inc_eq_full").expect("full g0");
    g0.validate().expect("valid g0");
    let g0_deser = decode_graph(&encode_graph(&g0)).expect("decode_graph");
    assert!(g0_deser.cached_rust_meta.is_empty());

    // Mutate impls (add VP9) and caller (add another call)
    tmp.write(
        "src/impls.rs",
        r#"
use crate::traits::Decoder;

pub struct H264;
impl Decoder for H264 {
    fn decode(&self) {}
}

pub struct VP9;
impl Decoder for VP9 {
    fn decode(&self) {}
}
"#,
    );
    tmp.write(
        "src/caller.rs",
        r#"
use crate::impls::{H264, VP9};
use crate::traits::Decoder;

pub fn call_dyn(d: &dyn Decoder) {
    d.decode();
}

pub fn call_concrete(h: &H264, v: &VP9) {
    h.decode();
    v.decode();
    let _ = h.tag();
}
"#,
    );

    let full1 = build_graph_full(tmp.path(), "inc_eq_full").expect("full1");
    let (inc_mem, stats_mem) = update_graph_incremental(tmp.path(), &g0).expect("inc_mem");
    let (inc_disk, stats_disk) = update_graph_incremental(tmp.path(), &g0_deser).expect("inc_disk");

    assert_eq!(stats_mem.files_reused, 1);
    assert_eq!(stats_mem.files_reparsed, 2);
    assert_eq!(stats_disk.files_reused, 1);
    assert_eq!(stats_disk.files_reparsed, 2);

    assert_eq!(inc_mem, full1);
    assert_eq!(encode_graph(&inc_mem), encode_graph(&full1));

    assert_eq!(inc_disk, full1);
    assert_eq!(encode_graph(&inc_disk), encode_graph(&full1));
}

#[test]
fn f4_real_repo_zincos_dispatch_valid_and_deterministic() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let g1 = build_graph_full(root, "zincos").expect("full build zincos #1");
    let g2 = build_graph_full(root, "zincos").expect("full build zincos #2");

    g1.validate().expect("g1 valid");
    g2.validate().expect("g2 valid");

    assert_eq!(
        encode_graph(&g1),
        encode_graph(&g2),
        "encode_graph must be byte-identical across runs"
    );

    let method_calls = g1
        .edges
        .iter()
        .filter(|e| e.relation == EdgeKind::MethodCall)
        .count();
    assert!(
        method_calls > 0,
        "expected non-zero MethodCall edges in Zincos, got 0"
    );

    let bad_trait_dispatch_exact = g1.edges.iter().any(|e| {
        e.relation == EdgeKind::MethodCall
            && e.evidence == EvidenceKind::Exact
            && e.resolution == ResolutionKind::TraitDispatch
    });
    assert!(
        !bad_trait_dispatch_exact,
        "zero Exact MethodCall edges may have ResolutionKind::TraitDispatch"
    );
}

#[test]
#[ignore]
fn bench_f4_metrics() {
    let candidates: &[(&str, &str)] = &[
        ("zincos", env!("CARGO_MANIFEST_DIR")),
        ("ferrum-media-center", "/home/rodrigues/ferrum-media-center"),
    ];

    let mut corpora_json = Vec::new();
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

        let method_calls = g
            .edges
            .iter()
            .filter(|e| e.relation == EdgeKind::MethodCall)
            .count();
        let references = g
            .edges
            .iter()
            .filter(|e| e.relation == EdgeKind::Reference)
            .count();
        let possible_targets = g
            .edges
            .iter()
            .filter(|e| e.relation == EdgeKind::PossibleTarget)
            .count();
        let dyn_exact_violations = g
            .edges
            .iter()
            .filter(|e| {
                matches!(e.relation, EdgeKind::Call | EdgeKind::MethodCall)
                    && matches!(e.evidence, EvidenceKind::Exact | EvidenceKind::Scoped)
                    && e.resolution == ResolutionKind::TraitDispatch
            })
            .count();

        corpora_json.push(format!(
            "{{\"name\":\"{name}\",\"symbols\":{},\"method_calls\":{method_calls},\"references\":{references},\"possible_targets\":{possible_targets},\"unresolved\":{},\"dyn_exact_violations\":{dyn_exact_violations},\"full_ms_p50\":{:.3},\"inc_ms_p50\":{:.3},\"det_equal\":{det_equal}}}",
            g.table.symbols.len(),
            g.unresolved.len(),
            p50_ms(&mut full_samples),
            p50_ms(&mut inc_samples),
        ));
    }

    println!(
        "F4_METRICS_JSON:{{\"corpora\":[{}]}}",
        corpora_json.join(",")
    );
}
