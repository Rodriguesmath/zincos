use super::codec::{save_atomic, SEM_SCHEMA_VER};
use super::query::{
    format_json, format_text, load_or_build_sem_graph, query_explain, query_relations,
    query_sem_impact, resolve_query_symbol, sem_path_for, ExplainOpts, QueryError, RelationsOpts,
    SemImpactOpts,
};
use super::{build_full, build_graph_full};
use crate::json::{parse as parse_json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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
        let path = std::env::temp_dir().join(format!("zincos_f7_{label}_{pid}_{nanos}_{seq}"));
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

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn zincos_bin() -> PathBuf {
    if let Ok(p) = std::env::var("CARGO_BIN_EXE_zincos") {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return pb;
        }
    }
    let exe_name = format!("zincos{}", std::env::consts::EXE_SUFFIX);
    if let Ok(exe) = std::env::current_exe() {
        if let Some(profile_dir) = exe.parent().and_then(|p| p.parent()) {
            let candidate = profile_dir.join(&exe_name);
            if candidate.is_file() {
                return candidate;
            }
            static BUILD_BIN_ONCE: std::sync::Once = std::sync::Once::new();
            let is_release = profile_dir.file_name().and_then(|n| n.to_str()) == Some("release");
            let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            BUILD_BIN_ONCE.call_once(|| {
                let mut cmd = Command::new(env!("CARGO"));
                cmd.args(["build", "--locked", "--bin", "zincos"]);
                if is_release {
                    cmd.arg("--release");
                }
                if let Some(target_dir) = profile_dir.parent() {
                    cmd.env("CARGO_TARGET_DIR", target_dir);
                }
                let status = cmd
                    .current_dir(&manifest)
                    .status()
                    .expect("build zincos bin for tests");
                assert!(status.success(), "cargo build --bin zincos failed");
            });
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let debug = manifest.join("target").join("debug").join(&exe_name);
    if debug.is_file() {
        return debug;
    }
    manifest.join("target").join("release").join(exe_name)
}

fn as_arr(v: &Value) -> Option<&[Value]> {
    match v {
        Value::Arr(a) => Some(a.as_slice()),
        _ => None,
    }
}

fn as_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Num(n) if n.is_finite() => Some(*n as i64),
        _ => None,
    }
}

fn init_git_repo(dir: &Path) {
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .args(args)
            .current_dir(dir)
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {:?} failed", args);
    };
    run(&["init", "-q"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    run(&["add", "."]);
    run(&["commit", "-q", "-m", "init"]);
}

fn run_cli(cwd: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(zincos_bin())
        .args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .expect("spawn zincos");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn mcp_session(cwd: &Path, requests: &[String]) -> Vec<Value> {
    let mut child = Command::new(zincos_bin())
        .arg("mcp")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn zincos mcp");
    {
        let stdin = child.stdin.as_mut().expect("mcp stdin");
        for req in requests {
            writeln!(stdin, "{req}").expect("write mcp req");
        }
    }
    let output = child.wait_with_output().expect("wait mcp");
    assert!(
        output.status.success(),
        "mcp failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| parse_json(l).unwrap_or_else(|e| panic!("bad mcp json '{l}': {e}")))
        .collect()
}

fn extract_mcp_text(resp: &Value) -> (bool, String) {
    let res = resp.get("result").expect("mcp result object");
    let is_err = res
        .get("isError")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let text = res
        .get("content")
        .and_then(as_arr)
        .and_then(|arr| arr.first())
        .and_then(|item| item.get("text"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    (is_err, text)
}

fn write_decoder_fixture(tmp: &TempDir) {
    tmp.write(
        "src/lib.rs",
        r#"pub trait Decoder {
    fn decode(&self, data: &[u8]) -> usize;
}

pub struct H264;
impl Decoder for H264 {
    fn decode(&self, data: &[u8]) -> usize { data.len() }
}

pub struct VP9;
impl Decoder for VP9 {
    fn decode(&self, data: &[u8]) -> usize { data.len() / 2 }
}

pub fn run(dec: &dyn Decoder, data: &[u8]) -> usize {
    dec.decode(data)
}
"#,
    );
}

#[test]
fn f7_cli_mcp_json_parity_relations_explain_sem_impact() {
    let tmp = TempDir::new("parity");
    write_decoder_fixture(&tmp);
    let idx = tmp.path().join(".zincos.idx");
    init_git_repo(tmp.path());

    // Build base index only (do NOT pre-seed `.sem` so CLI and MCP both cold-build with identical repo_key!).
    let (rc, _out, err) = run_cli(tmp.path(), &["b", ".", "-o", idx.to_str().unwrap()]);
    assert_eq!(rc, 0, "build index failed: {err}");

    let repo_key = super::query::repo_key_for(tmp.path());
    let graph = build_graph_full(tmp.path(), &repo_key).expect("build semantic graph");

    let cases: Vec<(&str, Vec<&str>, String, String)> = vec![
        (
            "relations",
            vec![
                "relations",
                "Decoder::decode",
                "--format",
                "json",
                "-i",
                idx.to_str().unwrap(),
            ],
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"zincos_relations","arguments":{"symbol":"Decoder::decode","format":"json"}}}"#.to_string(),
            format_json(
                &query_relations(&graph, "Decoder::decode", &RelationsOpts::default())
                    .expect("query_relations"),
            ),
        ),
        (
            "explain",
            vec![
                "explain",
                "run",
                "--format",
                "json",
                "-i",
                idx.to_str().unwrap(),
            ],
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_explain","arguments":{"symbol":"run","format":"json"}}}"#.to_string(),
            format_json(
                &query_explain(&graph, "run", &ExplainOpts::default()).expect("query_explain"),
            ),
        ),
        (
            "sem-impact",
            vec![
                "sem-impact",
                "H264::decode",
                "--depth",
                "2",
                "--format",
                "json",
                "-i",
                idx.to_str().unwrap(),
            ],
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_sem_impact","arguments":{"symbol":"H264::decode","depth":2,"format":"json"}}}"#.to_string(),
            format_json(
                &query_sem_impact(
                    &graph,
                    "H264::decode",
                    &SemImpactOpts {
                        depth: 2,
                        limit: 50,
                    },
                )
                .expect("query_sem_impact"),
            ),
        ),
    ];

    let mcp_reqs: Vec<String> = cases.iter().map(|c| c.2.clone()).collect();
    let mcp_resps = mcp_session(tmp.path(), &mcp_reqs);
    assert_eq!(mcp_resps.len(), cases.len());

    for ((name, cli_args, _mcp_req, service_json), mcp_resp) in cases.iter().zip(mcp_resps.iter()) {
        let (rc, cli_out, cli_err) = run_cli(tmp.path(), cli_args);
        assert_eq!(rc, 0, "cli {name} failed: {cli_err}");
        let cli_json = cli_out.trim();
        let (is_err, mcp_text) = extract_mcp_text(mcp_resp);
        assert!(!is_err, "mcp {name} returned error: {mcp_text}");
        let mcp_json = mcp_text.trim();

        // Byte-for-byte parity across shared service, CLI, and MCP.
        assert_eq!(cli_json, mcp_json, "CLI vs MCP JSON mismatch for {name}");
        assert_eq!(
            cli_json,
            service_json.trim(),
            "CLI vs semantic::query JSON mismatch for {name}"
        );

        let parsed =
            parse_json(cli_json).unwrap_or_else(|e| panic!("invalid JSON for {name}: {e}"));
        let schema_ver = parsed
            .get("schema_version")
            .and_then(as_i64)
            .map(|v| v as u32);
        assert_eq!(
            schema_ver,
            Some(SEM_SCHEMA_VER as u32),
            "wrong schema_version for {name}"
        );
    }
}

#[test]
fn f7_explicit_ambiguity_and_reusable_paths() {
    let tmp = TempDir::new("ambiguity");
    tmp.write(
        "src/a.rs",
        "pub struct A;\nimpl A {\n    pub fn render(&self) -> u32 { 1 }\n}\n",
    );
    tmp.write(
        "src/b.rs",
        "pub struct B;\nimpl B {\n    pub fn render(&self) -> u32 { 2 }\n}\n",
    );

    let graph = build_graph_full(tmp.path(), "amb_repo").expect("build graph");
    let err = query_relations(&graph, "render", &RelationsOpts::default())
        .expect_err("bare render must be ambiguous");

    match &err {
        QueryError::Ambiguous { candidates, .. } => {
            assert_eq!(candidates.len(), 2);
            let paths: Vec<&str> = candidates.iter().map(|c| c.path.as_str()).collect();
            assert_eq!(paths, vec!["src/a.rs", "src/b.rs"]);
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }

    let text = err.format_text();
    assert!(text.contains("ERR:symbol_ambiguous:render"));
    assert!(text.contains("src/a.rs"));
    assert!(text.contains("src/b.rs"));

    let json_s = err.format_json();
    let parsed = parse_json(&json_s).expect("valid error JSON");
    assert_eq!(
        parsed.get("error").and_then(|v| v.as_str()),
        Some("ambiguous")
    );
    let cands = parsed
        .get("candidates")
        .and_then(as_arr)
        .expect("candidates array");
    assert_eq!(cands.len(), 2);

    // Disambiguated file-scoped query succeeds and emits repo-relative paths.
    let res = query_relations(&graph, "src/a.rs:A::render", &RelationsOpts::default())
        .expect("disambiguated query");
    assert_eq!(res.symbol.path, "src/a.rs");
    let json_ok = format_json(&res);
    let ok_val = parse_json(&json_ok).expect("valid ok JSON");
    assert_eq!(
        ok_val
            .get("symbol")
            .and_then(|s| s.get("path"))
            .and_then(|v| v.as_str()),
        Some("src/a.rs")
    );
}

#[test]
fn f7_incompatible_sem_version_rejected_without_silent_overwrite() {
    let tmp = TempDir::new("compat_v1");
    tmp.write("src/lib.rs", "pub fn ping() -> u32 { 42 }\n");
    let idx = tmp.path().join(".zincos.idx");
    let sem_path = sem_path_for(&idx);

    let v1_table = build_full(tmp.path(), "compat_repo").expect("build v1 table");
    save_atomic(&v1_table, &sem_path).expect("save v1 sem");
    let v1_bytes_before = fs::read(&sem_path).expect("read v1 bytes");

    let err = load_or_build_sem_graph(tmp.path(), &idx, "compat_repo", false)
        .expect_err("v1 .sem must be rejected when rebuild=false");
    assert!(
        err.message().contains("ERR:incompatible_sem"),
        "unexpected error: {}",
        err.message()
    );
    let v1_bytes_after = fs::read(&sem_path).expect("read v1 bytes after reject");
    assert_eq!(
        v1_bytes_before, v1_bytes_after,
        "v1 .sem file must not be overwritten silently"
    );

    // Explicit rebuild upgrades cleanly to v2.
    let g = load_or_build_sem_graph(tmp.path(), &idx, "compat_repo", true)
        .expect("rebuild=true must upgrade to v2");
    assert_eq!(g.table.schema_version, SEM_SCHEMA_VER);
    let loaded = load_or_build_sem_graph(tmp.path(), &idx, "compat_repo", false)
        .expect("rebuilt v2 .sem must load cleanly");
    assert_eq!(loaded.table.schema_version, SEM_SCHEMA_VER);
}

#[test]
fn f7_security_traversal_and_secrets_rejected() {
    let tmp = TempDir::new("security");
    tmp.write("src/lib.rs", "pub fn safe_fn() -> u32 { 1 }\n");
    let graph = build_graph_full(tmp.path(), "sec_repo").expect("build graph");

    for bad in [
        "../outside",
        "../outside:main",
        ".env",
        "secret.key",
        ".git/HEAD",
    ] {
        let err = resolve_query_symbol(&graph, bad)
            .expect_err(&format!("expected security rejection for '{bad}'"));
        assert!(
            matches!(err, QueryError::InvalidInput { .. }),
            "expected InvalidInput for '{bad}', got {err:?}"
        );
    }

    // Also verify CLI rejects traversal/secret symbol queries with exit code 2.
    let idx = tmp.path().join(".zincos.idx");
    for bad in ["../outside", ".env", "secret.key", ".git/HEAD"] {
        let (rc, _out, err) = run_cli(tmp.path(), &["relations", bad, "-i", idx.to_str().unwrap()]);
        assert_eq!(rc, 2, "CLI should reject '{bad}' with rc=2, err={err}");
    }
}

#[test]
fn f7_multirepo_mcp_repo_resolution() {
    let root = TempDir::new("multirepo");
    let repo_a = root.path().join("repo_a");
    let repo_b = root.path().join("repo_b");
    fs::create_dir_all(repo_a.join("src")).expect("create repo_a");
    fs::create_dir_all(repo_b.join("src")).expect("create repo_b");
    fs::write(
        repo_a.join("src/lib.rs"),
        "pub fn alpha_only() -> u32 { 1 }\n",
    )
    .unwrap();
    fs::write(
        repo_b.join("src/lib.rs"),
        "pub fn beta_only() -> u32 { 2 }\n",
    )
    .unwrap();
    init_git_repo(&repo_a);
    init_git_repo(&repo_b);

    // Windows paths contain backslashes; embedding them raw produces invalid JSON.
    let ra = crate::json::escape_str(&repo_a.to_string_lossy());
    let rb = crate::json::escape_str(&repo_b.to_string_lossy());

    let reqs = vec![
        // Missing required `symbol` -> JSON-RPC -32602 for all 3 tools
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"zincos_relations","arguments":{}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_explain","arguments":{}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_sem_impact","arguments":{}}}"#.to_string(),
        // Open session pinned to repo_a
        format!(r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"open","repo":"{ra}","sid":1}}}}}}"#),
        // Implicit session repo resolves alpha_only in repo_a
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_relations","arguments":{"symbol":"alpha_only","sid":1}}}"#.to_string(),
        // Explicit repo overrides session (beta_only in repo_b)
        format!(r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_relations","arguments":{{"symbol":"beta_only","repo":"{rb}","sid":1}}}}}}"#),
        format!(r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_explain","arguments":{{"symbol":"beta_only","repo":"{rb}","sid":1}}}}}}"#),
        format!(r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_sem_impact","arguments":{{"symbol":"beta_only","repo":"{rb}","sid":1}}}}}}"#),
    ];

    let resps = mcp_session(root.path(), &reqs);
    assert_eq!(resps.len(), reqs.len());

    // IDs 1..=3 must return -32602
    for resp in &resps[0..3] {
        let code = resp
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(as_i64);
        assert_eq!(code, Some(-32602), "expected -32602, got {resp:?}");
    }

    // Session open succeeds
    let (sess_err, sess_txt) = extract_mcp_text(&resps[3]);
    assert!(!sess_err, "session open failed: {sess_txt}");

    // Session-bound call resolves alpha_only in repo_a
    let (err_a, txt_a) = extract_mcp_text(&resps[4]);
    assert!(!err_a, "expected alpha_only via session: {txt_a}");
    assert!(txt_a.contains("alpha_only"));

    // Explicit repo overrides session to repo_b for all 3 tools
    for resp in &resps[5..8] {
        let (is_err, txt) = extract_mcp_text(resp);
        assert!(!is_err, "expected explicit repo_b success: {txt}");
        assert!(txt.contains("beta_only"));
    }
}

#[test]
fn f7_c_stm32_cli_smoke_if_present() {
    let stm32 = Path::new("/home/rodrigues/stm32f411_bmp280");
    if !stm32.exists() {
        return;
    }
    let scratch = TempDir::new("stm32_smoke");
    let idx = scratch.path().join("stm32.idx");

    let graph = load_or_build_sem_graph(stm32, &idx, "stm32f411_bmp280", true)
        .expect("build STM32 semantic graph in scratch");
    let res = query_relations(&graph, "bmp280_t::read", &RelationsOpts::default())
        .expect("query bmp280_t::read relations");
    assert!(
        res.edges.iter().any(|e| e.relation == "callback"),
        "expected callback edges for bmp280_t::read, got {:?}",
        res.edges
    );

    let json_s = format_json(&res);
    let parsed = parse_json(&json_s).expect("valid STM32 JSON");
    assert_eq!(
        parsed
            .get("schema_version")
            .and_then(as_i64)
            .map(|v| v as u32),
        Some(SEM_SCHEMA_VER as u32)
    );
}

#[test]
fn format_text_compacts_keys_and_dedups_adjacent_edges() {
    use super::query::{EdgeView, LocationView, QueryResult, SymbolSummary};
    let make_edge = |loc_line: u32| EdgeView {
        relation: "possible_target".to_string(),
        evidence: "ambiguous".to_string(),
        resolution: "indirect_possible_target".to_string(),
        source: "myrepo::src/drv.c::src/drv::drv::fn::init@90#0".to_string(),
        source_path: "src/drv.c".to_string(),
        source_line: 90,
        target: "myrepo::src/drv.c::src/drv::drv::fn::read_cb@366#0".to_string(),
        target_path: "src/drv.c".to_string(),
        target_line: 366,
        location: LocationView {
            path: "src/drv.c".to_string(),
            line: loc_line,
            end_line: loc_line,
        },
        extraction_rule: "c_call".to_string(),
        resolution_rule: "c_fnptr".to_string(),
        reason: "fnptr".to_string(),
        scope: "file".to_string(),
        alternative_targets: vec![],
    };
    let res = QueryResult {
        command: "sem-impact",
        symbol: SymbolSummary {
            id: 1,
            canonical_key: "myrepo::src/drv.c::src/drv::drv::fn::read_cb@366#0".to_string(),
            name: "read_cb".to_string(),
            path: "src/drv.c".to_string(),
            line: 366,
            kind: "fn".to_string(),
        },
        direction: "incoming",
        depth: 2,
        limit: 50,
        truncated: false,
        edges: vec![make_edge(105), make_edge(120)],
        unresolved: vec![],
    };
    let txt = format_text(&res);
    assert!(
        txt.contains("sem-impact drv::fn::read_cb (src/drv.c:366 [fn])"),
        "got:\n{txt}"
    );
    assert!(
        txt.contains("(drv::fn::init -> drv::fn::read_cb) [x2]"),
        "got:\n{txt}"
    );
    assert!(
        !txt.contains("myrepo::src/drv.c"),
        "redundant repo/path leaked:\n{txt}"
    );
    let js = format_json(&res);
    assert!(js.contains("myrepo::src/drv.c::src/drv::drv::fn::read_cb@366#0"));
}

#[test]
fn not_found_explains_rust_c_only_coverage_on_empty_or_python_query() {
    let empty_dir = TempDir::new("py_only_sem");
    fs::write(
        empty_dir.path().join("app.py"),
        "class Gate:\n    def audit(self): pass\n",
    )
    .unwrap();
    let g = build_graph_full(empty_dir.path(), "py_only_sem").unwrap();
    let ok = query_sem_impact(&g, "Gate.audit", &SemImpactOpts::default())
        .expect("Python Gate.audit resolved");
    assert_eq!(ok.symbol.name, "audit");
    let err = query_sem_impact(&g, "NonExistentSym", &SemImpactOpts::default()).unwrap_err();
    assert!(err
        .format_text()
        .starts_with("ERR:symbol_not_found:NonExistentSym"));
}
