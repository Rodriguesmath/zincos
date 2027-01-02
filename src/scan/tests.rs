use super::*;

#[test]
fn extract_def_and_imports_go_rust() {
    // Go methods & types
    assert_eq!(
        extract_def("func (s *Server) Handle(w ResponseWriter) {", Lang::Go),
        Some((Kind::Fn, "Handle".into(), true))
    );
    assert_eq!(
        extract_def("func helper() {}", Lang::Go),
        Some((Kind::Fn, "helper".into(), false))
    );
    assert_eq!(
        extract_def("type Config struct {", Lang::Go),
        Some((Kind::Class, "Config".into(), true))
    );
    assert_eq!(
        extract_def("type internalCfg struct {", Lang::Go),
        Some((Kind::Class, "internalCfg".into(), false))
    );
    assert_eq!(
        extract_def("pub unsafe fn raw_ptr() {", Lang::Rs),
        Some((Kind::Fn, "raw_ptr".into(), true))
    );
    assert_eq!(
        extract_def("export abstract class BaseSvc {", Lang::Js),
        Some((Kind::Class, "BaseSvc".into(), true))
    );
    // Go imports (single & block line)
    assert_eq!(
        extract_imports(r#"import "github.com/org/repo/pkg/router""#, Lang::Go),
        vec!["router"]
    );
    assert_eq!(
        extract_imports(r#"    mux "github.com/org/repo/http/mux""#, Lang::Go),
        vec!["mux"]
    );
    // Rust mod & grouped use
    assert_eq!(extract_imports("mod scanner;", Lang::Rs), vec!["scanner"]);
    assert_eq!(extract_imports("pub mod intel;", Lang::Rs), vec!["intel"]);
    assert_eq!(
        extract_imports("use crate::graph::{Graph, Kind, Op};", Lang::Rs),
        vec!["graph", "Graph", "Kind", "Op"]
    );
    // Rust defs
    assert_eq!(
        extract_def("pub(crate) async fn run_job() {}", Lang::Rs),
        Some((Kind::Fn, "run_job".into(), true))
    );
    assert_eq!(
        extract_def("pub trait Locator {", Lang::Rs),
        Some((Kind::Class, "Locator".into(), true))
    );
    assert_eq!(
        extract_def("pub enum Status {", Lang::Rs),
        Some((Kind::Type, "Status".into(), true))
    );
    // C functions
    assert_eq!(
        extract_def("int parse_packet(const char *buf) {", Lang::C),
        Some((Kind::Fn, "parse_packet".into(), true))
    );
    assert_eq!(
        extract_def("static void reset_state(void) {", Lang::C),
        Some((Kind::Fn, "reset_state".into(), false))
    );
    assert_eq!(extract_def("    if (ok) {", Lang::C), None);
    assert_eq!(
        extract_def("int forward_decl(int x);", Lang::C),
        Some((Kind::Fn, "forward_decl".into(), true))
    );
}

#[test]
fn binary_and_minified_guard_works() {
    assert!(is_binary_or_minified("abc\0def"));
    assert!(is_binary_or_minified(&"x".repeat(3000)));
    assert!(!is_binary_or_minified(
        "fn main() {\n    println!(\"ok\");\n}\n"
    ));
}

#[test]
fn gitignore_globs_negation_and_config_defs_work() {
    let ig = vec![
        "*.log".to_string(),
        "!keep.log".to_string(),
        "dist/**".to_string(),
    ];
    assert!(is_gitignored(&ig, "debug.log", "logs/debug.log"));
    assert!(!is_gitignored(&ig, "keep.log", "logs/keep.log"));
    assert!(is_gitignored(&ig, "app.js", "dist/app.js"));
    assert!(!is_gitignored(&ig, "app.js", "src/app.js"));

    assert_eq!(
        extract_def("CREATE TABLE IF NOT EXISTS users (id INT);", Lang::Sql),
        Some((Kind::Class, "users".into(), true))
    );
    assert_eq!(
        extract_def("CREATE FUNCTION calc_tax(x INT)", Lang::Sql),
        Some((Kind::Fn, "calc_tax".into(), true))
    );
    assert_eq!(
        extract_def("[dependencies]", Lang::Toml),
        Some((Kind::Type, "dependencies".into(), false))
    );
    assert_eq!(
        extract_def("export component AppWindow inherits Window {", Lang::Slint),
        Some((Kind::Class, "AppWindow".into(), true))
    );
}

#[test]
fn edge_cases_go_rust_ts_python() {
    // Go interfaces & generics
    assert_eq!(
        extract_def("type Reader interface {", Lang::Go),
        Some((Kind::Class, "Reader".into(), true))
    );
    assert_eq!(
        extract_def("func Map[T any](xs []T) []T {", Lang::Go),
        Some((Kind::Fn, "Map".into(), true))
    );
    // Rust const fn, macro_rules, associated fn
    assert_eq!(
        extract_def("pub const fn max_buf() -> usize { 4096 }", Lang::Rs),
        Some((Kind::Fn, "max_buf".into(), true))
    );
    assert_eq!(
        extract_def("macro_rules! my_vec {", Lang::Rs),
        Some((Kind::Fn, "my_vec".into(), true))
    );
    assert_eq!(
        extract_def("impl Server { fn start(&self) {", Lang::Rs),
        None
    );
    // TypeScript declare, enum, async export
    assert_eq!(
        extract_def("export declare function initApp(): void;", Lang::Js),
        Some((Kind::Fn, "initApp".into(), true))
    );
    assert_eq!(
        extract_def("export enum Mode {", Lang::Js),
        Some((Kind::Type, "Mode".into(), true))
    );
    assert_eq!(
        extract_def("export async function fetchData(url: string) {", Lang::Js),
        Some((Kind::Fn, "fetchData".into(), true))
    );
    // Python async def & class
    assert_eq!(
        extract_def("async def handle_request(req):", Lang::Py),
        Some((Kind::Fn, "handle_request".into(), false))
    );
    assert_eq!(
        extract_def("def _private_helper():", Lang::Py),
        Some((Kind::Fn, "_private_helper".into(), false))
    );
    assert_eq!(
        extract_def("class HttpAdapter(BaseAdapter):", Lang::Py),
        Some((Kind::Class, "HttpAdapter".into(), false))
    );
}

#[test]
fn scan_dir_with_inv_produces_valid_zinv3_index() {
    let tmp = std::env::temp_dir().join(format!("zincos_scan_z3_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("pkg")).unwrap();
    fs::write(tmp.join("pkg/auth.go"), "package pkg\n\ntype (\n\tTokenStore struct{}\n)\nfunc ValidateJWT(tok string) bool { return true }\n").unwrap();
    fs::write(
        tmp.join("pkg/render.ts"),
        "export abstract class View {\n  render(): void {}\n}\n",
    )
    .unwrap();
    let inv = tmp.join("idx.inv");
    let g = scan_dir_with_inv(&tmp, Some(&inv));
    assert!(g.nodes.iter().any(|n| n.name == "ValidateJWT"));
    assert!(g.nodes.iter().any(|n| n.name == "TokenStore"));
    assert!(g.nodes.iter().any(|n| n.name == "View"));
    let bytes = fs::read(&inv).unwrap();
    assert!(bytes.starts_with(b"ZINV3\0"), "expected ZINV3 magic");
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn scan_dir_with_inv_skips_worktrees_and_workspaces() {
    let tmp = std::env::temp_dir().join(format!("zincos_scan_skip_wt_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join(".worktrees/clone_a")).unwrap();
    fs::create_dir_all(tmp.join("workspaces/ws_b")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join(".worktrees/clone_a/ignored.rs"),
        "pub fn shadow_fn_one() {}\n",
    )
    .unwrap();
    fs::write(
        tmp.join("workspaces/ws_b/ignored.rs"),
        "pub fn shadow_fn_two() {}\n",
    )
    .unwrap();
    fs::write(tmp.join("src/main.rs"), "pub fn real_src_fn() {}\n").unwrap();
    let g = scan_dir_with_inv(&tmp, None);
    assert!(g.nodes.iter().any(|n| n.name == "real_src_fn"));
    assert!(!g.nodes.iter().any(|n| n.name == "shadow_fn_one"));
    assert!(!g.nodes.iter().any(|n| n.name == "shadow_fn_two"));
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn c_header_ignores_comments_and_extracts_typedefs_and_prototypes() {
    let content = fs::read_to_string("docs/v1.6/fixtures/c_header_sample.h").unwrap();
    let tmp = std::env::temp_dir().join(format!("zincos_c_hdr_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let hdr = tmp.join("sample.h");
    fs::write(&hdr, &content).unwrap();
    let g = scan_dir_with_inv(&tmp, None);
    let names: Vec<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
    // Negative cases: comment banners and function-like macros must not appear.
    assert!(
        !names.contains(&"Addresses"),
        "banner comment leaked: {names:?}"
    );
    assert!(
        !names.contains(&"Formulas"),
        "banner comment leaked: {names:?}"
    );
    assert!(!names.contains(&"BMP280_IS_ERR"), "macro leaked: {names:?}");
    // Positive cases: typedefs, function pointer typedef, prototypes.
    assert!(
        names.contains(&"bmp280_status_t"),
        "missing enum typedef: {names:?}"
    );
    assert!(
        names.contains(&"bmp280_t"),
        "missing struct typedef: {names:?}"
    );
    assert!(
        names.contains(&"bmp280_read_fp"),
        "missing fp typedef: {names:?}"
    );
    assert!(
        names.contains(&"bmp280_init"),
        "missing prototype: {names:?}"
    );
    assert!(
        names.contains(&"bmp280_read_data"),
        "missing multiline prototype: {names:?}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn tsx_arrow_and_default_export_parser() {
    let content = fs::read_to_string("docs/v1.6/fixtures/LoginPage_sample.tsx").unwrap();
    let tmp = std::env::temp_dir().join(format!("zincos_tsx_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    fs::write(tmp.join("LoginPage.tsx"), &content).unwrap();
    let g = scan_dir_with_inv(&tmp, None);
    let names: Vec<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
    // Negative cases: comments, strings, nested callbacks must not leak.
    assert!(
        !names.contains(&"FakeCommentedOut"),
        "comment leaked: {names:?}"
    );
    assert!(
        !names.contains(&"AlsoCommented"),
        "block comment leaked: {names:?}"
    );
    assert!(
        !names.contains(&"notASymbol"),
        "string literal leaked: {names:?}"
    );
    assert!(
        !names.contains(&"handleSubmit"),
        "nested callback leaked: {names:?}"
    );
    // Positive cases: interface, top-level arrow component, exported arrow component.
    assert!(
        names.contains(&"LoginProps"),
        "missing interface: {names:?}"
    );
    assert!(
        names.contains(&"LoginPage"),
        "missing arrow component: {names:?}"
    );
    assert!(
        names.contains(&"HelperBadge"),
        "missing exported arrow component: {names:?}"
    );
    // Anonymous default export.
    assert_eq!(
        extract_def("export default function() {", Lang::Js),
        Some((Kind::Fn, "default".into(), true))
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cpp_oop_class_members_out_of_line_methods_and_includes() {
    let tmp = std::env::temp_dir().join(format!("zincos_cpp_oop_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("inc")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("inc/DspEngine.hpp"),
        "class DspEngine\n{\npublic:\n    DspEngine();\n    ~DspEngine() = default;\n    void Init(float sr);\n    float ProcessSample(float x);\n    bool IsEnabled(void) const;\nprivate:\n    float sr_;\n    int (*cb_)(int);\n};\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/DspEngine.cpp"),
        "#include \"DspEngine.hpp\"\nDspEngine::DspEngine()\n    : sr_(48000.0f)\n{\n    Init(48000.0f);\n}\nDspEngine::~DspEngine() {}\nvoid DspEngine::Init(float sr) { sr_ = sr; }\nfloat DspEngine::ProcessSample(float x) {\n    if (x > 1.0f) { return 1.0f; }\n    return x;\n}\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/main.cpp"),
        "#include \"DspEngine.hpp\"\nstatic DspEngine gEngine;\nint main() {\n    gEngine.ProcessSample(0.5f);\n    return 0;\n}\n",
    )
    .unwrap();

    let g = scan_dir_with_inv(&tmp, None);
    let names: Vec<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"DspEngine"), "missing class: {names:?}");
    assert!(names.contains(&"~DspEngine"), "missing dtor: {names:?}");
    assert!(names.contains(&"Init"), "missing method Init: {names:?}");
    assert!(
        names.contains(&"ProcessSample"),
        "missing method ProcessSample: {names:?}"
    );
    assert!(
        names.contains(&"IsEnabled"),
        "missing const method: {names:?}"
    );
    assert!(
        !names.contains(&"cb_"),
        "fn pointer field leaked as fn: {names:?}"
    );
    assert!(
        !names.contains(&"sr_"),
        "init list member leaked as fn: {names:?}"
    );

    // Verify `#include "DspEngine.hpp"` created an import edge from src/main.cpp to DspEngine class/header.
    let main_id = g
        .nodes
        .iter()
        .position(|n| n.kind == Kind::File && n.path == "src/main.cpp")
        .unwrap() as u32;
    let dsp_cls_id = g
        .nodes
        .iter()
        .position(|n| n.kind == Kind::Class && n.name == "DspEngine")
        .unwrap() as u32;
    assert!(
        g.edges
            .iter()
            .any(|e| e.src == main_id && e.dst == dsp_cls_id),
        "expected import edge main.cpp -> DspEngine"
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn rust_midfile_cfg_test_fn_does_not_truncate_and_slint_global_indexed() {
    let tmp = std::env::temp_dir().join(format!("zincos_cfg_test_slint_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/server.rs"),
        "pub fn before_helper() {}\n\
         #[cfg(test)]\n\
         fn test_only_helper() {}\n\
         pub fn serve_mcp_after_helper() {}\n\
         #[cfg(test)]\n\
         mod tests {\n\
             #[test]\n\
             fn inside_test_mod() {}\n\
         }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/theme.slint"),
        "export global Pal {\n    out property <color> bg: #000;\n}\n\
         export component Icon inherits Image {}\n",
    )
    .unwrap();
    let g = scan_dir_with_inv(&tmp, None);
    let names: Vec<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"before_helper"), "names: {names:?}");
    assert!(
        names.contains(&"serve_mcp_after_helper"),
        "mid-file #[cfg(test)] fn truncated file: {names:?}"
    );
    assert!(
        !names.contains(&"test_only_helper"),
        "test helper should be skipped: {names:?}"
    );
    assert!(
        !names.contains(&"inside_test_mod"),
        "mod tests should still be skipped: {names:?}"
    );
    assert!(
        names.contains(&"Pal"),
        "Slint export global missing: {names:?}"
    );
    assert!(
        names.contains(&"Icon"),
        "Slint component missing: {names:?}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn monorepo_call_disambiguation_avoids_cross_package_homonym_spray() {
    let tmp = std::env::temp_dir().join(format!("zincos_monorepo_homonym_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("marketplace/src")).unwrap();
    fs::create_dir_all(tmp.join("lakehouse/scripts")).unwrap();
    fs::create_dir_all(tmp.join("lakehouse/tests")).unwrap();
    fs::write(
        tmp.join("marketplace/src/safety_gate.py"),
        "class ClinicalSafetyGateService:\n    def audit(self):\n        return True\n",
    )
    .unwrap();
    fs::write(
        tmp.join("marketplace/src/validator.py"),
        "from safety_gate import ClinicalSafetyGateService\ndef run():\n    return audit()\n",
    )
    .unwrap();
    fs::write(
        tmp.join("lakehouse/scripts/audit_bronze.py"),
        "def audit():\n    return 1\nresult = audit()\n",
    )
    .unwrap();
    fs::write(
        tmp.join("lakehouse/tests/test_bronze_audit.py"),
        "from audit_bronze import audit\ndef test_it():\n    assert audit() == 1\n",
    )
    .unwrap();

    let g = scan_dir_with_inv(&tmp, None);
    let mkt_audit = g
        .nodes
        .iter()
        .position(|n| n.name == "audit" && n.path == "marketplace/src/safety_gate.py")
        .expect("marketplace audit node") as u32;
    let callers_of_mkt: Vec<&str> = g
        .edges
        .iter()
        .filter(|e| e.op == Op::Call && e.dst == mkt_audit)
        .map(|e| g.nodes[e.src as usize].path.as_str())
        .collect();
    assert!(
        callers_of_mkt.contains(&"marketplace/src/validator.py"),
        "expected marketplace validator caller: {callers_of_mkt:?}"
    );
    assert!(
        !callers_of_mkt.contains(&"lakehouse/scripts/audit_bronze.py"),
        "local self-call in lakehouse sprayed into marketplace: {callers_of_mkt:?}"
    );
    assert!(
        !callers_of_mkt.contains(&"lakehouse/tests/test_bronze_audit.py"),
        "lakehouse test sprayed into marketplace: {callers_of_mkt:?}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

/// The index stores a definition line and nothing else, so every surface that has to say
/// how big a symbol is recomputes the end from the source. That recomputation has exactly
/// one job: never report a range that stops inside the thing it is describing, and never
/// swallow the next symbol's blank lines.
#[test]
fn def_spans_end_where_the_symbol_ends() {
    let py = "class AuthMgr:\n    pass\n\ndef verify_token(x):\n    if x:\n        return True\n    return False\n";
    let spans = def_spans(py, Lang::Py);
    assert_eq!(spans.len(), 2);
    assert_eq!(
        (spans[0].name.as_str(), spans[0].start, spans[0].end),
        ("AuthMgr", 1, 2)
    );
    assert_eq!(
        (spans[1].name.as_str(), spans[1].start, spans[1].end),
        ("verify_token", 4, 7)
    );
}

/// A method is nested inside its class, so the class's range has to survive the method's
/// start: indentation is the only nesting signal the line scanner has, and getting this
/// wrong makes every class look like a two-line declaration.
#[test]
fn a_nested_definition_does_not_end_its_container() {
    let py =
        "class Cache:\n    def get(self):\n        return 1\n\n    def put(self):\n        pass\n";
    let spans = def_spans(py, Lang::Py);
    let cache = spans.iter().find(|s| s.name == "Cache").expect("class");
    assert_eq!(
        (cache.start, cache.end),
        (1, 6),
        "class truncated by its own method: {cache:?}"
    );
    let get = spans.iter().find(|s| s.name == "get").expect("get");
    assert_eq!((get.start, get.end), (2, 3), "{get:?}");
    let put = spans.iter().find(|s| s.name == "put").expect("put");
    assert_eq!((put.start, put.end), (5, 6), "{put:?}");
}

/// A range that runs to end-of-file must still exclude trailing blank lines, and the
/// enclosing lookup must return the innermost definition rather than the outermost.
#[test]
fn enclosing_prefers_the_innermost_definition() {
    let py = "class A:\n    def m(self):\n        pass\n\n\n";
    let spans = def_spans(py, Lang::Py);
    let inner = enclosing_def(&spans, 3).expect("line 3 is inside m");
    assert_eq!(inner.name, "m");
    assert_eq!(inner.end, 3);
    assert!(enclosing_def(&spans, 99).is_none(), "line past eof");
}

/// A brace language has no dedent to read: a `struct` whose methods live in the following
/// `impl` has no same-indent successor, so the indentation rule ran the span to EOF
/// (`RegexCompiler` at 8 was reported as `L8-552` when it closes at 14).
#[test]
fn a_brace_definition_ends_at_its_closing_brace_not_at_eof() {
    let rs = "pub(super) struct S<'a> {\n    a: usize,\n    b: &'a str,\n}\n\nimpl<'a> S<'a> {\n    pub fn new() -> Self {\n        Self { a: 0, b: \"\" }\n    }\n}\n";
    let spans = def_spans(rs, Lang::Rs);
    let s = spans.iter().find(|s| s.name == "S").expect("struct S");
    assert_eq!((s.start, s.end), (1, 4), "struct span");
    let n = spans.iter().find(|s| s.name == "new").expect("fn new");
    assert_eq!((n.start, n.end), (7, 9), "method span");
}

/// Braces inside a literal are text, not structure. `'}'` used to close the block on its
/// own line (`L1-2` for a four-line function) and `'{'` opened one that never closed.
#[test]
fn braces_inside_literals_do_not_move_a_span() {
    let rs = "pub fn alpha() {\n    let c = '}';\n    let d = 1;\n}\n\npub fn beta() {\n    let e = '{';\n    let f = 2;\n}\n";
    let spans = def_spans(rs, Lang::Rs);
    let a = spans.iter().find(|s| s.name == "alpha").expect("alpha");
    assert_eq!((a.start, a.end), (1, 4));
    let b = spans.iter().find(|s| s.name == "beta").expect("beta");
    assert_eq!((b.start, b.end), (6, 9));

    let js = "function gamma() {\n  const s = \"}\";\n  return 1;\n}\n";
    let spans = def_spans(js, Lang::Js);
    assert_eq!(spans[0].end, 4);
}

/// Python 3 identifiers are Unicode. An ASCII-only predicate cut `verificar_ação` at the
/// `ç`: `sig` printed `verificar_a`, `loc` offered `f:verificar_a@2`, and asking for the
/// symbol by the name in the source answered `symbol not found`.
#[test]
fn a_unicode_identifier_is_kept_whole() {
    let py = "# Conversão de açaí\n\ndef verificar_ação(entrada):\n    resultado = entrada.strip()\n    return resultado\n";
    let spans = def_spans(py, Lang::Py);
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].name, "verificar_ação");
    assert_eq!((spans[0].start, spans[0].end), (3, 5));

    // ASCII is unchanged, and a leading digit is still not an identifier.
    assert_eq!(
        crate::scan::langs::take_ident("plain_name(1)").as_deref(),
        Some("plain_name")
    );
    assert_eq!(crate::scan::langs::take_ident("1abc"), None);
}

/// `#[cfg(test)] mod tests;` names another file: the rest of this one is production code.
/// The scanner stopped at the line, which cost every symbol after it -- twelve functions in
/// `src/grep/mod.rs`, 76 symbols across this repository's `mod.rs` files -- and nothing
/// said they were missing: `loc` answered with the three structs and `x` refused the names.
#[test]
fn rust_cfg_test_mod_declaration_does_not_end_the_file() {
    let tmp = std::env::temp_dir().join(format!("zincos_cfg_mod_decl_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/lib.rs"),
        "pub fn before_decl() {}\n\
         #[cfg(test)]\n\
         mod tests;\n\
         pub fn after_decl() {}\n",
    )
    .unwrap();
    // The block form is the one that ends the file: its tests live below the line.
    fs::write(
        tmp.join("src/block.rs"),
        "pub fn before_block() {}\n\
         #[cfg(test)]\n\
         mod tests {\n\
             #[test]\n\
             fn inner_test() {}\n\
         }\n\
         pub fn after_block() {}\n",
    )
    .unwrap();
    let g = scan_dir_with_inv(&tmp, None);
    let names: Vec<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
    assert!(
        names.contains(&"after_decl"),
        "a module declaration is not the end of the file: {names:?}"
    );
    assert!(
        !names.contains(&"inner_test"),
        "test code stays out: {names:?}"
    );
    assert!(
        !names.contains(&"after_block"),
        "a module block does end the file: {names:?}"
    );

    // The attribute also annotates items that are not functions. `#[cfg(test)] use ...;`
    // armed a skip that the next real function consumed.
    fs::write(
        tmp.join("src/uses.rs"),
        "use a::b;\n\
         #[cfg(test)]\n\
         use c::{d, e};\n\
         pub fn after_cfg_use() {}\n",
    )
    .unwrap();
    let g = scan_dir_with_inv(&tmp, None);
    let names: Vec<&str> = g.nodes.iter().map(|n| n.name.as_str()).collect();
    assert!(
        names.contains(&"after_cfg_use"),
        "a cfg(test) use arms nothing: {names:?}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

/// Property assignment is how Node code defines things: express's `lib/application.js`
/// (639 lines, the core of the framework) used to list two symbols because every method is
/// `app.foo = function foo ()`.
#[test]
fn js_property_assignments_are_definitions() {
    assert_eq!(
        extract_def("app.use = function use (fn, ...rest) {", Lang::Js),
        // A method on an object is a definition, but it is not a module export.
        Some((Kind::Fn, "use".into(), false))
    );
    assert_eq!(
        extract_def(
            "Router.prototype.handle = async function handle (req, res) {",
            Lang::Js
        ),
        Some((Kind::Fn, "handle".into(), false))
    );
    assert_eq!(
        extract_def(
            "exports.normalizeType = function normalizeType (type) {",
            Lang::Js
        ),
        Some((Kind::Fn, "normalizeType".into(), true))
    );
    // `module.exports = function init`: the function names itself, and it is the export.
    assert_eq!(
        extract_def("module.exports = function init (app) {", Lang::Js),
        Some((Kind::Fn, "init".into(), true))
    );
    assert_eq!(
        extract_def("const render = function (view) {", Lang::Js),
        Some((Kind::Fn, "render".into(), false))
    );
    assert_eq!(
        extract_def("const push = (item) => {", Lang::Js),
        Some((Kind::Fn, "push".into(), false))
    );

    // A value, a require and a comparison are not definitions, and a symbol that is not one
    // dilutes the ranking the way a wrong answer does.
    assert_eq!(extract_def("exports.version = '4.19.2';", Lang::Js), None);
    assert_eq!(extract_def("const fs = require('fs')", Lang::Js), None);
    assert_eq!(extract_def("if (a === b) {", Lang::Js), None);
    assert_eq!(extract_def("arr.length = 0", Lang::Js), None);
}
