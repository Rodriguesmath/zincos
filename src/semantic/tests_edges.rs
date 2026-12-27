use super::codec::{
    check_compat, check_file_compat, decode, decode_graph, encode, encode_graph, load_graph,
    save_graph_atomic, CodecError, CompatibilityStatus, FileCompatibility, SEM_MAGIC,
    SEM_SCHEMA_VER, SEM_SCHEMA_VER_V1,
};
use super::edges::{
    AnalysisScope, EdgeKind, EvidenceKind, Provenance, ResolutionKind, SemanticEdge, SemanticGraph,
    SourceLocation, UnresolvedRef,
};
use super::identity::{
    FileId, FileRecord, RepoId, SemanticSymbolKind, SemanticSymbolTable, StringId, SymbolId,
    SymbolIdentity,
};
use super::{build_full, build_graph_full, update_graph_incremental};
use crate::graph::Graph;
use crate::scan::scan_dir_with_inv;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("zincos_sem2_{label}_{pid}_{nanos}_{seq}"));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&full, content).expect("write fixture file");
    }

    fn remove(&self, rel: &str) {
        let full = self.path.join(rel);
        fs::remove_file(&full).expect("remove fixture file");
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Minimal valid 2-symbol SemanticGraph fixture with helper string IDs.
struct MiniGraph {
    graph: SemanticGraph,
    empty_str: StringId,
    ext_rule: StringId,
    res_rule: StringId,
    reason: StringId,
    raw_target: StringId,
    file_id: FileId,
    s0: SymbolId,
    s1: SymbolId,
}

impl MiniGraph {
    fn new() -> Self {
        let strings = vec![
            "".to_string(),
            "src/lib.rs".to_string(),
            "crate".to_string(),
            "alpha".to_string(),
            "beta".to_string(),
            "test.extract".to_string(),
            "test.resolve".to_string(),
            "test_reason".to_string(),
            "missing_fn".to_string(),
        ];
        let files = vec![FileRecord {
            file_id: FileId(0),
            rel_path: StringId(1),
            content_hash: 0xdead_beef,
            file_len: 128,
        }];
        let symbols = vec![
            SymbolIdentity {
                repo_id: RepoId(0),
                file_id: FileId(0),
                module_path: StringId(2),
                owner: None,
                name: StringId(3),
                kind: SemanticSymbolKind::Function,
                declaration_start: 1,
                disambiguator: 0,
                flags: 0,
            },
            SymbolIdentity {
                repo_id: RepoId(0),
                file_id: FileId(0),
                module_path: StringId(2),
                owner: None,
                name: StringId(4),
                kind: SemanticSymbolKind::Function,
                declaration_start: 5,
                disambiguator: 0,
                flags: 0,
            },
        ];
        let table = SemanticSymbolTable {
            schema_version: SEM_SCHEMA_VER,
            repo_key: "mini".to_string(),
            strings,
            files,
            symbols,
        };
        let graph = SemanticGraph {
            table,
            edges: Vec::new(),
            unresolved: Vec::new(),
            cached_rust_meta: Vec::new(),
            cached_c_meta: Vec::new(),
            cached_generic_meta: Vec::new(),
        };
        Self {
            graph,
            empty_str: StringId(0),
            ext_rule: StringId(5),
            res_rule: StringId(6),
            reason: StringId(7),
            raw_target: StringId(8),
            file_id: FileId(0),
            s0: SymbolId(0),
            s1: SymbolId(1),
        }
    }

    fn prov(&self) -> Provenance {
        Provenance {
            location: SourceLocation {
                file_id: self.file_id,
                line: 1,
                end_line: 3,
            },
            extraction_rule: self.ext_rule,
            resolution_rule: self.res_rule,
            scope: AnalysisScope::File,
            reason: self.reason,
            schema_version: SEM_SCHEMA_VER,
            alternative_targets: Vec::new(),
        }
    }

    fn edge(
        &self,
        relation: EdgeKind,
        evidence: EvidenceKind,
        resolution: ResolutionKind,
    ) -> SemanticEdge {
        SemanticEdge {
            source: self.s0,
            target: self.s1,
            relation,
            evidence,
            resolution,
            provenance: self.prov(),
        }
    }

    fn unresolved(&self, relation: EdgeKind) -> UnresolvedRef {
        UnresolvedRef {
            source: self.s0,
            relation,
            raw_target: self.raw_target,
            resolution: ResolutionKind::UnresolvedTarget,
            provenance: self.prov(),
            candidate_targets: Vec::new(),
        }
    }
}

/// Computes the byte offset of the first edge's `source` field in `encode_graph(g)`.
fn first_edge_offset(g: &SemanticGraph) -> usize {
    let mut off = SEM_MAGIC.len() + 2; // magic + schema_version
    off += 4 + g.table.repo_key.len(); // repo_key
    off += 4; // n_strings
    for s in &g.table.strings {
        off += 4 + s.len();
    }
    off += 4 + g.table.files.len() * 24;
    off += 4 + g.table.symbols.len() * 31;
    off += 4; // n_edges
    off
}

/// Computes the byte offset of the first unresolved ref's `source` field in `encode_graph(g)`.
fn first_unresolved_offset(g: &SemanticGraph) -> usize {
    let mut off = first_edge_offset(g);
    for e in &g.edges {
        off += 11 + 31 + e.provenance.alternative_targets.len() * 4;
    }
    off += 4; // n_unresolved
    off
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn median_ms(samples: &mut [f64]) -> f64 {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    samples[samples.len() / 2]
}

#[test]
fn phase2_syntactic_defines_and_owns_provenance() {
    let tmp = TempDir::new("defines_owns");
    tmp.write(
        "src/lib.rs",
        r#"pub mod inner {
    pub struct Widget;
    pub trait Render {
        fn draw(&self);
    }
    impl Widget {
        pub fn new() -> Self {
            Self
        }
    }
    impl Render for Widget {
        fn draw(&self) {}
    }
}
"#,
    );

    let graph = build_graph_full(tmp.path(), "p2_syn").expect("build_graph_full");
    assert_eq!(graph.table.schema_version, SEM_SCHEMA_VER);
    graph.validate().expect("graph validate");
    assert!(graph.unresolved.is_empty());

    let defines: Vec<&SemanticEdge> = graph
        .edges
        .iter()
        .filter(|e| e.relation == EdgeKind::Defines)
        .collect();
    let owns: Vec<&SemanticEdge> = graph
        .edges
        .iter()
        .filter(|e| e.relation == EdgeKind::Owns)
        .collect();

    assert!(!defines.is_empty(), "expected DEFINES edges from mod inner");
    assert!(!owns.is_empty(), "expected OWNS edges from trait/impl");

    // Verify Widget/Render are defined by `inner` module.
    let inner_ids = graph.table.find_by_name("inner");
    assert_eq!(inner_ids.len(), 1);
    let inner_out = graph.outgoing(inner_ids[0]);
    assert!(
        inner_out.iter().any(|e| e.relation == EdgeKind::Defines),
        "module should have outgoing DEFINES edges"
    );

    let widget_ids: Vec<SymbolId> = graph
        .table
        .find_by_name("Widget")
        .into_iter()
        .filter(|&id| graph.table.symbol(id).map(|s| s.kind) == Some(SemanticSymbolKind::Struct))
        .collect();
    assert_eq!(widget_ids.len(), 1);
    let widget_in = graph.incoming(widget_ids[0]);
    assert!(
        widget_in
            .iter()
            .any(|e| e.relation == EdgeKind::Defines && e.source == inner_ids[0]),
        "struct Widget should have incoming DEFINES edge from inner"
    );

    // Every edge must carry non-empty valid provenance.
    for edge in &graph.edges {
        assert_eq!(edge.evidence, EvidenceKind::Exact);
        if edge.relation == EdgeKind::Defines
            || graph.table.str(edge.provenance.extraction_rule) == "rust.scope.owns"
        {
            assert_eq!(edge.resolution, ResolutionKind::SyntacticFact);
            assert_eq!(edge.provenance.scope, AnalysisScope::File);
        }
        assert_eq!(edge.provenance.schema_version, SEM_SCHEMA_VER);
        assert!(edge.provenance.location.line >= 1);
        assert!(edge.provenance.location.end_line >= edge.provenance.location.line);
        assert!(!graph.table.str(edge.provenance.extraction_rule).is_empty());
        assert!(!graph.table.str(edge.provenance.resolution_rule).is_empty());
        assert!(!graph.table.str(edge.provenance.reason).is_empty());
    }
}

#[test]
fn phase2_rejects_missing_or_invalid_provenance() {
    let base = MiniGraph::new();
    let valid = base.edge(
        EdgeKind::Call,
        EvidenceKind::Exact,
        ResolutionKind::DirectStatic,
    );

    let mut cases: Vec<(&str, SemanticEdge)> = Vec::new();

    let mut e = valid.clone();
    e.provenance.extraction_rule = base.empty_str;
    cases.push(("empty extraction_rule", e));

    let mut e = valid.clone();
    e.provenance.resolution_rule = base.empty_str;
    cases.push(("empty resolution_rule", e));

    let mut e = valid.clone();
    e.provenance.reason = base.empty_str;
    cases.push(("empty reason", e));

    let mut e = valid.clone();
    e.provenance.location.line = 0;
    e.provenance.location.end_line = 0;
    cases.push(("line == 0", e));

    let mut e = valid.clone();
    e.provenance.location.line = 10;
    e.provenance.location.end_line = 5;
    cases.push(("end_line < line", e));

    let mut e = valid.clone();
    e.provenance.schema_version = 1;
    cases.push(("wrong schema_version 1", e));

    let mut e = valid.clone();
    e.provenance.schema_version = 99;
    cases.push(("wrong schema_version 99", e));

    let mut e = valid.clone();
    e.provenance.location.file_id = FileId(99);
    cases.push(("OOB file_id", e));

    let mut e = valid.clone();
    e.source = SymbolId(99);
    cases.push(("OOB source", e));

    let mut e = valid.clone();
    e.target = SymbolId(99);
    cases.push(("OOB target", e));

    let mut e = valid.clone();
    e.provenance.alternative_targets = vec![SymbolId(99)];
    cases.push(("OOB alternative_targets", e));

    for (label, bad_edge) in cases {
        let mut g = MiniGraph::new().graph;
        assert!(
            g.push_edge(bad_edge.clone()).is_err(),
            "push_edge must reject {label}"
        );

        g.edges.push(bad_edge);
        assert!(g.validate().is_err(), "validate must reject {label}");

        let encoded = encode_graph(&g);
        assert!(
            decode_graph(&encoded).is_err(),
            "decode_graph must reject {label}"
        );
    }
}

#[test]
fn phase2_cochange_never_equals_call() {
    // Valid COCHANGE roundtrip.
    let mut mg = MiniGraph::new();
    let valid_co = mg.edge(
        EdgeKind::Cochange,
        EvidenceKind::Temporal,
        ResolutionKind::TemporalHistory,
    );
    mg.graph.push_edge(valid_co).expect("valid cochange");
    mg.graph.canonicalize();
    mg.graph.validate().expect("validate cochange");
    let bytes = encode_graph(&mg.graph);
    let decoded = decode_graph(&bytes).expect("decode cochange");
    assert_eq!(decoded, mg.graph);

    // Invalid COCHANGE / CALL combinations.
    let bad_combos = [
        (
            "Cochange+Exact+DirectStatic",
            EdgeKind::Cochange,
            EvidenceKind::Exact,
            ResolutionKind::DirectStatic,
        ),
        (
            "Cochange+Exact+SyntacticFact",
            EdgeKind::Cochange,
            EvidenceKind::Exact,
            ResolutionKind::SyntacticFact,
        ),
        (
            "Cochange+Temporal+DirectStatic",
            EdgeKind::Cochange,
            EvidenceKind::Temporal,
            ResolutionKind::DirectStatic,
        ),
        (
            "Call+Temporal+TemporalHistory",
            EdgeKind::Call,
            EvidenceKind::Temporal,
            ResolutionKind::TemporalHistory,
        ),
        (
            "MethodCall+Temporal+TemporalHistory",
            EdgeKind::MethodCall,
            EvidenceKind::Temporal,
            ResolutionKind::TemporalHistory,
        ),
        (
            "Call+Temporal+DirectStatic",
            EdgeKind::Call,
            EvidenceKind::Temporal,
            ResolutionKind::DirectStatic,
        ),
        (
            "MethodCall+Exact+TemporalHistory",
            EdgeKind::MethodCall,
            EvidenceKind::Exact,
            ResolutionKind::TemporalHistory,
        ),
    ];

    for (label, rel, ev, res) in bad_combos {
        let mut m = MiniGraph::new();
        let bad = m.edge(rel, ev, res);
        assert!(
            m.graph.push_edge(bad.clone()).is_err(),
            "push_edge must reject {label}"
        );
        m.graph.edges.push(bad);
        assert!(m.graph.validate().is_err(), "validate must reject {label}");
        let encoded = encode_graph(&m.graph);
        assert!(
            decode_graph(&encoded).is_err(),
            "decode_graph must reject {label}"
        );
    }

    // UnresolvedRef must never have relation EdgeKind::Cochange.
    let mut m = MiniGraph::new();
    let bad_u = m.unresolved(EdgeKind::Cochange);
    assert!(m.graph.push_unresolved(bad_u.clone()).is_err());
    m.graph.unresolved.push(bad_u);
    assert!(m.graph.validate().is_err());
    assert!(decode_graph(&encode_graph(&m.graph)).is_err());
}

#[test]
fn phase2_unresolved_never_fabricates_symbol_id() {
    // SemanticEdge with Unresolved evidence or UnresolvedTarget resolution is forbidden.
    let bad_edges = [
        (
            "EvidenceKind::Unresolved",
            EdgeKind::Call,
            EvidenceKind::Unresolved,
            ResolutionKind::DirectStatic,
        ),
        (
            "ResolutionKind::UnresolvedTarget",
            EdgeKind::Call,
            EvidenceKind::Exact,
            ResolutionKind::UnresolvedTarget,
        ),
    ];
    for (label, rel, ev, res) in bad_edges {
        let mut m = MiniGraph::new();
        let e = m.edge(rel, ev, res);
        assert!(
            m.graph.push_edge(e.clone()).is_err(),
            "push_edge must reject {label}"
        );
        m.graph.edges.push(e);
        assert!(
            decode_graph(&encode_graph(&m.graph)).is_err(),
            "decode_graph must reject {label}"
        );
    }

    // Valid UnresolvedRef with sorted candidate_targets roundtrips cleanly.
    let mut m = MiniGraph::new();
    let mut u = m.unresolved(EdgeKind::Call);
    u.candidate_targets = vec![m.s0, m.s1];
    m.graph.push_unresolved(u).expect("valid unresolved");
    m.graph.canonicalize();
    m.graph.validate().expect("validate unresolved");
    assert_eq!(m.graph.unresolved_from(m.s0).len(), 1);
    let encoded = encode_graph(&m.graph);
    let decoded = decode_graph(&encoded).expect("decode unresolved");
    assert_eq!(decoded, m.graph);

    // Invalid UnresolvedRefs: empty raw_target, OOB candidate_targets, unsorted candidates.
    let mut m = MiniGraph::new();
    let mut empty_raw = m.unresolved(EdgeKind::Call);
    empty_raw.raw_target = m.empty_str;
    assert!(m.graph.push_unresolved(empty_raw.clone()).is_err());
    m.graph.unresolved.push(empty_raw);
    assert!(decode_graph(&encode_graph(&m.graph)).is_err());

    let mut m = MiniGraph::new();
    let mut oob_cand = m.unresolved(EdgeKind::Call);
    oob_cand.candidate_targets = vec![SymbolId(99)];
    assert!(m.graph.push_unresolved(oob_cand.clone()).is_err());
    m.graph.unresolved.push(oob_cand);
    assert!(decode_graph(&encode_graph(&m.graph)).is_err());

    let mut m = MiniGraph::new();
    let mut unsorted = m.unresolved(EdgeKind::Call);
    unsorted.candidate_targets = vec![m.s1, m.s0];
    assert!(m.graph.push_unresolved(unsorted.clone()).is_err());
    m.graph.unresolved.push(unsorted);
    assert!(decode_graph(&encode_graph(&m.graph)).is_err());
}

#[test]
fn phase2_compat_upgrade_downgrade_and_pre_semantic() {
    let tmp = TempDir::new("compat");
    tmp.write("src/lib.rs", "pub fn hello() -> u32 { 42 }\n");
    let graph_path = tmp.path().join("idx.graph");
    let sem_path = tmp.path().join("idx.sem");

    // 1. Pre-semantic repo: Z2C/ZBND1 without .sem sidecar.
    let g = scan_dir_with_inv(tmp.path(), None);
    g.save(&graph_path).expect("save pre-semantic graph");
    let loaded = Graph::load(&graph_path).expect("load pre-semantic graph");
    assert!(loaded.files > 0);
    assert!(matches!(
        check_file_compat(&sem_path),
        FileCompatibility::Missing
    ));

    // 2. Upgrade: v1 .sem bytes -> UpgradeRequired; decode_graph rejects; disk file untouched.
    let v1_table = build_full(tmp.path(), "compat").expect("build_full v1");
    assert_eq!(v1_table.schema_version, SEM_SCHEMA_VER_V1);
    let v1_bytes = encode(&v1_table);
    fs::write(&sem_path, &v1_bytes).expect("write v1 sem");

    assert!(matches!(
        check_compat(&v1_bytes),
        CompatibilityStatus::UpgradeRequired {
            found: SEM_SCHEMA_VER_V1,
            expected: SEM_SCHEMA_VER,
        }
    ));
    assert!(matches!(
        check_file_compat(&sem_path),
        FileCompatibility::Status(CompatibilityStatus::UpgradeRequired {
            found: SEM_SCHEMA_VER_V1,
            expected: SEM_SCHEMA_VER,
        })
    ));
    assert!(matches!(
        decode_graph(&v1_bytes),
        Err(CodecError::UnsupportedVersion {
            found: SEM_SCHEMA_VER_V1,
            expected: SEM_SCHEMA_VER,
        })
    ));
    assert_eq!(fs::read(&sem_path).expect("re-read v1"), v1_bytes);

    // 3. Downgrade: v2 .sem bytes -> v1 decode rejects with UnsupportedVersion.
    let v2_graph = build_graph_full(tmp.path(), "compat").expect("build_graph_full v2");
    let v2_bytes = encode_graph(&v2_graph);
    assert!(matches!(
        check_compat(&v2_bytes),
        CompatibilityStatus::Current(SEM_SCHEMA_VER)
    ));
    assert!(matches!(
        decode(&v2_bytes),
        Err(CodecError::UnsupportedVersion {
            found: SEM_SCHEMA_VER,
            expected: SEM_SCHEMA_VER_V1,
        })
    ));

    // 4. Future version (v99) -> DowngradeIncompatible; decode_graph rejects.
    let mut v99_bytes = v2_bytes;
    let ver_off = SEM_MAGIC.len();
    v99_bytes[ver_off..ver_off + 2].copy_from_slice(&99u16.to_le_bytes());
    assert!(matches!(
        check_compat(&v99_bytes),
        CompatibilityStatus::DowngradeIncompatible {
            found: 99,
            expected: SEM_SCHEMA_VER,
        }
    ));
    assert!(matches!(
        decode_graph(&v99_bytes),
        Err(CodecError::UnsupportedVersion {
            found: 99,
            expected: SEM_SCHEMA_VER,
        })
    ));
}

#[test]
fn phase2_corruption_truncation_and_invalid_tags() {
    let mut m = MiniGraph::new();
    let e = m.edge(
        EdgeKind::Call,
        EvidenceKind::Exact,
        ResolutionKind::DirectStatic,
    );
    m.graph.push_edge(e).expect("push edge");
    let u = m.unresolved(EdgeKind::Reference);
    m.graph.push_unresolved(u).expect("push unresolved");
    m.graph.canonicalize();
    let valid_bytes = encode_graph(&m.graph);
    assert!(decode_graph(&valid_bytes).is_ok());

    // BadMagic.
    let mut bad_magic = valid_bytes.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        check_compat(&bad_magic),
        CompatibilityStatus::Invalid(CodecError::BadMagic)
    ));
    assert!(matches!(
        decode_graph(&bad_magic),
        Err(CodecError::BadMagic)
    ));

    // Truncation at every byte prefix (0 panics).
    for len in 0..valid_bytes.len() {
        let res = decode_graph(&valid_bytes[..len]);
        assert!(res.is_err(), "truncated length {len} must fail");
    }

    // Trailing byte.
    let mut trailing = valid_bytes.clone();
    trailing.push(0xAA);
    assert!(matches!(
        decode_graph(&trailing),
        Err(CodecError::CorruptData(_))
    ));

    // Invalid enum discriminants in edge + provenance.
    let eoff = first_edge_offset(&m.graph);
    for (rel_off, label) in [
        (8usize, "EdgeKind"),
        (9, "EvidenceKind"),
        (10, "ResolutionKind"),
        (11 + 20, "AnalysisScope"),
    ] {
        let mut mutated = valid_bytes.clone();
        mutated[eoff + rel_off] = 250;
        assert!(
            matches!(decode_graph(&mutated), Err(CodecError::CorruptData(_))),
            "invalid {label} must fail decode_graph"
        );
    }

    // Invalid enum discriminants in unresolved ref.
    let uoff = first_unresolved_offset(&m.graph);
    for (rel_off, label) in [
        (4usize, "Unresolved EdgeKind"),
        (9, "Unresolved ResolutionKind"),
    ] {
        let mut mutated = valid_bytes.clone();
        mutated[uoff + rel_off] = 250;
        assert!(
            matches!(decode_graph(&mutated), Err(CodecError::CorruptData(_))),
            "invalid {label} must fail decode_graph"
        );
    }

    // Raw-mutated COCHANGE + Exact rejected by decode_graph.
    let mut co_bad = valid_bytes.clone();
    co_bad[eoff + 8] = EdgeKind::Cochange as u8;
    // EvidenceKind remains Exact.
    assert!(matches!(
        decode_graph(&co_bad),
        Err(CodecError::CorruptData(_))
    ));

    // Raw-mutated unsorted/duplicate edges rejected by decode_graph.
    let mut dup_g = MiniGraph::new();
    let e1 = dup_g.edge(
        EdgeKind::Call,
        EvidenceKind::Exact,
        ResolutionKind::DirectStatic,
    );
    let e2 = dup_g.edge(
        EdgeKind::Call,
        EvidenceKind::Exact,
        ResolutionKind::DirectStatic,
    );
    dup_g.graph.edges.push(e1);
    dup_g.graph.edges.push(e2);
    assert!(matches!(
        decode_graph(&encode_graph(&dup_g.graph)),
        Err(CodecError::CorruptData(_))
    ));

    let mut unsort_g = MiniGraph::new();
    let e_hi = unsort_g.edge(
        EdgeKind::Reference,
        EvidenceKind::Exact,
        ResolutionKind::DirectStatic,
    );
    let e_lo = unsort_g.edge(
        EdgeKind::Call,
        EvidenceKind::Exact,
        ResolutionKind::DirectStatic,
    );
    unsort_g.graph.edges.push(e_hi);
    unsort_g.graph.edges.push(e_lo);
    assert!(matches!(
        decode_graph(&encode_graph(&unsort_g.graph)),
        Err(CodecError::CorruptData(_))
    ));
}

#[test]
fn phase2_determinism_10x_and_incremental_equals_full() {
    let tmp = TempDir::new("det_inc");
    tmp.write(
        "src/keep1.rs",
        "pub struct A { pub x: u32 }\nimpl A { pub fn a(&self) -> u32 { self.x } }\n",
    );
    tmp.write("src/keep2.rs", "pub trait T { fn t(&self); }\n");
    tmp.write("src/mutate.rs", "pub fn m() -> u32 { 1 }\n");
    tmp.write("src/delete.rs", "pub fn d() -> u32 { 2 }\n");

    let first = build_graph_full(tmp.path(), "det").expect("build 0");
    let first_bytes = encode_graph(&first);
    for i in 1..10 {
        let cur = build_graph_full(tmp.path(), "det").expect("build repeat");
        let cur_bytes = encode_graph(&cur);
        assert_eq!(cur_bytes, first_bytes, "non-deterministic bytes on run {i}");
    }

    // Mutate 1 + add 1 + delete 1 + keep >=2 unchanged.
    tmp.write(
        "src/mutate.rs",
        "pub struct M;\nimpl M { pub fn m_v2(&self) -> u32 { 99 } }\n",
    );
    tmp.write("src/added.rs", "pub mod sub { pub fn added_fn() {} }\n");
    tmp.remove("src/delete.rs");

    let (inc, stats) = update_graph_incremental(tmp.path(), &first).expect("incremental");
    assert!(
        stats.files_reused >= 2,
        "expected >=2 reused files, got {}",
        stats.files_reused
    );
    assert_eq!(stats.files_reparsed, 2);
    assert_eq!(stats.files_removed, 1);

    let full = build_graph_full(tmp.path(), "det").expect("full after mutation");
    assert_eq!(inc, full, "incremental graph must equal full graph");
    assert_eq!(
        encode_graph(&inc),
        encode_graph(&full),
        "incremental encoded bytes must match full encoded bytes"
    );
}

#[test]
fn phase2_real_repo_zincos_graph_roundtrip() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let graph = build_graph_full(manifest_dir, "zincos").expect("build zincos graph");
    graph.validate().expect("zincos graph validate");

    let n_defines = graph
        .edges
        .iter()
        .filter(|e| e.relation == EdgeKind::Defines)
        .count();
    let n_owns = graph
        .edges
        .iter()
        .filter(|e| e.relation == EdgeKind::Owns)
        .count();
    assert!(n_defines > 0, "expected DEFINES edges on Zincos repo");
    assert!(n_owns > 0, "expected OWNS edges on Zincos repo");

    let encoded = encode_graph(&graph);
    let decoded = decode_graph(&encoded).expect("decode zincos graph");
    assert_eq!(decoded, graph);
}

#[test]
#[ignore]
fn bench_f2_overhead() {
    let corpus_name =
        std::env::var("ZINCOS_F2_CORPUS_NAME").unwrap_or_else(|_| "zincos".to_string());
    let corpus_path = std::env::var("ZINCOS_F2_CORPUS_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    let _tmp = if std::env::var_os("ZINCOS_F2_OUT_SEM").is_none() {
        Some(TempDir::new("bench_f2"))
    } else {
        None
    };
    let out_sem = std::env::var("ZINCOS_F2_OUT_SEM")
        .map(PathBuf::from)
        .unwrap_or_else(|_| _tmp.as_ref().expect("tmp").path().join("bench.sem"));

    let mut full_samples = Vec::with_capacity(5);
    let mut save_samples = Vec::with_capacity(5);
    let mut last_graph = None;
    for _ in 0..5 {
        let t0 = Instant::now();
        let g = build_graph_full(&corpus_path, &corpus_name).expect("bench build_graph_full");
        full_samples.push(t0.elapsed().as_secs_f64() * 1000.0);

        let t1 = Instant::now();
        save_graph_atomic(&g, &out_sem).expect("bench save_graph_atomic");
        save_samples.push(t1.elapsed().as_secs_f64() * 1000.0);

        last_graph = Some(g);
    }
    let g = last_graph.expect("graph built");
    let sem_bytes = fs::metadata(&out_sem).expect("sem metadata").len();

    let mut load_samples = Vec::with_capacity(5);
    for _ in 0..5 {
        let t0 = Instant::now();
        let loaded = load_graph(&out_sem).expect("bench load_graph");
        load_samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(loaded.edges.len(), g.edges.len());
    }

    let mut inc_samples = Vec::with_capacity(5);
    for _ in 0..5 {
        let t0 = Instant::now();
        let (inc, stats) =
            update_graph_incremental(&corpus_path, &g).expect("bench update_graph_incremental");
        inc_samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(stats.files_reparsed, 0);
        assert_eq!(stats.files_removed, 0);
        assert_eq!(inc.edges.len(), g.edges.len());
    }

    let g2 = build_graph_full(&corpus_path, &corpus_name).expect("det build");
    let det_sha256_equal = encode_graph(&g) == encode_graph(&g2);

    println!(
        "F2_BENCH_JSON:{{\"corpus\":\"{}\",\"files\":{},\"symbols\":{},\"edges\":{},\"sem_bytes\":{},\"full_ms\":{:.2},\"save_ms\":{:.2},\"load_ms\":{:.2},\"inc_ms\":{:.2},\"det_sha256_equal\":{}}}",
        json_escape(&corpus_name),
        g.table.files.len(),
        g.table.symbols.len(),
        g.edges.len(),
        sem_bytes,
        median_ms(&mut full_samples),
        median_ms(&mut save_samples),
        median_ms(&mut load_samples),
        median_ms(&mut inc_samples),
        det_sha256_equal,
    );
}
