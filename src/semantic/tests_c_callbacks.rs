use super::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

static TMP_COUNTER_F6: AtomicUsize = AtomicUsize::new(0);

struct TempRepo {
    root: PathBuf,
}

impl TempRepo {
    fn new(tag: &str) -> Self {
        let id = TMP_COUNTER_F6.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("zincos_f6_{tag}_{pid}_{id}"));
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
    file_contains: Option<&str>,
) -> SymbolId {
    let matches: Vec<SymbolId> = graph
        .table
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            s.kind == kind
                && graph.table.str(s.name) == name
                && file_contains.is_none_or(|sub| file_path_of(graph, s.file_id).contains(sub))
        })
        .map(|(i, _)| SymbolId(i as u32))
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected exactly 1 symbol ({name}, {kind:?}, file~={file_contains:?}), found {}",
        matches.len()
    );
    matches[0]
}

fn find_owned_field(graph: &SemanticGraph, owner_name: &str, field_name: &str) -> SymbolId {
    let matches: Vec<SymbolId> = graph
        .table
        .symbols
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            s.kind == SemanticSymbolKind::Field
                && graph.table.str(s.name) == field_name
                && s.owner.is_some_and(|oid| {
                    graph.table.symbol(oid).is_some_and(|o| {
                        o.kind == SemanticSymbolKind::Struct
                            && graph.table.str(o.name) == owner_name
                    })
                })
        })
        .map(|(i, _)| SymbolId(i as u32))
        .collect();
    assert_eq!(
        matches.len(),
        1,
        "expected exactly 1 field {owner_name}.{field_name}, found {}",
        matches.len()
    );
    matches[0]
}

fn file_path_of(graph: &SemanticGraph, fid: FileId) -> &str {
    graph
        .table
        .files
        .iter()
        .find(|f| f.file_id == fid)
        .map(|f| graph.table.str(f.rel_path))
        .unwrap_or("")
}

fn edges_for(graph: &SemanticGraph, src: SymbolId, rel: EdgeKind) -> Vec<&SemanticEdge> {
    graph
        .edges
        .iter()
        .filter(|e| e.source == src && e.relation == rel)
        .collect()
}

fn normal_field_has_no_callback(graph: &SemanticGraph) -> bool {
    graph.edges.iter().all(|e| {
        if e.relation != EdgeKind::Callback {
            return true;
        }
        !graph.edges.iter().any(|oe| {
            oe.relation == EdgeKind::Owns
                && oe.target == e.source
                && graph.table.str(oe.provenance.extraction_rule) == "c.struct.field"
        })
    })
}

fn indirect_direct_call_violations(graph: &SemanticGraph) -> usize {
    graph
        .edges
        .iter()
        .filter(|e| {
            matches!(e.relation, EdgeKind::Call | EdgeKind::MethodCall)
                && e.resolution == ResolutionKind::CallbackDispatch
        })
        .count()
}

fn median_ms(samples: &mut [f64]) -> f64 {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    samples[samples.len() / 2]
}

#[test]
fn f6_pos_direct_field_and_global_callback_assign() {
    let repo = TempRepo::new("pos_direct_assign");
    repo.write(
        "dev.h",
        r#"
typedef int (*read_fn_t)(int reg);
typedef void (*delay_fn_t)(int ms);
typedef void (*frame_cb_t)(int code);

typedef struct {
    int id;
    read_fn_t read;
    delay_fn_t delay_ms;
} dev_t;
"#,
    );
    repo.write(
        "app.c",
        r#"#include "dev.h"

void (*g_cb)(int code);

int handle_read(int reg) { return reg; }
void handle_delay(int ms) { (void)ms; }
void handle_frame(int code) { (void)code; }

void setup_dev(dev_t *dev) {
    dev->id = 42;
    dev->read = handle_read;
    dev_t local;
    local.delay_ms = handle_delay;
    g_cb = handle_frame;
}
"#,
    );

    let g = build_graph_full(repo.path(), "f6_pos_direct").expect("build graph");
    assert!(g.validate().is_ok(), "graph must validate");

    let f_id = find_owned_field(&g, "dev_t", "id");
    let f_read = find_owned_field(&g, "dev_t", "read");
    let f_delay = find_owned_field(&g, "dev_t", "delay_ms");
    let g_cb = find_sym(&g, "g_cb", SemanticSymbolKind::Static, Some("app.c"));
    let fn_read = find_sym(
        &g,
        "handle_read",
        SemanticSymbolKind::Function,
        Some("app.c"),
    );
    let fn_delay = find_sym(
        &g,
        "handle_delay",
        SemanticSymbolKind::Function,
        Some("app.c"),
    );
    let fn_frame = find_sym(
        &g,
        "handle_frame",
        SemanticSymbolKind::Function,
        Some("app.c"),
    );

    // dev->read = handle_read; (line 11)
    let read_cbs = edges_for(&g, f_read, EdgeKind::Callback);
    assert_eq!(read_cbs.len(), 1, "expected 1 callback edge on dev_t.read");
    assert_eq!(read_cbs[0].target, fn_read);
    assert_eq!(read_cbs[0].resolution, ResolutionKind::CallbackDispatch);
    assert_eq!(
        file_path_of(&g, read_cbs[0].provenance.location.file_id),
        "app.c"
    );
    assert_eq!(read_cbs[0].provenance.location.line, 11);
    assert_eq!(
        g.table.str(read_cbs[0].provenance.reason),
        "direct_callback_assignment"
    );

    // local.delay_ms = handle_delay; (line 13)
    let delay_cbs = edges_for(&g, f_delay, EdgeKind::Callback);
    assert_eq!(
        delay_cbs.len(),
        1,
        "expected 1 callback edge on dev_t.delay_ms"
    );
    assert_eq!(delay_cbs[0].target, fn_delay);
    assert_eq!(delay_cbs[0].resolution, ResolutionKind::CallbackDispatch);
    assert_eq!(
        file_path_of(&g, delay_cbs[0].provenance.location.file_id),
        "app.c"
    );
    assert_eq!(delay_cbs[0].provenance.location.line, 13);

    // g_cb = handle_frame; (line 14)
    let global_cbs = edges_for(&g, g_cb, EdgeKind::Callback);
    assert_eq!(global_cbs.len(), 1, "expected 1 callback edge on g_cb");
    assert_eq!(global_cbs[0].target, fn_frame);
    assert_eq!(global_cbs[0].resolution, ResolutionKind::CallbackDispatch);
    assert_eq!(
        file_path_of(&g, global_cbs[0].provenance.location.file_id),
        "app.c"
    );
    assert_eq!(global_cbs[0].provenance.location.line, 14);

    // Scalar normal field assignment emits ZERO Callback and ZERO UnresolvedRef
    assert!(edges_for(&g, f_id, EdgeKind::Callback).is_empty());
    assert!(
        g.unresolved.iter().all(|u| u.source != f_id),
        "normal field dev->id must emit zero UnresolvedRef"
    );
    assert!(normal_field_has_no_callback(&g));
}

#[test]
fn f6_pos_multiple_assignments_sorted_candidates() {
    let repo = TempRepo::new("pos_multi_assign");
    repo.write(
        "ops.h",
        r#"
typedef int (*read_op_t)(int reg);
typedef struct {
    read_op_t read;
} ops_t;
"#,
    );
    repo.write(
        "drivers.c",
        r#"#include "ops.h"

int read_spi(int reg) { return reg; }
int read_i2c(int reg) { return reg + 1; }

void wire_ops(ops_t *dev, int use_spi) {
    if (use_spi) {
        dev->read = read_spi;
    } else {
        dev->read = read_i2c;
    }
}

int run_op(ops_t *dev) {
    return dev->read(7);
}
"#,
    );

    let g = build_graph_full(repo.path(), "f6_pos_multi").expect("build graph");
    assert!(g.validate().is_ok(), "graph must validate");

    let f_read = find_owned_field(&g, "ops_t", "read");
    let fn_spi = find_sym(
        &g,
        "read_spi",
        SemanticSymbolKind::Function,
        Some("drivers.c"),
    );
    let fn_i2c = find_sym(
        &g,
        "read_i2c",
        SemanticSymbolKind::Function,
        Some("drivers.c"),
    );
    let fn_run = find_sym(
        &g,
        "run_op",
        SemanticSymbolKind::Function,
        Some("drivers.c"),
    );

    let mut expected = vec![fn_spi, fn_i2c];
    expected.sort();

    // Both Callback edges attached to ops_t.read
    let mut cb_targets: Vec<SymbolId> = edges_for(&g, f_read, EdgeKind::Callback)
        .into_iter()
        .map(|e| e.target)
        .collect();
    cb_targets.sort();
    assert_eq!(
        cb_targets, expected,
        "expected both read_spi and read_i2c callbacks"
    );

    // Indirect call emits Reference to ops_t.read
    let refs = edges_for(&g, fn_run, EdgeKind::Reference);
    assert_eq!(refs.len(), 1, "expected 1 Reference edge from run_op");
    assert_eq!(refs[0].target, f_read);
    assert_eq!(refs[0].resolution, ResolutionKind::CallbackDispatch);

    // Indirect call emits PossibleTarget (Ambiguous, CallbackDispatch) to both candidates
    let mut pts: Vec<&SemanticEdge> = edges_for(&g, fn_run, EdgeKind::PossibleTarget);
    pts.sort_by_key(|e| e.target);
    assert_eq!(pts.len(), 2, "expected 2 PossibleTarget edges");
    assert_eq!(pts[0].target, expected[0]);
    assert_eq!(pts[1].target, expected[1]);
    for pe in pts {
        assert_eq!(pe.evidence, EvidenceKind::Ambiguous);
        assert_eq!(pe.resolution, ResolutionKind::CallbackDispatch);
        assert_eq!(
            pe.provenance.alternative_targets.len(),
            2,
            "alternative_targets must include both sorted candidates"
        );
        assert_eq!(pe.provenance.alternative_targets, expected);
    }

    // ZERO Call / MethodCall edges from run_op
    assert!(edges_for(&g, fn_run, EdgeKind::Call).is_empty());
    assert!(edges_for(&g, fn_run, EdgeKind::MethodCall).is_empty());
    assert_eq!(indirect_direct_call_violations(&g), 0);
}

#[test]
fn f6_pos_registration_call() {
    let repo = TempRepo::new("pos_reg_call");
    repo.write(
        "cb.h",
        r#"
typedef void (*frame_cb_t)(int code);
void register_cb(frame_cb_t cb);
"#,
    );
    repo.write(
        "cb.c",
        r#"#include "cb.h"

void handle_frame(int code) { (void)code; }

void register_cb(frame_cb_t cb) { (void)cb; }

void app_init(void) {
    register_cb(handle_frame);
}
"#,
    );

    let g = build_graph_full(repo.path(), "f6_pos_reg").expect("build graph");
    assert!(g.validate().is_ok(), "graph must validate");

    let fn_reg = find_sym(
        &g,
        "register_cb",
        SemanticSymbolKind::Function,
        Some("cb.c"),
    );
    let fn_frame = find_sym(
        &g,
        "handle_frame",
        SemanticSymbolKind::Function,
        Some("cb.c"),
    );

    let cbs = edges_for(&g, fn_reg, EdgeKind::Callback);
    assert_eq!(cbs.len(), 1, "expected 1 registration Callback edge");
    assert_eq!(cbs[0].target, fn_frame);
    assert_eq!(cbs[0].evidence, EvidenceKind::Scoped);
    assert_eq!(cbs[0].resolution, ResolutionKind::CallbackDispatch);
    assert_eq!(
        g.table.str(cbs[0].provenance.reason),
        "callback_registered_via_call"
    );
    assert_eq!(
        g.table.str(cbs[0].provenance.extraction_rule),
        "c.callback.reg_call"
    );
}

#[test]
fn f6_negative_incompatible_signature_excluded() {
    let repo = TempRepo::new("neg_incompat_sig");
    repo.write(
        "ops.h",
        r#"
typedef int (*frame_cb_t)(int code);
typedef struct {
    frame_cb_t on_frame;
} ops_t;
void register_cb(frame_cb_t cb);
"#,
    );
    repo.write(
        "bad.c",
        r#"#include "ops.h"

int bad_arity_cb(int code, int extra) { return code + extra; }
int bad_const_cb(const char *msg) { (void)msg; return 0; }
void register_cb(frame_cb_t cb) { (void)cb; }

void wire_bad(ops_t *dev) {
    dev->on_frame = bad_arity_cb;
    register_cb(bad_const_cb);
}

int fire(ops_t *dev) {
    return dev->on_frame(1);
}
"#,
    );

    let g = build_graph_full(repo.path(), "f6_neg_sig").expect("build graph");
    assert!(g.validate().is_ok(), "graph must validate");

    let f_on_frame = find_owned_field(&g, "ops_t", "on_frame");
    let fn_reg = find_sym(
        &g,
        "register_cb",
        SemanticSymbolKind::Function,
        Some("bad.c"),
    );
    let fn_bad_arity = find_sym(
        &g,
        "bad_arity_cb",
        SemanticSymbolKind::Function,
        Some("bad.c"),
    );
    let fn_bad_const = find_sym(
        &g,
        "bad_const_cb",
        SemanticSymbolKind::Function,
        Some("bad.c"),
    );

    // ZERO Callback edges to incompatible targets
    assert!(
        g.edges.iter().all(|e| e.relation != EdgeKind::Callback
            || (e.target != fn_bad_arity && e.target != fn_bad_const)),
        "incompatible functions must never get Callback edges"
    );
    // ZERO PossibleTarget edges
    assert!(
        g.edges
            .iter()
            .all(|e| e.relation != EdgeKind::PossibleTarget),
        "incompatible functions must never get PossibleTarget edges"
    );

    // Explicit UnresolvedRef for field assignment
    assert!(
        g.unresolved.iter().any(|u| {
            u.source == f_on_frame
                && u.relation == EdgeKind::Callback
                && g.table.str(u.raw_target) == "bad_arity_cb"
                && g.table.str(u.provenance.reason) == "callback_signature_incompatible"
        }),
        "expected UnresolvedRef(callback_signature_incompatible) for dev->on_frame = bad_arity_cb"
    );

    // Explicit UnresolvedRef for registration call
    assert!(
        g.unresolved.iter().any(|u| {
            u.source == fn_reg
                && u.relation == EdgeKind::Callback
                && g.table.str(u.raw_target) == "bad_const_cb"
                && g.table.str(u.provenance.reason) == "callback_signature_incompatible"
        }),
        "expected UnresolvedRef(callback_signature_incompatible) for register_cb(bad_const_cb)"
    );
}

#[test]
fn f6_negative_indirect_call_never_exact_call_and_unresolved() {
    let repo = TempRepo::new("neg_indirect_unres");
    repo.write(
        "ops.h",
        r#"
typedef int (*frame_cb_t)(int code);
typedef struct {
    frame_cb_t on_frame;
} ops_t;
"#,
    );
    repo.write(
        "use.c",
        r#"#include "ops.h"

void wire_missing(ops_t *dev) {
    dev->on_frame = missing_fn;
}

int fire_empty(ops_t *dev) {
    return dev->on_frame(1);
}
"#,
    );

    let g = build_graph_full(repo.path(), "f6_neg_indirect").expect("build graph");
    assert!(g.validate().is_ok(), "graph must validate");

    let f_on_frame = find_owned_field(&g, "ops_t", "on_frame");
    let fn_fire = find_sym(
        &g,
        "fire_empty",
        SemanticSymbolKind::Function,
        Some("use.c"),
    );

    // Zero fabricated SymbolId for missing_fn
    assert!(
        g.table
            .symbols
            .iter()
            .all(|s| g.table.str(s.name) != "missing_fn"),
        "must not fabricate SymbolId for missing_fn"
    );

    // Assigning missing_fn -> UnresolvedRef(callback_target_unresolved_or_ambiguous)
    assert!(
        g.unresolved.iter().any(|u| {
            u.source == f_on_frame
                && u.relation == EdgeKind::Callback
                && g.table.str(u.raw_target) == "missing_fn"
                && g.table.str(u.provenance.reason) == "callback_target_unresolved_or_ambiguous"
        }),
        "expected UnresolvedRef(callback_target_unresolved_or_ambiguous) for missing_fn"
    );

    // Indirect call with no assigned candidate -> ZERO Call/MethodCall, Reference + UnresolvedRef
    assert!(edges_for(&g, fn_fire, EdgeKind::Call).is_empty());
    assert!(edges_for(&g, fn_fire, EdgeKind::MethodCall).is_empty());
    let refs = edges_for(&g, fn_fire, EdgeKind::Reference);
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].target, f_on_frame);
    assert!(
        g.unresolved.iter().any(|u| {
            u.source == fn_fire
                && u.relation == EdgeKind::PossibleTarget
                && g.table.str(u.provenance.reason) == "indirect_call_no_compatible_target"
        }),
        "expected UnresolvedRef(indirect_call_no_compatible_target) for fire_empty"
    );
    assert_eq!(indirect_direct_call_violations(&g), 0);
}

#[test]
fn f6_c_callback_incremental_equals_full_in_memory_and_deserialized() {
    let repo = TempRepo::new("inc_eq_full");
    repo.write(
        "ops.h",
        r#"
typedef int (*read_op_t)(int reg);
typedef struct {
    read_op_t read;
} ops_t;
"#,
    );
    repo.write(
        "wire.c",
        r#"#include "ops.h"

int read_a(int reg) { return reg; }
int read_b(int reg) { return reg + 1; }

void setup(ops_t *dev) {
    dev->read = read_a;
}

int call_it(ops_t *dev) {
    return dev->read(1);
}
"#,
    );

    let g0 = build_graph_full(repo.path(), "f6_inc").expect("build g0");
    assert!(g0.validate().is_ok());
    let bytes0 = encode_graph(&g0);
    let g0_deser = decode_graph(&bytes0).expect("decode g0");

    // Mutate callback assignment file while leaving header ops.h untouched
    repo.write(
        "wire.c",
        r#"#include "ops.h"

int read_a(int reg) { return reg; }
int read_b(int reg) { return reg + 1; }

void setup(ops_t *dev) {
    dev->read = read_b;
}

int call_it(ops_t *dev) {
    return dev->read(1);
}
"#,
    );

    let g_full = build_graph_full(repo.path(), "f6_inc").expect("build g_full");
    let (g_inc_mem, stats_mem) = update_graph_incremental(repo.path(), &g0).expect("inc in-memory");
    let (g_inc_deser, stats_deser) =
        update_graph_incremental(repo.path(), &g0_deser).expect("inc deserialized");

    assert_eq!(stats_mem.files_reused, 1, "ops.h must be reused in-memory");
    assert_eq!(
        stats_mem.files_reparsed, 1,
        "wire.c must be reparsed in-memory"
    );
    assert_eq!(
        stats_deser.files_reused, 1,
        "ops.h must be reused after decode"
    );
    assert_eq!(
        stats_deser.files_reparsed, 1,
        "wire.c must be reparsed after decode"
    );

    let b_full = encode_graph(&g_full);
    let b_inc_mem = encode_graph(&g_inc_mem);
    let b_inc_deser = encode_graph(&g_inc_deser);

    assert_eq!(b_inc_mem, b_full, "in-memory incremental != full");
    assert_eq!(b_inc_deser, b_full, "deserialized incremental != full");
    assert_eq!(g_inc_mem, g_full);
    assert_eq!(g_inc_deser, g_full);
}

#[test]
fn f6_real_stm32_callbacks_and_no_direct_indirect_call() {
    let corpora = [
        (
            "/home/rodrigues/stm32f411_bmp280",
            &["stm32_spi_read", "stm32_i2c_read"][..],
        ),
        (
            "/home/rodrigues/nucleo_f767zi_bmp280_mpu6050",
            &["stm32_i2c_read"][..],
        ),
    ];
    for (corpus, expected_reads) in corpora {
        let p = Path::new(corpus);
        if !p.exists() {
            continue;
        }
        let g1 = build_graph_full(p, corpus).expect("build g1");
        let g2 = build_graph_full(p, corpus).expect("build g2");
        assert!(g1.validate().is_ok(), "invalid graph on {corpus}");
        let b1 = encode_graph(&g1);
        let b2 = encode_graph(&g2);
        assert_eq!(b1, b2, "non-deterministic encode_graph on {corpus}");

        // Zero Call/MethodCall with CallbackDispatch
        assert_eq!(
            indirect_direct_call_violations(&g1),
            0,
            "indirect call mislabeled as Call/MethodCall on {corpus}"
        );

        // Zero Callback edges originating from normal struct fields
        assert!(
            normal_field_has_no_callback(&g1),
            "normal struct field emitted Callback edge on {corpus}"
        );

        let bmp_read = find_owned_field(&g1, "bmp280_t", "read");
        let cb_target_names: Vec<&str> = edges_for(&g1, bmp_read, EdgeKind::Callback)
            .into_iter()
            .filter_map(|e| g1.table.symbol(e.target).map(|s| g1.table.str(s.name)))
            .collect();
        for &exp in expected_reads {
            assert!(
                cb_target_names.contains(&exp),
                "expected bmp280_t.read Callback -> {exp} on {corpus}, got {cb_target_names:?}"
            );
        }
    }
}

#[test]
#[ignore]
fn bench_f6_metrics() {
    let corpora = [
        "/home/rodrigues/stm32f411_bmp280",
        "/home/rodrigues/nucleo_f767zi_bmp280_mpu6050",
    ];
    for corpus in corpora {
        let p = Path::new(corpus);
        if !p.exists() {
            continue;
        }
        let mut full_ms = Vec::with_capacity(5);
        let mut inc_ms = Vec::with_capacity(5);
        let mut last_full = None;
        let mut det_equal = true;

        for i in 0..5 {
            let t0 = Instant::now();
            let g_full = build_graph_full(p, corpus).expect("build full");
            full_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

            let t1 = Instant::now();
            let (g_inc, _stats) = update_graph_incremental(p, &g_full).expect("inc noop");
            inc_ms.push(t1.elapsed().as_secs_f64() * 1000.0);

            let bf = encode_graph(&g_full);
            let bi = encode_graph(&g_inc);
            if bf != bi {
                det_equal = false;
            }
            if i == 0 {
                last_full = Some(g_full);
            }
        }

        let g = last_full.expect("at least one run");
        let symbols = g.table.symbols.len();
        let callbacks = g
            .edges
            .iter()
            .filter(|e| e.relation == EdgeKind::Callback)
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
        let unresolved = g.unresolved.len();
        let violations = indirect_direct_call_violations(&g);
        let full_p50 = median_ms(&mut full_ms);
        let inc_p50 = median_ms(&mut inc_ms);

        println!(
            "F6_METRICS_JSON:{{\"repo\":\"{corpus}\",\"symbols\":{symbols},\"callbacks\":{callbacks},\"references\":{references},\"possible_targets\":{possible_targets},\"unresolved\":{unresolved},\"indirect_direct_call_violations\":{violations},\"full_ms_p50\":{full_p50:.3},\"inc_ms_p50\":{inc_p50:.3},\"det_equal\":{det_equal}}}"
        );
        assert_eq!(violations, 0);
        assert!(det_equal);
    }
}
