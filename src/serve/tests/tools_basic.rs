use super::*;

#[test]
fn mcp_jsonrpc_protocol_and_fuzz_cases_work() {
    let mut ram = None;
    let mut session = SessionState::new("mcp-test");
    let work_dir = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_proto_dir_{}", std::process::id())),
    );
    fs::create_dir_all(&work_dir).unwrap();
    let fake_idx_buf = work_dir.join(".zincos/idx");
    let fake_idx = fake_idx_buf.as_path();
    let init = mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
    )
    .unwrap();
    assert!(
        init.contains("\"protocolVersion\":\"2024-11-05\"")
            && init.contains("\"statefulContext\"")
            && init.contains("\"id\":1")
    );
    assert!(mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
    )
    .is_none());
    let list = mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        r#"{"jsonrpc":"2.0","id":"abc","method":"tools/list"}"#,
    )
    .unwrap();
    assert!(
        list.contains("zincos_loc")
            && list.contains("zincos_sig")
            && list.contains("zincos_map")
            && list.contains("zincos_extract")
            && list.contains("\"delta\"")
            && list.contains("\"id\":\"abc\"")
    );
    let ping = mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#,
    )
    .unwrap();
    assert!(ping.contains("\"result\":{}"));
    let unkn = mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        r#"{"jsonrpc":"2.0","id":3,"method":"bogus"}"#,
    )
    .unwrap();
    assert!(unkn.contains("-32601"));
    // Parse error (-32700)
    let perr = mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        r#"{"jsonrpc":"2.0", broken"#,
    )
    .unwrap();
    assert!(perr.contains("-32700"), "got: {perr}");
    // Invalid request (-32600)
    let ireq = mcp_handle_line(&mut ram, &mut session, fake_idx, r#"[1, 2, 3]"#).unwrap();
    assert!(ireq.contains("-32600"), "got: {ireq}");
    // Missing required param (-32602)
    let mparam = mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_loc","arguments":{}}}"#,
    ).unwrap();
    assert!(mparam.contains("-32602"), "got: {mparam}");
    // Wrong param type (-32602)
    let btype = mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"zincos_loc","arguments":{"query":"foo","n":"ten"}}}"#,
    ).unwrap();
    assert!(btype.contains("-32602"), "got: {btype}");
    // Colliding key names inside nested arguments + \uXXXX escape
    let nested = mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"arguments":{"query":"{\"name\":\"fake\"} \u00e9","n":5},"name":"zincos_loc"}}"#,
    ).unwrap();
    assert!(
        nested.contains("\"isError\":true") && nested.contains("zincos b "),
        "got: {nested}"
    );

    // zincos_extract: missing spec (-32602) and valid file:symbol + file:a-b extraction
    let ex_missing = mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"zincos_extract","arguments":{}}}"#,
    ).unwrap();
    assert!(ex_missing.contains("-32602"), "got: {ex_missing}");
    let ex_tmp = work_dir.join(format!("zincos_mcp_ex_{}.py", std::process::id()));
    fs::write(
        &ex_tmp,
        "def alpha():\n    return 1\n\ndef beta(x):\n    y = x + 2\n    return y\n",
    )
    .unwrap();
    let ex_sym = mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"{}:beta","lean":true}}}}}}"#,
            jpath(&ex_tmp)
        ),
    ).unwrap();
    assert!(
        ex_sym.contains("\"isError\":false")
            && ex_sym.contains("def beta")
            && !ex_sym.contains("def alpha"),
        "got: {ex_sym}"
    );
    let ex_batch = mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"specs":["{0}:alpha","{0}:beta"],"lean":true}}}}}}"#,
            jpath(&ex_tmp)
        ),
    ).unwrap();
    assert!(
        ex_batch.contains("\"isError\":false")
            && ex_batch.contains("def alpha")
            && ex_batch.contains("def beta"),
        "got: {ex_batch}"
    );
    // Partial success in batch specs: valid symbol still returned alongside error line
    let ex_partial = mcp_handle_line(
        &mut ram,
        &mut session,
        fake_idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"specs":["{0}:missing_sym","{0}:beta"],"lean":true}}}}}}"#,
            jpath(&ex_tmp)
        ),
    ).unwrap();
    assert!(
        ex_partial.contains("\"isError\":false")
            && ex_partial.contains("def beta")
            && ex_partial.contains("E:"),
        "got: {ex_partial}"
    );
    let _ = fs::remove_file(&ex_tmp);

    // Stale RamIndex auto-rebuild in zincos_loc when a brand-new symbol is added to a git repo
    let stale_tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_stale_{}", std::process::id())),
    );
    fs::create_dir_all(stale_tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(stale_tmp.join("src")).unwrap();
    fs::write(stale_tmp.join("src/old.rs"), "pub fn old_marker() {}\n").unwrap();
    let stale_idx = stale_tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&stale_idx).unwrap();
    let mut live_ram = Some(RamIndex::load(&stale_idx).unwrap());
    let mut stale_session = SessionState::new("stale-test");
    fs::write(
        stale_tmp.join("src/new.rs"),
        "pub fn brand_new_mcp_symbol() -> u32 { 7 }\n",
    )
    .unwrap();
    let loc_fresh = mcp_handle_line(
        &mut live_ram,
        &mut stale_session,
        &stale_idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"brand_new_mcp_symbol","repo":"{}"}}}}}}"#,
            jpath(&stale_tmp)
        ),
    ).unwrap();
    assert!(
        loc_fresh.contains("\"isError\":false") && loc_fresh.contains("src/new.rs"),
        "got: {loc_fresh}"
    );
    let _ = fs::remove_dir_all(&stale_tmp);
}

#[test]
fn mcp_delta_loc_and_extract_multiturn_and_invalidation() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_delta_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    let auth_file = tmp.join("src/auth.rs");
    fs::write(
        &auth_file,
        "pub fn verify_session_token(tok: &str) -> bool {\n    !tok.is_empty()\n}\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/db.rs"),
        "pub fn query_rows(sql: &str) -> usize { sql.len() }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/router.rs"),
        "pub fn dispatch_route(path: &str) -> bool { !path.is_empty() }\n",
    )
    .unwrap();
    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = None;
    let mut session = SessionState::new("delta-multiturn");

    // Turn 0: delta=false preserves raw output without [delta: ...] and updates queries_count.
    let loc_raw = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}"}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        loc_raw.contains("src/auth.rs") && !loc_raw.contains("[delta:"),
        "got: {loc_raw}"
    );
    assert_eq!(session.ledger.summary().queries_count, 1);

    // Turn 1: zincos_loc delta=true -> new > 0, cached = 0
    let loc_t1 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        loc_t1.contains("src/auth.rs")
            && loc_t1.contains("[delta: 1 new, 0 cached, 0 stale | gen=1 | saved=0B]"),
        "got: {loc_t1}"
    );

    // Turn 2: zincos_loc delta=true -> new = 0, cached > 0, file line omitted
    let loc_t2 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        !loc_t2.contains("src/auth.rs")
            && loc_t2.contains("[delta: 0 new, 1 cached, 0 stale | gen=1 | saved="),
        "got: {loc_t2}"
    );
    assert!(loc_t2.len() < loc_t1.len());

    // Turn 1: zincos_extract delta=true -> new > 0, cached = 0
    let ex_t1 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/auth.rs:verify_session_token","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        ex_t1.contains("verify_session_token")
            && ex_t1.contains("!tok.is_empty()")
            && ex_t1.contains("[delta: 1 new, 0 cached, 0 stale | gen=1 | saved=0B]"),
        "got: {ex_t1}"
    );

    // Turn 2: zincos_extract delta=true -> new = 0, cached > 0, body omitted
    let ex_t2 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/auth.rs:verify_session_token","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        !ex_t2.contains("!tok.is_empty()")
            && ex_t2.contains("[delta: 0 new, 1 cached, 0 stale | gen=1 | saved="),
        "got: {ex_t2}"
    );
    assert!(ex_t2.len() < ex_t1.len());

    // Modify file on disk -> invalidates both zincos_loc and zincos_extract (stale > 0) and delivers new content
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(
        &auth_file,
        "pub fn verify_session_token(tok: &str) -> bool {\n    tok.len() > 4\n}\n",
    )
    .unwrap();

    let loc_t3 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        loc_t3.contains("src/auth.rs")
            && loc_t3.contains("[delta: 0 new, 0 cached, 1 stale | gen="),
        "got: {loc_t3}"
    );

    let ex_t3 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/auth.rs:verify_session_token","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        ex_t3.contains("tok.len() > 4")
            && ex_t3.contains("[delta: 0 new, 0 cached, 1 stale | gen="),
        "got: {ex_t3}"
    );

    // Brief and ctx delta multi-turn check
    let br_t1 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        br_t1.contains("LOC:") && br_t1.contains("cached, 0 stale | gen="),
        "got: {br_t1}"
    );
    let br_t2 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        !br_t2.contains("LOC:") && br_t2.contains("[delta: 0 new,") && br_t2.len() < br_t1.len(),
        "got: {br_t2}"
    );

    let ctx_t1 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        ctx_t1.contains("@ src/auth.rs") && ctx_t1.contains("[delta: 3 new, 0 cached, 0 stale"),
        "got: {ctx_t1}"
    );
    let ctx_t2 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        !ctx_t2.contains("@ src/auth.rs") && ctx_t2.contains("[delta: 0 new, 3 cached, 0 stale"),
        "got: {ctx_t2}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_delta_loc_rebuild_bumps_generation_and_invalidates_cached() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_delta_gen_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/a.rs"),
        "pub fn stable_alpha_fn() -> u32 { 1 }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/db.rs"),
        "pub fn db_connect_pool() -> u32 { 2 }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/net.rs"),
        "pub fn net_listen_tcp() -> u32 { 3 }\n",
    )
    .unwrap();
    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = Some(RamIndex::load(&idx).unwrap());
    let mut session = SessionState::new("delta-gen");
    sync_session_from_ram(&mut session, ram.as_ref().unwrap());
    assert_eq!(session.generation, 1);

    // Turn 1: cache src/a.rs at gen=1
    let r1 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"stable_alpha_fn","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        r1.contains("src/a.rs")
            && r1.contains("[delta: 1 new, 0 cached, 0 stale | gen=1 | saved=0B]"),
        "got: {r1}"
    );

    // Turn 2: cached at gen=1
    let r2 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"stable_alpha_fn","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        !r2.contains("src/a.rs") && r2.contains("[delta: 0 new, 1 cached, 0 stale | gen=1 |"),
        "got: {r2}"
    );

    // Add new file to repo and trigger auto-rebuild via 0hit query -> generation bumps to 2
    fs::write(
        tmp.join("src/b.rs"),
        "pub fn brand_new_delta_rebuild_sym() -> u32 { 2 }\n",
    )
    .unwrap();
    let r3 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"brand_new_delta_rebuild_sym","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(r3.contains("src/b.rs") && r3.contains("gen=2"), "got: {r3}");
    assert_eq!(session.generation, 2);
    assert_eq!(ram.as_ref().unwrap().generation, 2);

    // Re-query stable_alpha_fn -> previously Cached src/a.rs (gen=1) is now StaleIndexGen (stale > 0) at gen=2!
    let r4 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"stable_alpha_fn","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        r4.contains("src/a.rs")
            && r4.contains("[delta: 0 new, 0 cached, 1 stale | gen=2 | saved=0B]"),
        "got: {r4}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_memory_add_recall_clear_and_cross_repo_isolation() {
    let base = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_mem_{}", std::process::id())),
    );
    let repo_a = base.join("repo_a");
    let repo_b = base.join("repo_b");
    fs::create_dir_all(repo_a.join(".git/zincos")).unwrap();
    fs::create_dir_all(repo_b.join(".git/zincos")).unwrap();
    let idx_a = repo_a.join(".git/zincos/idx");

    let mut ram = None;
    let mut session = SessionState::new("mem-test");

    // tools/list includes zincos_memory.
    let list = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
    )
    .unwrap();
    assert!(
        list.contains("zincos_memory") && list.contains("\"plan\""),
        "got: {list}"
    );

    // Validation errors (-32602).
    let bad_action = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_memory","arguments":{"action":"bogus"}}}"#,
    )
    .unwrap();
    assert!(bad_action.contains("-32602"), "got: {bad_action}");
    let missing_summary = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_memory","arguments":{"action":"add","goal":"auth"}}}"#,
    )
    .unwrap();
    assert!(missing_summary.contains("-32602"), "got: {missing_summary}");

    // Add isolated entries to repo_a and repo_b.
    let add_a = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"add","repo":"{}","goal":"fix auth token","summary":"alpha_secret_jwt_fix","paths":["src/auth.rs"]}}}}}}"#,
            jpath(&repo_a)
        ),
    )
    .unwrap();
    assert!(
        add_a.contains("\"isError\":false") && add_a.contains("MEM+"),
        "got: {add_a}"
    );
    assert!(repo_a.join(".git/zincos/task_mem.tsv").is_file());

    let add_b = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"add","repo":"{}","goal":"fix auth token","summary":"beta_secret_oauth_fix","paths":["src/oauth.rs"]}}}}}}"#,
            jpath(&repo_b)
        ),
    )
    .unwrap();
    assert!(
        add_b.contains("\"isError\":false") && add_b.contains("MEM+"),
        "got: {add_b}"
    );
    assert!(repo_b.join(".git/zincos/task_mem.tsv").is_file());

    // Recall on repo_a returns only repo_a's note.
    let recall_a = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"recall","repo":"{}","query":"auth token","limit":5}}}}}}"#,
            jpath(&repo_a)
        ),
    )
    .unwrap();
    assert!(recall_a.contains("alpha_secret_jwt_fix"), "got: {recall_a}");
    assert!(
        !recall_a.contains("beta_secret_oauth_fix"),
        "cross-repo leak: {recall_a}"
    );

    // Recall on repo_b (using goal fallback when query is omitted) returns only repo_b's note.
    let recall_b = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"recall","repo":"{}","goal":"auth token"}}}}}}"#,
            jpath(&repo_b)
        ),
    )
    .unwrap();
    assert!(
        recall_b.contains("beta_secret_oauth_fix"),
        "got: {recall_b}"
    );
    assert!(
        !recall_b.contains("alpha_secret_jwt_fix"),
        "cross-repo leak: {recall_b}"
    );

    // Clear repo_a -> repo_a returns 0mem while repo_b remains intact.
    let clear_a = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"clear","repo":"{}"}}}}}}"#,
            jpath(&repo_a)
        ),
    )
    .unwrap();
    assert!(
        clear_a.contains("\"isError\":false") && clear_a.contains("MEM cleared"),
        "got: {clear_a}"
    );

    let recall_a_after = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"recall","repo":"{}","query":"auth token"}}}}}}"#,
            jpath(&repo_a)
        ),
    )
    .unwrap();
    assert!(
        recall_a_after.contains("0mem"),
        "expected empty after clear: {recall_a_after}"
    );

    let recall_b_after = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"recall","repo":"{}","query":"auth token"}}}}}}"#,
            jpath(&repo_b)
        ),
    )
    .unwrap();
    assert!(
        recall_b_after.contains("beta_secret_oauth_fix"),
        "repo_b should remain intact: {recall_b_after}"
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn mcp_counterfactual_and_temporal_via_handle_line() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_cf_temp_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::create_dir_all(tmp.join("tests")).unwrap();
    fs::write(
        tmp.join("src/core.rs"),
        "pub fn cf_target_fn(x: usize) -> usize { x + 1 }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/api.rs"),
        "pub fn handle_req(x: usize) -> usize { crate::core::cf_target_fn(x) }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("tests/core_test.rs"),
        "pub fn test_cf() { let _ = crate::core::cf_target_fn(1); }\n",
    )
    .unwrap();

    let git_ok = std::process::Command::new("git")
        .args(["init"])
        .current_dir(&tmp)
        .output()
        .is_ok_and(|o| o.status.success());
    assert!(git_ok, "git init required for temporal test");
    let _ = std::process::Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(&tmp)
        .output();
    let _ = std::process::Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(&tmp)
        .output();
    let _ = std::process::Command::new("git")
        .args(["add", "."])
        .current_dir(&tmp)
        .output();
    let _ = std::process::Command::new("git")
        .args(["commit", "-m", "feat: add cf_target_fn core module"])
        .current_dir(&tmp)
        .output();

    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();
    fs::write(
        format!("{}.hist", idx.display()),
        "CO\tsrc/core.rs\tsrc/api.rs\t1.500\nMSG\tsrc/core.rs\tcore target\n",
    )
    .unwrap();
    write_bundle(&idx).unwrap();

    let mut ram = None;
    let mut session = SessionState::new("cf-temp-test");

    // tools/list advertises both tools and prefetch parameter.
    let list = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
    )
    .unwrap();
    assert!(
        list.contains("zincos_counterfactual")
            && list.contains("zincos_temporal")
            && list.contains("\"prefetch\""),
        "got: {list}"
    );

    // Missing required params -> -32602
    let cf_missing = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_counterfactual","arguments":{}}}"#,
    )
    .unwrap();
    assert!(cf_missing.contains("-32602"), "got: {cf_missing}");

    let temp_missing = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_temporal","arguments":{}}}"#,
    )
    .unwrap();
    assert!(temp_missing.contains("-32602"), "got: {temp_missing}");

    // Valid zincos_counterfactual call
    let cf_resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_counterfactual","arguments":{{"target":"cf_target_fn","depth":2,"repo":"{}"}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(cf_resp.contains("\"isError\":false"), "got: {cf_resp}");
    assert!(
        cf_resp.contains("CF_TARGET: cf_target_fn"),
        "got: {cf_resp}"
    );
    assert!(
        cf_resp.contains("src/api.rs"),
        "expected direct caller: {cf_resp}"
    );
    assert!(
        cf_resp.contains("tests/core_test.rs"),
        "expected test caller: {cf_resp}"
    );
    assert!(cf_resp.contains("RISK:"), "got: {cf_resp}");

    // Valid zincos_temporal call
    let temp_resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_temporal","arguments":{{"path":"src/core.rs","limit":5,"repo":"{}"}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(temp_resp.contains("\"isError\":false"), "got: {temp_resp}");
    assert!(
        temp_resp.contains("TEMPORAL: src/core.rs"),
        "got: {temp_resp}"
    );
    assert!(
        temp_resp.contains("src/api.rs:1.50"),
        "expected cochange peer: {temp_resp}"
    );
    assert!(
        temp_resp.contains("HIST_TOKENS (2): core target"),
        "got: {temp_resp}"
    );
    assert!(
        temp_resp.contains("RECENT_COMMITS (1):"),
        "expected git log commit: {temp_resp}"
    );
    assert!(
        temp_resp.contains("feat: add cf_target_fn core module"),
        "got: {temp_resp}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_session_status_and_reset_work() {
    let base = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_session_{}", std::process::id())),
    );
    let repo_a = base.join("repo_a");
    let repo_b = base.join("repo_b");
    fs::create_dir_all(repo_a.join(".git/zincos")).unwrap();
    fs::create_dir_all(repo_a.join("src")).unwrap();
    fs::create_dir_all(repo_b.join(".git/zincos")).unwrap();
    fs::create_dir_all(repo_b.join("src")).unwrap();

    fs::write(
        repo_a.join("src/alpha.rs"),
        "pub fn alpha_session_fn(x: usize) -> usize { x + 1 }\n",
    )
    .unwrap();
    fs::write(
        repo_b.join("src/beta.rs"),
        "pub fn beta_session_fn(x: usize) -> usize { x + 2 }\n",
    )
    .unwrap();

    let idx_a = repo_a.join(".git/zincos/idx");
    let idx_b = repo_b.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx_a).unwrap();
    rebuild_mcp_idx(&idx_b).unwrap();

    let key_a = repo_key_str(&repo_a);
    let key_b = repo_key_str(&repo_b);

    let mut ram = None;
    let mut session = SessionState::new("session-control-test");

    // tools/list includes zincos_session with action and repo params.
    let list = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
    )
    .unwrap();
    assert!(list.contains("zincos_session"), "got: {list}");

    // Invalid action -> -32602
    let bad_action = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"bogus"}}}"#,
    )
    .unwrap();
    assert!(bad_action.contains("-32602"), "got: {bad_action}");

    // Populate ledger (delta=true) and comp_cache (brief) for both repos.
    let br_a = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_session_fn","repo":"{}","delta":true}}}}}}"#,
            jpath(&repo_a)
        ),
    )
    .unwrap();
    assert!(br_a.contains("\"isError\":false"), "got: {br_a}");

    let br_b = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_b,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"beta_session_fn","repo":"{}","delta":true}}}}}}"#,
            jpath(&repo_b)
        ),
    )
    .unwrap();
    assert!(br_b.contains("\"isError\":false"), "got: {br_b}");

    // Trigger a low_conf_streak > 0 using a 0hit plan query.
    let miss = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"nonexistent_session_sym_xyz","repo":"{}","plan":true}}}}}}"#,
            jpath(&repo_a)
        ),
    )
    .unwrap();
    assert!(miss.contains("\"isError\":false"), "got: {miss}");
    assert_eq!(session.low_conf_streak, 1);

    // Default status (no action) reports version, protocol, generation, ledger, comp_cache, streak.
    let status_default = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"zincos_session","arguments":{}}}"#,
    )
    .unwrap();
    assert!(
        status_default.contains("\"isError\":false"),
        "got: {status_default}"
    );
    assert!(
        status_default.contains(&format!("runtime_version={}", env!("CARGO_PKG_VERSION")))
            && status_default.contains("protocol_version=2025-06-18,2024-11-05")
            && status_default.contains(&format!("generation={}", session.generation))
            && status_default.contains("queries=3")
            && status_default.contains("comp_cache(entries=2")
            && status_default.contains("low_conf_streak=1"),
        "unexpected status output: {status_default}"
    );

    // Per-repo status reports that repo's generation.
    let status_repo_a = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"status","repo":"{}"}}}}}}"#,
            jpath(&repo_a)
        ),
    )
    .unwrap();
    assert!(
        status_repo_a.contains(&format!("generation={}", session.repo_generation(&key_a))),
        "got: {status_repo_a}"
    );

    // Repo-scoped reset invalidates only repo_a in ledger and comp_cache; keeps repo_b and streak.
    let reset_a = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"reset","repo":"{}"}}}}}}"#,
            jpath(&repo_a)
        ),
    )
    .unwrap();
    assert!(
        reset_a.contains("\"isError\":false") && reset_a.contains("SESSION reset repo="),
        "got: {reset_a}"
    );
    assert!(!session.ledger.has_path(&key_a, "src/alpha.rs"));
    assert!(session.ledger.has_path(&key_b, "src/beta.rs"));
    let gen_a = session.repo_generation(&key_a);
    let gen_b = session.repo_generation(&key_b);
    assert!(session
        .comp_cache
        .get_if_fresh(
            &key_a,
            "brief",
            "3:1500:exact:alpha_session_fn",
            gen_a,
            &repo_a
        )
        .is_none());
    assert!(session
        .comp_cache
        .get_if_fresh(
            &key_b,
            "brief",
            "3:1500:exact:beta_session_fn",
            gen_b,
            &repo_b
        )
        .is_some());
    assert_eq!(session.low_conf_streak, 1);

    // Full reset (no repo) clears ledger, comp_cache, and low_conf_streak.
    let reset_all = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"reset"}}}"#,
    )
    .unwrap();
    assert!(
        reset_all.contains("\"isError\":false") && reset_all.contains("SESSION reset all"),
        "got: {reset_all}"
    );
    let ledger_after = session.ledger.summary();
    assert_eq!(ledger_after.entries, 0);
    assert_eq!(ledger_after.bytes_delivered, 0);
    assert_eq!(ledger_after.bytes_saved, 0);
    assert_eq!(ledger_after.queries_count, 0);
    assert_eq!(session.comp_cache.stats(), (0, 0, 0));
    assert_eq!(session.low_conf_streak, 0);

    let status_after = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx_a,
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"status"}}}"#,
    )
    .unwrap();
    assert!(
        status_after.contains("ledger(entries=0 bytes_delivered=0 bytes_saved=0 queries=0)")
            && status_after.contains("comp_cache(entries=0 bytes=0 hits=0)")
            && status_after.contains("low_conf_streak=0"),
        "got: {status_after}"
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn mcp_zincos_session_save_and_load_roundtrip() {
    let tmp = fresh_canon_dir(std::env::temp_dir().join(format!(
        "zincos_mcp_session_save_load_{}",
        std::process::id()
    )));
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/alpha.rs"),
        "pub fn session_persist_probe(x: usize) -> usize { x + 1 }\n",
    )
    .unwrap();
    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();
    let repo_key = repo_key_str(&tmp);

    let mut ram1 = None;
    let mut session1 = SessionState::new("save-session");

    // Populate session1 ledger via delta=true query.
    let loc1 = mcp_handle_line(
        &mut ram1,
        &mut session1,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"session_persist_probe","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        loc1.contains("src/alpha.rs") && loc1.contains("[delta: 1 new"),
        "got: {loc1}"
    );
    assert_eq!(session1.ledger.summary().entries, 1);

    // Save with unsanitized session_id -> sanitized to `run_01.tsv` under `<idx_dir>/sessions/`.
    let save_resp = mcp_handle_line(
        &mut ram1,
        &mut session1,
        &idx,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"save","session_id":"../run_01!"}}}"#,
    )
    .unwrap();
    assert!(
        save_resp.contains("\"isError\":false") && save_resp.contains("SESSION saved id=run_01"),
        "got: {save_resp}"
    );
    let expected_tsv = tmp.join(".git/zincos/sessions/run_01.tsv");
    assert!(
        expected_tsv.is_file(),
        "expected TSV at {}",
        expected_tsv.display()
    );

    // Load into a brand-new session2 and verify ledger entries & delta cache hit.
    let mut ram2 = None;
    let mut session2 = SessionState::new("load-session");
    assert_eq!(session2.ledger.summary().entries, 0);

    let load_resp = mcp_handle_line(
        &mut ram2,
        &mut session2,
        &idx,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"load","session_id":"../run_01!"}}}"#,
    )
    .unwrap();
    assert!(
        load_resp.contains("\"isError\":false")
            && load_resp.contains("SESSION loaded id=run_01 loaded=1 entries=1"),
        "got: {load_resp}"
    );
    assert!(session2.ledger.has_path(&repo_key, "src/alpha.rs"));

    let loc2 = mcp_handle_line(
        &mut ram2,
        &mut session2,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"session_persist_probe","repo":"{}","delta":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        !loc2.contains("src/alpha.rs") && loc2.contains("[delta: 0 new, 1 cached, 0 stale"),
        "expected restored ledger to cache src/alpha.rs: {loc2}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_loc_zero_hit_reports_the_next_step_like_the_cli() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_zero_hit_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(tmp.join("src/a.rs"), "pub fn first_token() -> u32 { 1 }\n").unwrap();
    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();
    let mut ram = Some(RamIndex::load(&idx).unwrap());
    let mut session = SessionState::new("zero-hit");
    let resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"zzzznonexistenttermxxx","repo":"{}"}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    // A bare `0hit` reads as "the code does not exist". The CLI names the next step and
    // the agent-facing surface has to say the same thing; it used not to.
    assert!(
        resp.contains("no term matched the index"),
        "zincos_loc answers only a bare `0hit`: {resp}"
    );
    assert!(resp.contains("\"isError\":false"), "got: {resp}");
    let _ = fs::remove_dir_all(&tmp);
}

/// The output a caller already has is where a failing run is diagnosed, and until now the
/// MCP roster had no tool for it: `check` runs a command, which an MCP server should not
/// do on a model's behalf, so the same answer is offered over text the model brings.
#[test]
fn mcp_diagnose_prunes_a_log_and_names_the_frames() {
    let mut ram = None;
    let mut session = SessionState::new("mcp-diagnose");
    let dir = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_diag_{}", std::process::id())),
    );
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join(".git/zincos")).unwrap();
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("src/pager.rs"),
        "pub fn clamp_index(i: usize) -> usize {\n    i.min(3)\n}\n",
    )
    .unwrap();
    // A struct declared inside the function the frame is in: the nearest declaration above
    // the line is the struct, and naming it names the wrong thing entirely.
    fs::write(
        dir.join("src/worker.rs"),
        "pub fn run_job(n: usize) -> usize {\n    struct Ctx { n: usize }\n    let c = Ctx { n };\n    c.n.min(2)\n}\n",
    )
    .unwrap();
    let idx = dir.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let log = "    at Object.<anonymous> (/x/node_modules/dep/index.js:1:1)\\n\
               thread 'main' panicked at src/pager.rs:2:9:\\n\
               index out of bounds\\n\
               thread 'main' panicked at src/worker.rs:4:5:\\n\
               note: run with `RUST_BACKTRACE=1`\\n";
    let req = format!(
        r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_diagnose","arguments":{{"text":"{}","repo":"{}"}}}}}}"#,
        crate::json::escape_str(log),
        jpath(&dir)
    );
    let resp = mcp_handle_line(&mut ram, &mut session, &idx, &req).unwrap();
    assert!(resp.contains(r#""isError":false"#), "got: {resp}");
    // The dependency frame is collapsed, and the frame the index knows is named with its
    // symbol: that is the whole answer a caller needs next.
    assert!(
        !resp.contains("node_modules/dep/index.js:1:1"),
        "got: {resp}"
    );
    assert!(
        resp.contains("src/pager.rs#2 -> f:clamp_index@1"),
        "got: {resp}"
    );
    assert!(
        resp.contains("src/worker.rs#4 -> f:run_job@1"),
        "a frame names the function it is in, not the struct above it: {resp}"
    );
    assert!(!resp.contains("RUST_BACKTRACE"), "got: {resp}");
    let _ = fs::remove_dir_all(&dir);
}

/// `zincos_map` is the orientation call, and the only one that needs no index: the model
/// asks it before it knows any name to search for. Its rows must be spelled the way
/// `zincos_extract` reads them back, or the answer cannot be used without editing.
#[test]
fn zincos_map_answers_with_pasteable_repo_relative_rows() {
    let mut ram = None;
    let mut session = SessionState::new("mcp-map");
    let root = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_map_{}", std::process::id())),
    );
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("pkg")).unwrap();
    fs::write(root.join("pkg/entry.rs"), "fn main() {}\n").unwrap();
    fs::write(
        root.join("pkg/logic.rs"),
        "pub fn collect_spans() {}\npub fn merge_spans() {}\n",
    )
    .unwrap();
    let idx = root.join(".zincos/idx");

    let out = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_map","arguments":{{"dir":"pkg","limit":5,"repo":"{}"}}}}}}"#,
            // A Windows path is full of backslashes, and a JSON string that carries them raw
            // is a parse error rather than a repo.
            crate::cli::args::json_esc(&root.display().to_string())
        ),
    )
    .unwrap();
    assert!(
        out.contains("pkg/logic.rs: collect_spans,merge_spans"),
        "{out}"
    );
    assert!(out.contains("pkg/entry.rs"), "{out}");
    let _ = fs::remove_dir_all(&root);
}
