use super::*;

#[test]
fn mcp_grep_supports_regex_paths_glob_context_and_no_trunc() {
    let base = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_grep_v16_{}", std::process::id())),
    );
    fs::create_dir_all(base.join("a")).unwrap();
    fs::create_dir_all(base.join("b")).unwrap();
    let long_line = format!("pub fn match_42_target() {{ /* {} */ }}\n", "x".repeat(160));
    fs::write(
        base.join("a/one.rs"),
        format!("// pre\n{long_line}// post\n"),
    )
    .unwrap();
    fs::write(base.join("b/two.rs"), "pub fn match_99_target() {}\n").unwrap();
    fs::write(base.join("b/skip.txt"), "match_77_target\n").unwrap();

    let idx = base.join(".zincos/idx");
    let mut pool = RamPool::default();
    let mut mgr = SessionManager::default();
    let mut sess = SessionState::new("mcp-grep-test");
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"match_\\d+_target","paths":["{}","{}"],"regex":true,"glob":"*.rs","context":1,"no_trunc":true}}}}}}"#,
        jpath(&base.join("a")),
        jpath(&base.join("b"))
    );
    let resp = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req).unwrap();
    assert!(
        resp.contains("a/one.rs"),
        "missing repo-relative prefix a/one.rs: {resp}"
    );
    assert!(
        resp.contains("b/two.rs"),
        "missing repo-relative prefix b/two.rs: {resp}"
    );
    assert!(
        resp.contains("match_42_target"),
        "missing a/one.rs hit: {resp}"
    );
    assert!(
        resp.contains("match_99_target"),
        "missing b/two.rs hit: {resp}"
    );
    assert!(
        !resp.contains("match_77_target"),
        "glob *.rs should exclude skip.txt: {resp}"
    );
    assert!(
        resp.contains("// pre"),
        "context=1 missing before-line: {resp}"
    );
    assert!(
        resp.contains(&"x".repeat(150)),
        "no_trunc must preserve >120 char line: {resp}"
    );
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn mcp_r01_find_and_grep_repo_relative_roundtrip_and_root_escape() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let parent = fresh_canon_dir(std::env::temp_dir().join(format!(
        "zincos_mcp_r01_{}_{}",
        std::process::id(),
        nanos
    )));
    let repo = parent.join("repo");
    let outside = parent.join("outside");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join("Core/Inc")).unwrap();
    fs::create_dir_all(repo.join("Drivers/Src")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(repo.join("Core/Inc/bmp280.h"), "int bmp280_init(void);\n").unwrap();
    fs::write(
        repo.join("Drivers/Src/spi.c"),
        "int HAL_SPI_Transmit(void) { return 0; }\n",
    )
    .unwrap();
    fs::write(
        outside.join("leak.c"),
        "int HAL_SPI_Transmit(void) { return 1; }\n",
    )
    .unwrap();

    let idx = parent.join(".zincos/idx"); // simulate server started outside `repo`
    let mut pool = RamPool::default();
    let mut mgr = SessionManager::default();
    let mut sess = SessionState::new("mcp-r01");

    // 1. zincos_find on subdir returns Core/Inc/bmp280.h
    let req_find = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_find","arguments":{{"pattern":".h","path":"{}"}}}}}}"#,
        jpath(&repo.join("Core"))
    );
    let resp_find =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_find).unwrap();
    assert!(resp_find.contains("Core/Inc/bmp280.h"), "got: {resp_find}");

    // 2. Round-trip emitted path directly into zincos_sig with explicit repo
    let req_sig = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_sig","arguments":{{"path":"Core/Inc/bmp280.h","repo":"{}"}}}}}}"#,
        jpath(&repo)
    );
    let resp_sig = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_sig).unwrap();
    assert!(
        resp_sig.contains("bmp280_init"),
        "round-trip sig failed: {resp_sig}"
    );

    // 3. zincos_grep with multiple subdirs preserves prefixes
    let req_grep = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"bmp280_init|HAL_SPI_Transmit","paths":["{}","{}"]}}}}}}"#,
        jpath(&repo.join("Core")),
        jpath(&repo.join("Drivers"))
    );
    let resp_grep =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_grep).unwrap();
    assert!(resp_grep.contains("Core/Inc/bmp280.h"), "got: {resp_grep}");
    assert!(resp_grep.contains("Drivers/Src/spi.c"), "got: {resp_grep}");

    // 4. Root mismatch / escape rejected cleanly
    let req_escape = format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"HAL_SPI_Transmit","path":"../outside","repo":"{}"}}}}}}"#,
        jpath(&repo)
    );
    let resp_escape =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_escape).unwrap();
    assert!(
        resp_escape.contains("escapes repository root") && resp_escape.contains("\"isError\":true"),
        "got: {resp_escape}"
    );

    let _ = fs::remove_dir_all(&parent);
}

#[test]
fn mcp_r02_r03_extract_qualified_and_ambiguous_symbols() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let repo = fresh_canon_dir(std::env::temp_dir().join(format!(
        "zincos_mcp_r02_{}_{}",
        std::process::id(),
        nanos
    )));
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("src/player.rs"),
        "pub struct A;\nimpl A { pub fn new() -> Self { Self } }\n\
         pub struct MpvPlayer;\nimpl MpvPlayer { pub fn new() -> Self { Self } }\n",
    )
    .unwrap();

    let idx = repo.join(".git/zincos/idx");
    let mut pool = RamPool::default();
    let mut mgr = SessionManager::default();
    let mut sess = SessionState::new("mcp-r02");

    // 1. Qualified Rust symbol via MCP zincos_extract
    let req_q = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/player.rs:MpvPlayer::new","repo":"{}"}}}}}}"#,
        jpath(&repo)
    );
    let resp_q = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_q).unwrap();
    assert!(
        resp_q.contains("MpvPlayer::new") && !resp_q.contains("\"isError\":true"),
        "got: {resp_q}"
    );

    // 2. Ambiguous unqualified symbol returns explicit ambiguity error with candidates
    let req_amb = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/player.rs:new","repo":"{}"}}}}}}"#,
        jpath(&repo)
    );
    let resp_amb = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_amb).unwrap();
    assert!(
        resp_amb.contains("ambiguous symbol 'new'")
            && resp_amb.contains("A::new")
            && resp_amb.contains("MpvPlayer::new")
            && resp_amb.contains("\"isError\":true"),
        "got: {resp_amb}"
    );

    // 3. Disambiguation via #2 succeeds
    let req_occ = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/player.rs:new#2","repo":"{}"}}}}}}"#,
        jpath(&repo)
    );
    let resp_occ = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_occ).unwrap();
    assert!(
        resp_occ.contains("MpvPlayer::new") && !resp_occ.contains("\"isError\":true"),
        "got: {resp_occ}"
    );

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn mcp_r07_r08_schemas_expose_repo_files_only_count() {
    let parsed = crate::json::parse(mcp_tools_list_json()).expect("tools/list must be valid JSON");
    let tools = parsed
        .get("tools")
        .and_then(|v| match v {
            crate::json::Value::Arr(a) => Some(a),
            _ => None,
        })
        .expect("tools array");
    let find_props = |tool_name: &str| {
        tools
            .iter()
            .find(|t| t.get("name").and_then(|n| n.as_str()) == Some(tool_name))
            .and_then(|t| t.get("inputSchema"))
            .and_then(|s| s.get("properties"))
            .expect(tool_name)
    };
    for name in ["zincos_sig", "zincos_anchor", "zincos_find", "zincos_grep"] {
        let props = find_props(name);
        assert!(props.get("repo").is_some(), "{name} schema missing 'repo'");
        assert!(props.get("sid").is_some(), "{name} schema missing 'sid'");
    }
    let grep_props = find_props("zincos_grep");
    assert!(
        grep_props.get("files_only").is_some(),
        "zincos_grep schema missing 'files_only'"
    );
    assert!(
        grep_props.get("count").is_some(),
        "zincos_grep schema missing 'count'"
    );
    let find_props_obj = find_props("zincos_find");
    assert!(
        find_props_obj.get("paths").is_some(),
        "zincos_find schema missing 'paths'"
    );
}

#[test]
fn mcp_r07_r08_dual_repo_homonymous_parity_and_precedence() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let parent = fresh_canon_dir(std::env::temp_dir().join(format!(
        "zincos_mcp_r07_{}_{}",
        std::process::id(),
        nanos
    )));
    let repo_a = parent.join("repo_a");
    let repo_b = parent.join("repo_b");
    fs::create_dir_all(repo_a.join(".git")).unwrap();
    fs::create_dir_all(repo_a.join("src")).unwrap();
    fs::create_dir_all(repo_b.join(".git")).unwrap();
    fs::create_dir_all(repo_b.join("src")).unwrap();

    fs::write(
        repo_a.join("src/app.rs"),
        "pub fn run() -> &'static str {\n    \"TOKEN_SHARED FROM_REPO_A\"\n}\n",
    )
    .unwrap();
    fs::write(
        repo_b.join("src/app.rs"),
        "pub fn run() -> &'static str {\n    let x = \"TOKEN_SHARED\";\n    \"TOKEN_SHARED FROM_REPO_B\"\n}\n",
    )
    .unwrap();

    // Helper to extract MCP result text content
    let extract_text = |resp: &str| -> String {
        let v = crate::json::parse(resp).expect("valid mcp json");
        v.get("result")
            .and_then(|r| r.get("content"))
            .and_then(|c| match c {
                crate::json::Value::Arr(a) => a.first(),
                _ => None,
            })
            .and_then(|item| item.get("text"))
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .to_string()
    };

    let idx = parent.join(".zincos/idx"); // server started in parent workspace containing 2 git repos
    let mut pool = RamPool::default();
    let mut mgr = SessionManager::default();
    let mut sess = SessionState::new("mcp-r07-parent");

    // 1. Without explicit repo or bound session, parent workspace MUST return explicit error (never pick wrong repo)
    for (tool, args_json) in [
        ("zincos_grep", r#"{"pattern":"TOKEN_SHARED","path":"src"}"#),
        ("zincos_find", r#"{"pattern":".rs","path":"src"}"#),
        ("zincos_sig", r#"{"path":"src/app.rs"}"#),
        ("zincos_anchor", r#"{"target":"src/app.rs:run"}"#),
        ("zincos_extract", r#"{"spec":"src/app.rs:run"}"#),
    ] {
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{tool}","arguments":{args_json}}}}}"#
        );
        let resp = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req).unwrap();
        assert!(
            resp.contains("missing repository context") && resp.contains("\"isError\":true"),
            "{tool} should fail without repo in parent workspace: {resp}"
        );
    }

    // 2. Explicit repo_a vs repo_b: CLI <-> MCP exact parity for grep (normal, files_only, count), find, sig, anchor
    let req_grep_a = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"TOKEN_SHARED","path":"src","repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let mcp_grep_a = extract_text(
        &mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_grep_a).unwrap(),
    );
    let cli_grep_a = tools::cmd_grep_in_repo(
        &repo_a,
        &repo_a,
        "TOKEN_SHARED",
        &[PathBuf::from("src")],
        &tools::GrepOpts::default(),
    )
    .unwrap()
    .out;
    assert_eq!(mcp_grep_a, cli_grep_a, "CLI/MCP grep mismatch for repo_a");
    assert!(mcp_grep_a.contains("FROM_REPO_A") && !mcp_grep_a.contains("FROM_REPO_B"));

    // files_only (-l) parity (literal & regex)
    let req_l = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"TOKEN_SHARED","path":"src","files_only":true,"repo":"{}"}}}}}}"#,
        jpath(&repo_b)
    );
    let mcp_l = extract_text(
        &mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_l).unwrap(),
    );
    let cli_l = tools::cmd_grep_in_repo(
        &repo_b,
        &repo_b,
        "TOKEN_SHARED",
        &[PathBuf::from("src")],
        &tools::GrepOpts {
            files_only: true,
            ..Default::default()
        },
    )
    .unwrap()
    .out;
    assert_eq!(mcp_l, cli_l, "CLI/MCP files_only mismatch");
    assert!(mcp_l.starts_with("src/app.rs\n-- 2 hits"));

    // count (-c) parity
    let req_c = format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"TOKEN_SHARED","path":"src","count":true,"repo":"{}"}}}}}}"#,
        jpath(&repo_b)
    );
    let mcp_c = extract_text(
        &mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_c).unwrap(),
    );
    let cli_c = tools::cmd_grep_in_repo(
        &repo_b,
        &repo_b,
        "TOKEN_SHARED",
        &[PathBuf::from("src")],
        &tools::GrepOpts {
            count_only: true,
            ..Default::default()
        },
    )
    .unwrap()
    .out;
    assert_eq!(mcp_c, cli_c, "CLI/MCP count mismatch");
    assert!(mcp_c.contains("src/app.rs: 2"));

    // files_only && count mutually exclusive -> -32602 error
    let req_bad_combo = format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"TOKEN_SHARED","files_only":true,"count":true,"repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let resp_bad =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_bad_combo).unwrap();
    assert!(
        resp_bad.contains("-32602") && resp_bad.contains("mutually exclusive"),
        "got: {resp_bad}"
    );

    // find parity
    let req_find_b = format!(
        r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_find","arguments":{{"pattern":".rs","path":"src","repo":"{}"}}}}}}"#,
        jpath(&repo_b)
    );
    let mcp_find_b = extract_text(
        &mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_find_b).unwrap(),
    );
    let cli_find_b = tools::cmd_find_in_repo(&repo_b, &repo_b, ".rs", &[PathBuf::from("src")])
        .unwrap()
        .out;
    assert_eq!(mcp_find_b, cli_find_b, "CLI/MCP find mismatch");

    // sig parity + isolation across homonymous files in repo_a vs repo_b
    let req_sig_a = format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_sig","arguments":{{"path":"src/app.rs","repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let req_sig_b = format!(
        r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_sig","arguments":{{"path":"src/app.rs","repo":"{}"}}}}}}"#,
        jpath(&repo_b)
    );
    let mcp_sig_a = extract_text(
        &mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_sig_a).unwrap(),
    );
    let mcp_sig_b = extract_text(
        &mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_sig_b).unwrap(),
    );
    assert!(
        mcp_sig_a.starts_with("src/app.rs 3L [sig]\n"),
        "got:\n{mcp_sig_a}"
    );
    assert!(
        mcp_sig_b.starts_with("src/app.rs 4L [sig]\n"),
        "got:\n{mcp_sig_b}"
    );

    // anchor parity + repo isolation
    let req_anch_b = format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_anchor","arguments":{{"target":"src/app.rs:run","repo":"{}"}}}}}}"#,
        jpath(&repo_b)
    );
    let mcp_anch_b = extract_text(
        &mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_anch_b).unwrap(),
    );
    assert!(
        mcp_anch_b.starts_with("src/app.rs#1-1 [unique]\n"),
        "got:\n{mcp_anch_b}"
    );

    // 3. Session precedence: open session bound to repo_a, verify fallback to session, then explicit repo_b overrides session
    let req_open = format!(
        r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"open","repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let open_txt = extract_text(
        &mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_open).unwrap(),
    );
    let sid_val: u64 = open_txt
        .split_whitespace()
        .find_map(|tok| tok.strip_prefix("sid="))
        .unwrap()
        .parse()
        .unwrap();

    let req_sess_grep = format!(
        r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"TOKEN_SHARED","path":"src","sid":{sid_val}}}}}}}"#
    );
    let txt_sess = extract_text(
        &mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_sess_grep).unwrap(),
    );
    assert!(
        txt_sess.contains("FROM_REPO_A") && !txt_sess.contains("FROM_REPO_B"),
        "session repo_a failed: {txt_sess}"
    );

    let req_override = format!(
        r#"{{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"TOKEN_SHARED","path":"src","sid":{sid_val},"repo":"{}"}}}}}}"#,
        jpath(&repo_b)
    );
    let txt_override = extract_text(
        &mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_override).unwrap(),
    );
    assert!(
        txt_override.contains("FROM_REPO_B") && !txt_override.contains("FROM_REPO_A"),
        "explicit repo must override session: {txt_override}"
    );

    // 4. Cross-repo escape rejected in sig & anchor
    let req_sig_esc = format!(
        r#"{{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{{"name":"zincos_sig","arguments":{{"path":"../repo_b/src/app.rs","repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let resp_sig_esc =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_sig_esc).unwrap();
    assert!(
        resp_sig_esc.contains("escapes repository root")
            && resp_sig_esc.contains("\"isError\":true"),
        "got: {resp_sig_esc}"
    );

    let req_anch_esc = format!(
        r#"{{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{{"name":"zincos_anchor","arguments":{{"target":"../repo_b/src/app.rs:run","repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let resp_anch_esc =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_anch_esc).unwrap();
    assert!(
        resp_anch_esc.contains("escapes repository root")
            && resp_anch_esc.contains("\"isError\":true"),
        "got: {resp_anch_esc}"
    );

    let _ = fs::remove_dir_all(&parent);
}

#[test]
fn mcp_r06_r09_hidden_and_regex_grouping_parity() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let repo = fresh_canon_dir(std::env::temp_dir().join(format!(
        "zincos_mcp_r06_{}_{}",
        std::process::id(),
        nanos
    )));
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    fs::create_dir_all(repo.join(".custom_hidden")).unwrap();
    fs::create_dir_all(repo.join("Core/Src")).unwrap();

    fs::write(repo.join(".github/workflows/ci.yml"), "run: pytest\n").unwrap();
    fs::write(repo.join(".custom_hidden/cfg.yml"), "run: pytest\n").unwrap();
    fs::write(repo.join(".env"), "SECRET=pytest\n").unwrap();
    fs::write(
        repo.join("Core/Src/init.c"),
        "void BMP280_Init(void) {}\nvoid HAL_Init(void) {}\n",
    )
    .unwrap();

    let idx = repo.join(".git/zincos/idx");
    let mut pool = RamPool::default();
    let mut mgr = SessionManager::default();
    let mut sess = SessionState::new("mcp-r06-r09");

    // 1. Default MCP grep finds .github/workflows/ci.yml, excludes .custom_hidden and .env
    let req_def = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"pytest","repo":"{}"}}}}}}"#,
        jpath(&repo)
    );
    let resp_def = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_def).unwrap();
    assert!(
        resp_def.contains(".github/workflows/ci.yml"),
        "got: {resp_def}"
    );
    assert!(
        !resp_def.contains(".custom_hidden") && !resp_def.contains(".env"),
        "got: {resp_def}"
    );

    // 2. hidden: true finds .custom_hidden/cfg.yml while still excluding .env
    let req_hid = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"pytest","hidden":true,"repo":"{}"}}}}}}"#,
        jpath(&repo)
    );
    let resp_hid = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_hid).unwrap();
    assert!(
        resp_hid.contains(".custom_hidden/cfg.yml"),
        "got: {resp_hid}"
    );
    assert!(!resp_hid.contains(".env"), "secret .env leaked: {resp_hid}");

    // 3. Regex grouping (BMP280|HAL)_Init works via MCP
    let req_rx = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"(BMP280|HAL)_Init","regex":true,"repo":"{}"}}}}}}"#,
        jpath(&repo)
    );
    let resp_rx = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_rx).unwrap();
    assert!(
        resp_rx.contains("BMP280_Init") && resp_rx.contains("HAL_Init"),
        "got: {resp_rx}"
    );

    // 4. Invalid regex returns explicit error via MCP
    let req_bad_rx = format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"(unclosed","regex":true,"repo":"{}"}}}}}}"#,
        jpath(&repo)
    );
    let resp_bad_rx =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_bad_rx).unwrap();
    assert!(
        resp_bad_rx.contains("unclosed group") && resp_bad_rx.contains("\"isError\":true"),
        "got: {resp_bad_rx}"
    );

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn mcp_extract_anchor_block_traversal_and_secrets_and_session_propagates_to_graph_tools() {
    let parent = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_sec_sess_{}", std::process::id())),
    );
    let repo_a = parent.join("repo_a");
    let repo_b = parent.join("repo_b");
    fs::create_dir_all(repo_a.join(".git")).unwrap();
    fs::create_dir_all(repo_a.join("src")).unwrap();
    fs::create_dir_all(repo_b.join(".git")).unwrap();
    fs::create_dir_all(repo_b.join("src")).unwrap();
    fs::write(parent.join("outside.txt"), "LEAKED_PARENT_SECRET\n").unwrap();
    fs::write(repo_a.join(".env"), "SECRET_KEY=topsecret123\n").unwrap();
    fs::write(
        repo_a.join("src/lib.rs"),
        "pub fn alpha_handler() -> u32 { 42 }\n",
    )
    .unwrap();
    fs::write(
        repo_b.join("src/lib.rs"),
        "pub fn beta_handler() -> u32 { 7 }\n",
    )
    .unwrap();

    let idx = parent.join(".zincos/idx");
    let mut pool = RamPool::default();
    let mut mgr = SessionManager::default();
    let mut sess = SessionState::new("mcp-sec");

    // 1. Path traversal (relative & absolute outside root) and .env secret access MUST be blocked in extract and anchor
    let req_trav = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"../outside.txt:1","repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let resp_trav =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_trav).unwrap();
    assert!(
        resp_trav.contains("\"isError\":true") && !resp_trav.contains("LEAKED_PARENT_SECRET"),
        "traversal leaked: {resp_trav}"
    );

    let req_abs_out = format!(
        r#"{{"jsonrpc":"2.0","id":101,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"{}/outside.txt:1","repo":"{}"}}}}}}"#,
        jpath(&parent),
        jpath(&repo_a)
    );
    let resp_abs_out =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_abs_out).unwrap();
    assert!(
        resp_abs_out.contains("\"isError\":true") && !resp_abs_out.contains("LEAKED_PARENT_SECRET"),
        "abs escape leaked: {resp_abs_out}"
    );

    let req_env_ex = format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":".env:1","repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let resp_env_ex =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_env_ex).unwrap();
    assert!(
        resp_env_ex.contains("\"isError\":true") && !resp_env_ex.contains("topsecret123"),
        ".env leaked in extract: {resp_env_ex}"
    );

    let req_env_an = format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_anchor","arguments":{{"target":".env:1","repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let resp_env_an =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_env_an).unwrap();
    assert!(
        resp_env_an.contains("\"isError\":true") && !resp_env_an.contains("topsecret123"),
        ".env leaked in anchor: {resp_env_an}"
    );

    // 2. temporal and impact without repo in multi-repo workspace MUST return missing repository context
    for (req_id, tool, ajson) in [
        (4, "zincos_temporal", r#"{"path":"src/lib.rs"}"#),
        (5, "zincos_impact", r#"{}"#),
    ] {
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":{req_id},"method":"tools/call","params":{{"name":"{tool}","arguments":{ajson}}}}}"#
        );
        let resp = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req).unwrap();
        assert!(
            resp.contains("missing repository context") && resp.contains("\"isError\":true"),
            "{tool}: {resp}"
        );
    }

    // 3. Invalid non-integer sid on session open returns -32602
    let req_bad_sid = format!(
        r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"open","repo":"{}","sid":"eval1"}}}}}}"#,
        jpath(&repo_a)
    );
    let resp_bad_sid =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_bad_sid).unwrap();
    assert!(
        resp_bad_sid.contains("-32602"),
        "expected -32602 for string sid on open: {resp_bad_sid}"
    );

    // 4. Valid session open with repo propagates to zincos_brief and zincos_counterfactual via sid
    let req_open = format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"open","repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let resp_open =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_open).unwrap();
    assert!(resp_open.contains("sid=1"), "got: {resp_open}");

    let req_brief = r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"zincos_brief","arguments":{"query":"alpha_handler","sid":1,"budget":400}}}"#;
    let resp_brief =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, req_brief).unwrap();
    assert!(
        resp_brief.contains("\"isError\":false") && resp_brief.contains("alpha_handler"),
        "brief via sid failed: {resp_brief}"
    );

    let req_cf = r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"zincos_counterfactual","arguments":{"target":"alpha_handler","sid":1}}}"#;
    let resp_cf = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, req_cf).unwrap();
    assert!(
        resp_cf.contains("\"isError\":false") && resp_cf.contains("matched_files=1"),
        "cf via sid failed: {resp_cf}"
    );

    // 5. System directory `repo="/etc"` (or `C:\Windows` on Windows) MUST be rejected on extract/grep/session open
    let sys_dir = if cfg!(windows) { r"C:\Windows" } else { "/etc" };
    let sys_spec = if cfg!(windows) {
        r"System32\drivers\etc\hosts:1-2"
    } else {
        "passwd:1-2"
    };
    let req_etc = format!(
        r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"{}","repo":"{}"}}}}}}"#,
        crate::json::escape_str(sys_spec),
        jpath(Path::new(sys_dir))
    );
    let resp_etc = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_etc).unwrap();
    assert!(
        resp_etc.contains("\"isError\":true") && !resp_etc.contains("root:"),
        "repo={sys_dir} leaked: {resp_etc}"
    );

    // 6. zincos_temporal rejects traversal and secret paths
    let req_temp_trav = format!(
        r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"zincos_temporal","arguments":{{"path":"../../../etc/passwd","repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let resp_temp_trav =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_temp_trav).unwrap();
    assert!(
        resp_temp_trav.contains("\"isError\":true"),
        "temporal traversal allowed: {resp_temp_trav}"
    );

    // 7. JSON-RPC empty object `{}` returns -32600 Invalid Request
    let resp_empty = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, "{}").unwrap();
    assert!(
        resp_empty.contains("-32600"),
        "empty json object should return -32600: {resp_empty}"
    );

    // 8. session save with bound sid writes inside session's active_repo, not CWD
    let req_save = r#"{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"save","sid":1,"session_id":"bound_check"}}}"#;
    let resp_save =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, req_save).unwrap();
    assert!(
        resp_save.contains(&jpath(&repo_a)) && resp_save.contains("bound_check.tsv"),
        "session save should target bound repo_a: {resp_save}"
    );

    let _ = fs::remove_dir_all(&parent);
}

#[test]
fn b02_mcp_session_and_memory_enforce_repo_gate_and_never_create_fake_git_dir() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let parent = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_b02_mcp_{}_{nanos}", std::process::id())),
    );
    let repo_a = parent.join("repo_a");
    let nongit = parent.join("non_git_dir");
    fs::create_dir_all(repo_a.join(".git")).unwrap();
    fs::create_dir_all(&nongit).unwrap();

    // Parent workspace contains a child git repo -> multi-repo workspace (not a repo).
    let idx = parent.join(".zincos/idx");
    let mut pool = RamPool::default();
    let mut mgr = SessionManager::default();
    let mut sess = SessionState::new("mcp-b02");

    // 1. zincos_session(save/status/reset/load, repo=sys_dir) MUST be rejected by the repo gate.
    let sys_dir = if cfg!(windows) { r"C:\Windows" } else { "/etc" };
    let sys_dir_json = jpath(Path::new(sys_dir));
    for (req_id, action) in [(1, "save"), (2, "status"), (3, "reset"), (4, "load")] {
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":{req_id},"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"{action}","repo":"{sys_dir_json}"}}}}}}"#
        );
        let resp = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req).unwrap();
        assert!(
            resp.contains("\"isError\":true") && resp.contains("not an allowed repository"),
            "session {action} repo={sys_dir} must be rejected by gate: {resp}"
        );
    }

    // 2. zincos_session(save) without repo/sid in multi-repo workspace MUST fail without creating .zincos/sessions.
    let req_save_parent = r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"save"}}}"#;
    let resp_save_parent =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, req_save_parent).unwrap();
    assert!(
        resp_save_parent.contains("\"isError\":true")
            && resp_save_parent.contains("missing repository context"),
        "session save in parent workspace must fail: {resp_save_parent}"
    );
    assert!(
        !parent.join(".zincos/sessions").exists(),
        "must not write .zincos/sessions in non-repo parent"
    );

    // 3. zincos_session(save) and zincos_memory(add) in /tmp/non_git_dir MUST use .zincos/ and NEVER create fake .git/!
    let req_save_ng = format!(
        r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"save","repo":"{}","session_id":"ng"}}}}}}"#,
        jpath(&nongit)
    );
    let resp_save_ng =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_save_ng).unwrap();
    assert!(
        resp_save_ng.contains("\"isError\":false")
            && resp_save_ng
                .replace("\\\\", "/")
                .contains(".zincos/sessions/ng.tsv"),
        "session save in non_git_dir should use .zincos: {resp_save_ng}"
    );
    assert!(
        !nongit.join(".git").exists(),
        "session save MUST NOT create fake .git directory in non-git dir"
    );

    let req_mem_ng = format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"add","repo":"{}","goal":"g","summary":"s"}}}}}}"#,
        jpath(&nongit)
    );
    let resp_mem_ng =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_mem_ng).unwrap();
    assert!(
        resp_mem_ng.contains("\"isError\":false") && nongit.join(".zincos/task_mem.tsv").is_file(),
        "memory add in non_git_dir should use .zincos: {resp_mem_ng}"
    );
    assert!(
        !nongit.join(".git").exists(),
        "memory add MUST NOT create fake .git directory in non-git dir"
    );

    // 4. M-01: zincos_find with glob only (no pattern) works; missing both pattern and glob returns -32602.
    fs::write(repo_a.join("schema.sql"), "SELECT 1;\n").unwrap();
    let req_glob = format!(
        r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_find","arguments":{{"glob":"*.sql","repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let resp_glob =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_glob).unwrap();
    assert!(
        resp_glob.contains("\"isError\":false") && resp_glob.contains("schema.sql"),
        "find glob-only should succeed: {resp_glob}"
    );
    let req_empty_find = format!(
        r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_find","arguments":{{"repo":"{}"}}}}}}"#,
        jpath(&repo_a)
    );
    let resp_empty_find =
        mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_empty_find).unwrap();
    assert!(
        resp_empty_find.contains("-32602"),
        "find without pattern or glob must return -32602: {resp_empty_find}"
    );

    let _ = fs::remove_dir_all(&parent);
}
