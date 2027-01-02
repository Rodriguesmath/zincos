use super::query::{query_relations, query_sem_impact, RelationsOpts, SemImpactOpts};
use super::{build_graph_full, encode_graph, update_graph_incremental, EdgeKind};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static ML_SEQ: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);
impl Scratch {
    fn new(tag: &str) -> Self {
        let id = ML_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("zincos_ml_{tag}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn write(&self, rel: &str, body: &str) {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, body).unwrap();
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn multi_lang_semantic_graph_covers_ten_languages_and_incremental_equals_full() {
    let dir = Scratch::new("all_langs");

    // Python: class + inheritance + import + typed method call
    dir.write(
        "app/service.py",
        "class BaseGate:\n    def check(self):\n        return True\nclass SafetyGate(BaseGate):\n    def audit(self, x):\n        return self.check()\n",
    );
    dir.write(
        "app/runner.py",
        "from app.service import SafetyGate\ndef run_all(gate: SafetyGate):\n    return gate.audit(1)\n",
    );

    // TypeScript: interface + implements + method call
    dir.write(
        "web/api.ts",
        "export interface Greeter {\n  greet(name: string): string;\n}\nexport class WebGreeter implements Greeter {\n  greet(name: string): string {\n    return name;\n  }\n}\n",
    );
    dir.write(
        "web/main.ts",
        "import { WebGreeter } from './api'\nexport function runWeb() {\n  const g = new WebGreeter()\n  return g.greet('ok')\n}\n",
    );

    // Go: struct + receiver method + call
    dir.write(
        "svc/server.go",
        "package svc\ntype Server struct {}\nfunc (s *Server) Handle() {}\nfunc Boot() {\n\ts := Server{}\n\ts.Handle()\n}\n",
    );

    // Java: interface + class implements + method
    dir.write(
        "jvm/Store.java",
        "interface Store {\n  void save();\n}\npublic class SqlStore implements Store {\n  public void save() {}\n}\n",
    );

    // C#: interface + class + method
    dir.write(
        "net/Worker.cs",
        "interface IJob { void Run(); }\npublic class Worker : IJob {\n  public void Run() {}\n}\n",
    );

    // Kotlin: class + fun
    dir.write("kt/Auth.kt", "class AuthService {\n  fun login() {}\n}\n");

    // PHP: class + method
    dir.write(
        "php/Order.php",
        "<?php\nclass OrderService {\n  public function submit() {}\n}\n",
    );

    // Ruby: class + inheritance + def
    dir.write(
        "rb/worker.rb",
        "class BaseWorker\nend\nclass MailWorker < BaseWorker\n  def perform\n  end\nend\n",
    );

    // Swift: protocol + struct + func
    dir.write(
        "ios/Client.swift",
        "protocol ApiClient {\n  func fetch()\n}\nstruct LiveClient: ApiClient {\n  func fetch() {}\n}\n",
    );

    // C++: class + inheritance + method
    dir.write(
        "cpp/Engine.hpp",
        "class BaseEngine {\npublic:\n  void tick() {}\n};\nclass AudioEngine : public BaseEngine {\npublic:\n  void process() {}\n};\n",
    );

    let full = build_graph_full(&dir.0, "ml_repo").expect("build full");
    assert!(
        full.validate().is_ok(),
        "validate failed: {:?}",
        full.validate().err()
    );
    full.table.verify_no_collisions().expect("zero collisions");

    // Verify Python typed method call resolved
    let py_impact = query_sem_impact(&full, "SafetyGate.audit", &SemImpactOpts::default())
        .expect("SafetyGate.audit");
    assert!(
        py_impact
            .edges
            .iter()
            .any(|e| e.relation == "method_call" && e.source.contains("run_all")),
        "expected run_all -> SafetyGate.audit, got: {:?}",
        py_impact.edges
    );

    // Verify TS interface implements + call
    let ts_rel =
        query_relations(&full, "WebGreeter", &RelationsOpts::default()).expect("WebGreeter");
    assert!(
        ts_rel.edges.iter().any(|e| e.relation == "implements"),
        "expected WebGreeter implements Greeter: {:?}",
        ts_rel.edges
    );
    let ts_impact = query_sem_impact(&full, "WebGreeter.greet", &SemImpactOpts::default())
        .expect("WebGreeter.greet");
    assert!(
        ts_impact.edges.iter().any(|e| e.source.contains("runWeb")),
        "expected runWeb -> WebGreeter.greet: {:?}",
        ts_impact.edges
    );

    // Verify all other 8 languages indexed their key symbols and relations
    for sym in [
        "Server",
        "Handle",
        "SqlStore",
        "Worker",
        "AuthService",
        "OrderService",
        "MailWorker",
        "LiveClient",
        "AudioEngine",
    ] {
        assert!(
            full.table
                .symbols
                .iter()
                .any(|s| full.table.str(s.name) == sym),
            "missing symbol {sym}"
        );
    }
    assert!(full
        .edges
        .iter()
        .any(|e| e.relation == EdgeKind::Implements));

    // Verify determinism & incremental == full byte-for-byte
    let b1 = encode_graph(&full);
    let (inc, stats) = update_graph_incremental(&dir.0, &full).expect("incremental");
    assert_eq!(stats.files_reparsed, 0);
    assert_eq!(stats.files_reused, 12);
    let b2 = encode_graph(&inc);
    assert_eq!(b1, b2, "incremental ZSEM bytes diverged from full build");
}

#[test]
fn purist_regressions_py_docstring_go_struct_lit_cpp_out_of_line() {
    let dir = Scratch::new("purist_fixes");
    dir.write(
        "fake.py",
        "\"\"\"\ndef fake_in_docstring():\n    return 1\n\"\"\"\ndef real_fn():\n    return 2\n",
    );
    dir.write(
        "srv.go",
        "package main\ntype Srv struct{}\nfunc (s *Srv) Run() {}\nfunc Start() {\n    s := &Srv{}\n    s.Run()\n}\n",
    );
    dir.write(
        "eng.cpp",
        "class Engine {\npublic:\n    void init();\n};\nvoid helper() {}\nvoid Engine::init() {\n    helper();\n}\n",
    );
    let g = build_graph_full(&dir.0, "purist").expect("build full");
    assert!(
        !g.table
            .symbols
            .iter()
            .any(|s| g.table.str(s.name) == "fake_in_docstring"),
        "docstring fake def leaked into symbols"
    );
    assert!(g
        .table
        .symbols
        .iter()
        .any(|s| g.table.str(s.name) == "real_fn"));

    let go_imp = query_sem_impact(&g, "Srv.Run", &SemImpactOpts::default()).expect("Srv.Run");
    assert!(
        go_imp
            .edges
            .iter()
            .any(|e| e.source.contains("Start") && e.relation == "method_call"),
        "expected Start -> Srv.Run, got: {:?}",
        go_imp.edges
    );

    let cpp_imp = query_sem_impact(&g, "helper", &SemImpactOpts::default()).expect("helper");
    assert!(
        cpp_imp
            .edges
            .iter()
            .any(|e| e.source.contains("Engine::fn::init")
                || e.source.contains("Engine::impl_method::init")),
        "expected Engine::init -> helper, got: {:?}",
        cpp_imp.edges
    );
}
