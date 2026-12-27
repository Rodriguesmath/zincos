use super::*;
use crate::semantic::extract_c::{extract_c_file, signatures_compatible, CFnSignature};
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
        let root = std::env::temp_dir().join(format!("zincos_f5_{tag}_{pid}_{id}"));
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

fn find_owns_edge(graph: &SemanticGraph, owner: SymbolId, field: SymbolId) -> &SemanticEdge {
    graph
        .edges
        .iter()
        .find(|e| e.source == owner && e.target == field && e.relation == EdgeKind::Owns)
        .unwrap_or_else(|| panic!("missing OWNS edge from {owner:?} to {field:?}"))
}

fn rule_of<'a>(graph: &'a SemanticGraph, edge: &SemanticEdge) -> &'a str {
    graph.table.str(edge.provenance.extraction_rule)
}

fn reason_of<'a>(graph: &'a SemanticGraph, edge: &SemanticEdge) -> &'a str {
    graph.table.str(edge.provenance.reason)
}

fn p50_ms(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    samples[samples.len() / 2]
}

#[test]
fn f5_pos_decoder_ops_inline_fn_ptr() {
    let repo = TempRepo::new("decoder_ops");
    let src = r#"
#include <stddef.h>
#include <stdint.h>

typedef struct decoder_ops {
    int id;
    void (*on_frame)(int frame);
    int (*decode)(const uint8_t *buf, size_t len);
} decoder_ops_t;
"#;
    repo.write("inc/decoder.h", src);

    let g = build_graph_full(repo.path(), "f5_decoder_ops").expect("build_graph_full");
    assert!(g.validate().is_ok(), "graph invalid: {:?}", g.validate());

    let st = find_sym(
        &g,
        "decoder_ops_t",
        SemanticSymbolKind::Struct,
        Some("decoder"),
    );
    let f_id = find_owned_field(&g, "decoder_ops_t", "id");
    let f_on_frame = find_owned_field(&g, "decoder_ops_t", "on_frame");
    let f_decode = find_owned_field(&g, "decoder_ops_t", "decode");

    let e_id = find_owns_edge(&g, st, f_id);
    assert_eq!(rule_of(&g, e_id), "c.struct.field");
    assert_eq!(reason_of(&g, e_id), "struct_owns_field");

    let e_on_frame = find_owns_edge(&g, st, f_on_frame);
    assert_eq!(rule_of(&g, e_on_frame), "c.struct.fn_ptr_field");
    assert_eq!(e_on_frame.evidence, EvidenceKind::Exact);

    let e_decode = find_owns_edge(&g, st, f_decode);
    assert_eq!(rule_of(&g, e_decode), "c.struct.fn_ptr_field");
    assert_eq!(e_decode.evidence, EvidenceKind::Exact);

    let parsed = extract_c_file("inc/decoder.h", src);
    let m_id = parsed
        .fields
        .iter()
        .find(|f| f.field_name == "id")
        .expect("id meta");
    assert!(!m_id.is_fn_ptr);
    assert!(m_id.fn_sig.is_none());

    let m_on_frame = parsed
        .fields
        .iter()
        .find(|f| f.field_name == "on_frame")
        .expect("on_frame meta");
    assert!(m_on_frame.is_fn_ptr);
    assert_eq!(
        m_on_frame
            .fn_sig
            .as_ref()
            .expect("on_frame sig")
            .canonical_string(),
        "void(*)(int)"
    );

    let m_decode = parsed
        .fields
        .iter()
        .find(|f| f.field_name == "decode")
        .expect("decode meta");
    assert!(m_decode.is_fn_ptr);
    assert_eq!(
        m_decode
            .fn_sig
            .as_ref()
            .expect("decode sig")
            .canonical_string(),
        "int(*)(const uint8_t*,size_t)"
    );

    assert!(
        g.edges.iter().all(|e| e.relation != EdgeKind::Callback),
        "Phase 5 must emit zero Callback edges"
    );
}

#[test]
fn f5_pos_typedef_fn_ptr_and_include_resolution() {
    let repo = TempRepo::new("td_inc");
    repo.write(
        "inc/bus.h",
        r#"
#include <stdint.h>

typedef int8_t (*bmp280_read_fp)(uint8_t dev_addr, uint8_t reg_addr, uint8_t *data, uint16_t len, void *intf_ptr);
"#,
    );
    repo.write(
        "inc/bmp280.h",
        r#"
#include "bus.h"

typedef struct {
    uint8_t dev_addr;
    bmp280_read_fp read;
} bmp280_t;
"#,
    );

    let g = build_graph_full(repo.path(), "f5_td_inc").expect("build_graph_full");
    assert!(g.validate().is_ok(), "graph invalid: {:?}", g.validate());

    let mod_bus = find_sym(&g, "bus", SemanticSymbolKind::Module, Some("bus"));
    let mod_bmp = find_sym(&g, "bmp280", SemanticSymbolKind::Module, Some("bmp280"));
    let imp_edge = g
        .edges
        .iter()
        .find(|e| e.source == mod_bmp && e.target == mod_bus && e.relation == EdgeKind::Imports)
        .expect("expected IMPORTS edge bmp280 -> bus");
    assert_eq!(imp_edge.evidence, EvidenceKind::Scoped);
    assert_eq!(imp_edge.resolution, ResolutionKind::ScopedImport);
    assert_eq!(reason_of(&g, imp_edge), "c_local_include");

    let st = find_sym(&g, "bmp280_t", SemanticSymbolKind::Struct, Some("bmp280"));
    let f_dev_addr = find_owned_field(&g, "bmp280_t", "dev_addr");
    let f_read = find_owned_field(&g, "bmp280_t", "read");

    let e_dev = find_owns_edge(&g, st, f_dev_addr);
    assert_eq!(rule_of(&g, e_dev), "c.struct.field");

    let e_read = find_owns_edge(&g, st, f_read);
    assert_eq!(rule_of(&g, e_read), "c.struct.fn_ptr_typedef_field");
    assert_eq!(e_read.evidence, EvidenceKind::Scoped);
    assert_eq!(e_read.resolution, ResolutionKind::ScopedImport);

    assert!(
        g.edges.iter().all(|e| e.relation != EdgeKind::Callback),
        "Phase 5 must emit zero Callback edges"
    );
}

#[test]
fn f5_pos_named_struct_forward_decl_and_global_fn_ptr() {
    let repo = TempRepo::new("named_fwd");
    let src = r#"
struct opaque;

struct node {
    int val;
    struct node *next;
};

void (*g_handler)(int code) = 0;

int init_dev(void);

int init_dev(void) {
    return 0;
}
"#;
    repo.write("src/list.c", src);

    let g = build_graph_full(repo.path(), "f5_named_fwd").expect("build_graph_full");
    assert!(g.validate().is_ok(), "graph invalid: {:?}", g.validate());

    let opaque = find_sym(&g, "opaque", SemanticSymbolKind::Struct, Some("list"));
    assert_ne!(
        g.table.symbol(opaque).expect("opaque sym").flags & SYM_FLAG_DECL_ONLY,
        0,
        "forward decl `struct opaque;` must carry SYM_FLAG_DECL_ONLY"
    );

    let node = find_sym(&g, "node", SemanticSymbolKind::Struct, Some("list"));
    assert_eq!(
        g.table.symbol(node).expect("node sym").flags & SYM_FLAG_DECL_ONLY,
        0
    );
    let _f_val = find_owned_field(&g, "node", "val");
    let _f_next = find_owned_field(&g, "node", "next");

    let g_handler = find_sym(&g, "g_handler", SemanticSymbolKind::Static, Some("list"));
    assert_eq!(
        g.table.symbol(g_handler).expect("g_handler sym").kind,
        SemanticSymbolKind::Static
    );

    let init_syms: Vec<_> = g
        .table
        .symbols
        .iter()
        .filter(|s| s.kind == SemanticSymbolKind::Function && g.table.str(s.name) == "init_dev")
        .collect();
    assert_eq!(init_syms.len(), 2, "expected prototype + definition");
    assert!(init_syms.iter().any(|s| s.flags & SYM_FLAG_DECL_ONLY != 0));
    assert!(init_syms.iter().any(|s| s.flags & SYM_FLAG_DECL_ONLY == 0));

    let parsed = extract_c_file("src/list.c", src);
    let init_metas: Vec<_> = parsed
        .functions
        .iter()
        .filter(|f| f.name == "init_dev")
        .collect();
    assert_eq!(init_metas.len(), 2);
    for m in &init_metas {
        assert!(m.sig.params.is_empty(), "init_dev(void) must have 0 params");
        assert_eq!(m.sig.canonical_string(), "int(*)()");
    }
    assert!(init_metas.iter().any(|m| m.is_decl_only));
    assert!(init_metas.iter().any(|m| !m.is_decl_only));

    let gfp = parsed
        .global_fn_ptrs
        .iter()
        .find(|p| p.name == "g_handler")
        .expect("g_handler meta");
    assert_eq!(
        gfp.sig.as_ref().expect("g_handler sig").canonical_string(),
        "void(*)(int)"
    );
}

#[test]
fn f5_negative_normal_fields_never_fn_ptr_or_callback() {
    let repo = TempRepo::new("neg_normal");
    let src = r#"
#include <stdint.h>

typedef struct {
    uint16_t dig_t1;
} calib_t;

typedef struct {
    int count;
    void *ctx;
    uint8_t buf[16];
    calib_t calib;
    __IO uint32_t SR;
} regs_t;
"#;
    repo.write("inc/regs.h", src);

    let g = build_graph_full(repo.path(), "f5_neg_normal").expect("build_graph_full");
    assert!(g.validate().is_ok(), "graph invalid: {:?}", g.validate());

    let parsed = extract_c_file("inc/regs.h", src);
    assert!(!parsed.fields.is_empty());
    for f in &parsed.fields {
        assert!(
            !f.is_fn_ptr,
            "normal field `{}` must NEVER be marked is_fn_ptr",
            f.field_name
        );
        assert!(
            f.fn_sig.is_none(),
            "normal field `{}` must have fn_sig == None",
            f.field_name
        );
    }

    for e in &g.edges {
        let rule = rule_of(&g, e);
        assert!(
            !rule.starts_with("c.struct.fn_ptr_"),
            "unexpected fn-ptr rule `{rule}` on normal struct fields"
        );
        assert_ne!(
            e.relation,
            EdgeKind::Callback,
            "Phase 5 must emit ZERO EdgeKind::Callback edges"
        );
    }
}

#[test]
fn f5_negative_signature_incompatibility() {
    let base = CFnSignature {
        ret_type: "int".to_string(),
        params: vec!["uint8_t*".to_string(), "size_t".to_string()],
        is_variadic: false,
    };

    let diff_arity = CFnSignature {
        params: vec!["uint8_t*".to_string()],
        ..base.clone()
    };
    let diff_ret = CFnSignature {
        ret_type: "long".to_string(),
        ..base.clone()
    };
    let int_vs_long_a = CFnSignature {
        ret_type: "void".to_string(),
        params: vec!["int".to_string()],
        is_variadic: false,
    };
    let int_vs_long_b = CFnSignature {
        ret_type: "void".to_string(),
        params: vec!["long".to_string()],
        is_variadic: false,
    };
    let diff_const = CFnSignature {
        params: vec!["const uint8_t*".to_string(), "size_t".to_string()],
        ..base.clone()
    };
    let int_vs_void_ptr_a = CFnSignature {
        ret_type: "void".to_string(),
        params: vec!["int".to_string()],
        is_variadic: false,
    };
    let int_vs_void_ptr_b = CFnSignature {
        ret_type: "void".to_string(),
        params: vec!["void*".to_string()],
        is_variadic: false,
    };
    let variadic = CFnSignature {
        is_variadic: true,
        ..base.clone()
    };
    let empty_ret = CFnSignature {
        ret_type: String::new(),
        ..base.clone()
    };
    let unresolved_param = CFnSignature {
        params: vec!["<unresolved>".to_string(), "size_t".to_string()],
        ..base.clone()
    };

    assert!(!signatures_compatible(&base, &diff_arity));
    assert!(!signatures_compatible(&base, &diff_ret));
    assert!(!signatures_compatible(&int_vs_long_a, &int_vs_long_b));
    assert!(!signatures_compatible(&base, &diff_const));
    assert!(!signatures_compatible(
        &int_vs_void_ptr_a,
        &int_vs_void_ptr_b
    ));
    assert!(!signatures_compatible(&base, &variadic));
    assert!(!signatures_compatible(&base, &empty_ret));
    assert!(!signatures_compatible(&base, &unresolved_param));

    // Exact normalized match ignoring param names, extra spaces, volatile/__IO
    let parsed_a = extract_c_file(
        "a.h",
        "typedef int (*fp_a)(volatile uint8_t *  buf, __IO size_t len);",
    );
    let parsed_b = extract_c_file("b.h", "typedef int (*fp_b)(uint8_t* data, size_t n);");
    let sig_a = &parsed_a.fn_ptr_typedefs[0].sig;
    let sig_b = &parsed_b.fn_ptr_typedefs[0].sig;
    assert!(
        signatures_compatible(sig_a, sig_b),
        "expected compatible normalized signatures: {sig_a:?} vs {sig_b:?}"
    );
}

#[test]
fn f5_negative_unresolved_external_types_and_preprocessor_noise() {
    let repo = TempRepo::new("neg_unresolved");
    repo.write(
        "inc/ext.h",
        r#"
#ifdef USE_HAL_DRIVER
#define MY_MACRO(x) \
    ((x) + 1)
#endif

/*!< Doxygen header comment */
typedef struct {
    HAL_StatusTypeDef status; /*!< HAL status */
    UnknownFp cb;
    uint32_t ok;
} ext_ctx_t;
"#,
    );

    let g = build_graph_full(repo.path(), "f5_neg_unresolved").expect("build_graph_full");
    assert!(g.validate().is_ok(), "graph invalid: {:?}", g.validate());

    let unresolved_reasons: Vec<(&str, &str)> = g
        .unresolved
        .iter()
        .map(|u| (g.table.str(u.raw_target), g.table.str(u.provenance.reason)))
        .collect();
    assert!(
        unresolved_reasons.contains(&("HAL_StatusTypeDef", "c_unresolved_type")),
        "missing UnresolvedRef for HAL_StatusTypeDef: {unresolved_reasons:?}"
    );
    assert!(
        unresolved_reasons.contains(&("UnknownFp", "c_unresolved_type")),
        "missing UnresolvedRef for UnknownFp: {unresolved_reasons:?}"
    );
    assert!(
        !unresolved_reasons.iter().any(|(t, _)| *t == "uint32_t"),
        "primitive uint32_t must not be unresolved"
    );

    // No fabricated SymbolId for external types
    assert!(
        g.table
            .symbols
            .iter()
            .all(|s| g.table.str(s.name) != "HAL_StatusTypeDef"
                && g.table.str(s.name) != "UnknownFp"),
        "must not fabricate SymbolId for unresolved external types"
    );
}

#[test]
fn f5_c_incremental_equals_full_in_memory_and_deserialized() {
    let repo = TempRepo::new("inc_eq_full");
    repo.write(
        "inc/bus.h",
        r#"
#include <stdint.h>
typedef int8_t (*bmp280_read_fp)(uint8_t dev_addr, uint8_t reg_addr, uint8_t *data, uint16_t len);
"#,
    );
    repo.write(
        "inc/bmp280.h",
        r#"
#include "bus.h"
typedef struct {
    uint8_t dev_addr;
    bmp280_read_fp read;
} bmp280_t;
"#,
    );

    let g0 = build_graph_full(repo.path(), "f5_inc").expect("build g0");
    let g0_bytes = encode_graph(&g0);
    let g0_deser = decode_graph(&g0_bytes).expect("decode g0");

    // Mutate inc/bus.h while leaving inc/bmp280.h untouched
    repo.write(
        "inc/bus.h",
        r#"
#include <stdint.h>
typedef int8_t (*bmp280_read_fp)(uint8_t dev_addr, uint8_t reg_addr, uint8_t *data, uint16_t len, void *intf_ptr);
typedef int8_t (*bmp280_write_fp)(uint8_t dev_addr, uint8_t reg_addr, const uint8_t *data, uint16_t len);
"#,
    );

    let g_full = build_graph_full(repo.path(), "f5_inc").expect("build g_full");
    let full_bytes = encode_graph(&g_full);

    let (g_inc_mem, stats_mem) = update_graph_incremental(repo.path(), &g0).expect("inc in-memory");
    assert_eq!(stats_mem.files_reparsed, 1);
    assert_eq!(stats_mem.files_reused, 1);
    assert_eq!(g_inc_mem, g_full, "in-memory incremental != full");
    assert_eq!(encode_graph(&g_inc_mem), full_bytes);

    let (g_inc_deser, stats_deser) =
        update_graph_incremental(repo.path(), &g0_deser).expect("inc deserialized");
    assert_eq!(stats_deser.files_reparsed, 1);
    assert_eq!(stats_deser.files_reused, 1);
    assert_eq!(g_inc_deser, g_full, "deserialized incremental != full");
    assert_eq!(encode_graph(&g_inc_deser), full_bytes);
}

#[test]
fn f5_real_stm32_corpora_valid_and_deterministic() {
    let corpora = [
        "/home/rodrigues/stm32f411_bmp280",
        "/home/rodrigues/nucleo_f767zi_bmp280_mpu6050",
    ];
    for corpus in corpora {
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
        assert!(
            g1.edges.iter().all(|e| {
                if e.relation != EdgeKind::Callback {
                    return true;
                }
                !g1.edges.iter().any(|oe| {
                    oe.relation == EdgeKind::Owns
                        && oe.target == e.source
                        && g1.table.str(oe.provenance.extraction_rule) == "c.struct.field"
                })
            }),
            "normal c.struct.field fields must emit zero Callback edges on {corpus}"
        );

        let bmp_structs: Vec<SymbolId> = g1
            .table
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                s.kind == SemanticSymbolKind::Struct && g1.table.str(s.name) == "bmp280_t"
            })
            .map(|(i, _)| SymbolId(i as u32))
            .collect();
        assert!(
            !bmp_structs.is_empty(),
            "expected bmp280_t struct to be extracted on {corpus}"
        );
        let st = bmp_structs[0];
        for fn_field in ["read", "write", "delay_ms"] {
            let fid = find_owned_field(&g1, "bmp280_t", fn_field);
            let edge = find_owns_edge(&g1, st, fid);
            let rule = rule_of(&g1, edge);
            assert!(
                rule == "c.struct.fn_ptr_field" || rule == "c.struct.fn_ptr_typedef_field",
                "bmp280_t.{fn_field} on {corpus} expected fn-ptr rule, got {rule}"
            );
        }
        for norm_field in ["dev_addr", "t_fine"] {
            let fid = find_owned_field(&g1, "bmp280_t", norm_field);
            let edge = find_owns_edge(&g1, st, fid);
            assert_eq!(
                rule_of(&g1, edge),
                "c.struct.field",
                "bmp280_t.{norm_field} on {corpus} must be normal field"
            );
        }
    }
}

#[test]
fn f5_audit_g5_extern_c_and_const_typedef_param_fix() {
    // 1. extern "C" { ... } must NOT swallow header declarations
    let hdr = r#"
#ifdef __cplusplus
extern "C" {
#endif
typedef int8_t (*bus_read_fp)(const uint8_t reg, uint8_t *out);
typedef struct {
    uint8_t addr;
    bus_read_fp read;
} sensor_t;
#ifdef __cplusplus
}
#endif
"#;
    let parsed = extract_c_file("Core/Inc/sensor.h", hdr);
    assert!(
        parsed
            .fn_ptr_typedefs
            .iter()
            .any(|t| t.name == "bus_read_fp"),
        "extern C must not swallow typedef fn ptr"
    );
    assert!(
        parsed.symbols.iter().any(|s| s.name == "sensor_t"),
        "extern C must not swallow struct sensor_t"
    );

    // 2. Unnamed `const foo_t` vs `const bar_t` params must NOT match!
    let sig_src = r#"
typedef void (*cb_foo_t)(const foo_t);
typedef void (*cb_bar_t)(const bar_t);
"#;
    let sig_parsed = extract_c_file("sigs.h", sig_src);
    let cb_foo = sig_parsed
        .fn_ptr_typedefs
        .iter()
        .find(|t| t.name == "cb_foo_t")
        .expect("cb_foo_t");
    let cb_bar = sig_parsed
        .fn_ptr_typedefs
        .iter()
        .find(|t| t.name == "cb_bar_t")
        .expect("cb_bar_t");
    assert_eq!(cb_foo.sig.params, vec!["const foo_t"]);
    assert_eq!(cb_bar.sig.params, vec!["const bar_t"]);
    assert!(!signatures_compatible(&cb_foo.sig, &cb_bar.sig));
}

#[test]
#[ignore]
fn bench_f5_metrics() {
    let corpora = [
        ("stm32f411_bmp280", "/home/rodrigues/stm32f411_bmp280"),
        (
            "nucleo_f767zi_bmp280_mpu6050",
            "/home/rodrigues/nucleo_f767zi_bmp280_mpu6050",
        ),
    ];

    for (name, path) in corpora {
        let p = Path::new(path);
        if !p.exists() {
            continue;
        }
        let mut full_samples = Vec::with_capacity(5);
        let mut inc_samples = Vec::with_capacity(5);
        let g0 = build_graph_full(p, name).expect("warmup full");
        let b0 = encode_graph(&g0);
        let g1 = build_graph_full(p, name).expect("det full");
        let b1 = encode_graph(&g1);
        let det_equal = b0 == b1;

        for _ in 0..5 {
            let t0 = Instant::now();
            let _ = build_graph_full(p, name).expect("bench full");
            full_samples.push(t0.elapsed().as_secs_f64() * 1000.0);

            let t1 = Instant::now();
            let _ = update_graph_incremental(p, &g0).expect("bench inc");
            inc_samples.push(t1.elapsed().as_secs_f64() * 1000.0);
        }

        let structs = g0
            .table
            .symbols
            .iter()
            .filter(|s| s.kind == SemanticSymbolKind::Struct)
            .count();
        let fn_ptr_fields = g0
            .edges
            .iter()
            .filter(|e| {
                matches!(
                    rule_of(&g0, e),
                    "c.struct.fn_ptr_field" | "c.struct.fn_ptr_typedef_field"
                )
            })
            .count();
        let normal_fields = g0
            .edges
            .iter()
            .filter(|e| rule_of(&g0, e) == "c.struct.field")
            .count();

        println!(
            "F5_METRICS_JSON:{{\"repo\":\"{}\",\"files\":{},\"symbols\":{},\"structs\":{},\"fn_ptr_fields\":{},\"normal_fields\":{},\"unresolved\":{},\"full_ms_p50\":{:.3},\"inc_ms_p50\":{:.3},\"det_equal\":{}}}",
            name,
            g0.table.files.len(),
            g0.table.symbols.len(),
            structs,
            fn_ptr_fields,
            normal_fields,
            g0.unresolved.len(),
            p50_ms(full_samples),
            p50_ms(inc_samples),
            det_equal
        );
    }
}
