use super::*;

#[test]
fn mcp_managed_session_lifecycle_isolates_delta_and_seq() {
    let base = std::env::temp_dir().join(format!("zincos_mcp_managed_{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    let repo = base.join("repo");
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::write(
        repo.join("src/alpha.rs"),
        "pub fn managed_alpha_probe(x: u32) -> u32 {\n    x + 7\n}\n",
    )
    .unwrap();
    let idx = repo.join(".zincos/idx");
    fs::create_dir_all(idx.parent().unwrap()).unwrap();
    let inv = PathBuf::from(format!("{}.inv", idx.display()));
    let g = crate::scan::scan_dir_with_inv(&repo, Some(&inv));
    g.save(&idx).unwrap();

    let mut pool = RamPool::default();
    let mut mgr = SessionManager::default();
    let mut default_session = SessionState::new("managed-default");

    // tools/list advertises open/close/sid/ttl_secs and sid on loc/brief/ctx/extract.
    let parsed_tools = crate::json::parse(mcp_tools_list_json()).unwrap();
    let tools_arr = match parsed_tools.get("tools") {
        Some(crate::json::Value::Arr(a)) => a,
        other => panic!("expected tools array, got: {other:?}"),
    };
    for name in ["zincos_brief", "zincos_loc", "zincos_ctx", "zincos_extract"] {
        let tool_obj = tools_arr
            .iter()
            .find(|t| t.get("name").and_then(crate::json::Value::as_str) == Some(name))
            .unwrap_or_else(|| panic!("missing tool {name}"));
        assert!(
            tool_obj
                .get("inputSchema")
                .and_then(|s| s.get("properties"))
                .and_then(|p| p.get("sid"))
                .is_some(),
            "expected sid property on {name}"
        );
    }
    let sess_tool = tools_arr
        .iter()
        .find(|t| t.get("name").and_then(crate::json::Value::as_str) == Some("zincos_session"))
        .unwrap();
    let sess_props = sess_tool
        .get("inputSchema")
        .and_then(|s| s.get("properties"))
        .unwrap();
    assert!(sess_props.get("sid").is_some());
    assert!(sess_props.get("ttl_secs").is_some());

    // Validation errors for open/close.
    let bad_ttl = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open","ttl_secs":0}}}"#,
    )
    .unwrap();
    assert!(bad_ttl.contains("-32602"), "got: {bad_ttl}");

    let missing_close_sid = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"close"}}}"#,
    )
    .unwrap();
    assert!(
        missing_close_sid.contains("-32602"),
        "got: {missing_close_sid}"
    );

    let zero_close_sid = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"close","sid":0}}}"#,
    )
    .unwrap();
    assert!(zero_close_sid.contains("-32602"), "got: {zero_close_sid}");

    // Open sid=1 (default TTL) and sid=2 (custom TTL).
    let open1 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
    )
    .unwrap();
    assert!(
        open1.contains("\"isError\":false")
            && open1.contains(&format!(
                "sid=1 ttl_secs={} seq=0 active_sessions=1",
                DEFAULT_SESSION_TTL_SECS
            )),
        "got: {open1}"
    );

    let open2 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open","ttl_secs":120}}}"#,
    )
    .unwrap();
    assert!(
        open2.contains("\"isError\":false")
            && open2.contains("sid=2 ttl_secs=120 seq=0 active_sessions=2"),
        "got: {open2}"
    );

    // sid=1 first delta loc -> full hit, seq=1; second delta loc -> cached, seq=2.
    let loc1_a = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"managed_alpha_probe","repo":"{}","delta":true,"sid":1}}}}}}"#,
            jpath(&repo)
        ),
    )
    .unwrap();
    assert!(
        loc1_a.contains("\"isError\":false")
            && loc1_a.contains("src/alpha.rs")
            && !loc1_a.contains("1 cached"),
        "got: {loc1_a}"
    );

    let loc1_b = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"managed_alpha_probe","repo":"{}","delta":true,"sid":1}}}}}}"#,
            jpath(&repo)
        ),
    )
    .unwrap();
    assert!(
        loc1_b.contains("\"isError\":false") && loc1_b.contains("1 cached"),
        "got: {loc1_b}"
    );

    // sid=2 has isolated delta ledger: first delta loc returns full result (not cached from sid=1).
    let loc2_a = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"managed_alpha_probe","repo":"{}","delta":true,"sid":2}}}}}}"#,
            jpath(&repo)
        ),
    )
    .unwrap();
    assert!(
        loc2_a.contains("\"isError\":false")
            && loc2_a.contains("src/alpha.rs")
            && !loc2_a.contains("1 cached"),
        "got: {loc2_a}"
    );

    // brief, ctx, extract advance sid=2 seq on Ok, but not on Err.
    let brief2 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"managed_alpha_probe","repo":"{}","sid":2}}}}}}"#,
            jpath(&repo)
        ),
    )
    .unwrap();
    assert!(brief2.contains("\"isError\":false"), "got: {brief2}");

    let ctx2 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"managed_alpha_probe","repo":"{}","sid":2}}}}}}"#,
            jpath(&repo)
        ),
    )
    .unwrap();
    assert!(ctx2.contains("\"isError\":false"), "got: {ctx2}");

    let ext2_ok = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/alpha.rs:managed_alpha_probe","repo":"{}","sid":2}}}}}}"#,
            jpath(&repo)
        ),
    )
    .unwrap();
    assert!(ext2_ok.contains("\"isError\":false"), "got: {ext2_ok}");

    let ext2_err = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/alpha.rs:missing_symbol_xyz","repo":"{}","sid":2}}}}}}"#,
            jpath(&repo)
        ),
    )
    .unwrap();
    assert!(ext2_err.contains("\"isError\":true"), "got: {ext2_err}");

    // Status reports isolated seq per session.
    let st1 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"status","sid":1}}}"#,
    )
    .unwrap();
    assert!(
        st1.contains("\"isError\":false") && st1.contains("seq=2 "),
        "got: {st1}"
    );

    let st2 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"status","sid":2}}}"#,
    )
    .unwrap();
    assert!(
        st2.contains("\"isError\":false") && st2.contains("seq=4 "),
        "got: {st2}"
    );

    // Close sid=1 -> subsequent loc/status with sid=1 returns unknown session: 1.
    let close1 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"close","sid":1}}}"#,
    )
    .unwrap();
    assert!(
        close1.contains("\"isError\":false") && close1.contains("closed sid=1"),
        "got: {close1}"
    );

    let loc1_after_close = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":16,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"managed_alpha_probe","repo":"{}","sid":1}}}}}}"#,
            jpath(&repo)
        ),
    )
    .unwrap();
    assert!(
        loc1_after_close.contains("\"isError\":true")
            && loc1_after_close.contains("unknown session: 1"),
        "got: {loc1_after_close}"
    );

    let st1_after_close = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":17,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"status","sid":1}}}"#,
    )
    .unwrap();
    assert!(
        st1_after_close.contains("\"isError\":true")
            && st1_after_close.contains("unknown session: 1"),
        "got: {st1_after_close}"
    );

    // sid=2 and legacy calls without sid still succeed.
    let loc2_b = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":18,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"managed_alpha_probe","repo":"{}","delta":true,"sid":2}}}}}}"#,
            jpath(&repo)
        ),
    )
    .unwrap();
    assert!(
        loc2_b.contains("\"isError\":false") && loc2_b.contains("1 cached"),
        "got: {loc2_b}"
    );

    let legacy_loc = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":19,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"managed_alpha_probe","repo":"{}","delta":true}}}}}}"#,
            jpath(&repo)
        ),
    )
    .unwrap();
    assert!(
        legacy_loc.contains("\"isError\":false")
            && legacy_loc.contains("src/alpha.rs")
            && !legacy_loc.contains("1 cached"),
        "got: {legacy_loc}"
    );
    assert_eq!(default_session.next_seq.0, 0);

    // Re-opening after close issues sid=3 (never reuses 1).
    let open3 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
    )
    .unwrap();
    assert!(
        open3.contains("\"isError\":false")
            && open3.contains(&format!(
                "sid=3 ttl_secs={} seq=0 active_sessions=2",
                DEFAULT_SESSION_TTL_SECS
            )),
        "got: {open3}"
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn mcp_zincos_extract_failure_commits_nothing_and_status_reports_accounted_bytes() {
    let base = std::env::temp_dir().join(format!(
        "zincos_mcp_extract_atomic_ledger_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(base.join(".git/zincos")).unwrap();
    fs::create_dir_all(base.join("src")).unwrap();
    fs::write(
        base.join("src/lib.rs"),
        "pub fn valid_extract_target(x: usize) -> usize {\n    x + 1\n}\n",
    )
    .unwrap();

    let idx = base.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = None;
    let mut session = SessionState::new("extract-atomic-ledger");

    // Bad selector on an existing file (ok_count == 0) must not commit to session.ledger.
    let bad_sel = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/lib.rs:nonexistent_symbol","repo":"{}","delta":true}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    assert!(bad_sel.contains("\"isError\":true"), "got: {bad_sel}");
    assert_eq!(session.ledger.summary().entries, 0);
    assert_eq!(session.ledger.summary().accounted_bytes, 0);

    // Missing file (ok_count == 0) must not commit to session.ledger.
    let missing_file = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/missing.rs:foo","repo":"{}","delta":true}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    assert!(
        missing_file.contains("\"isError\":true"),
        "got: {missing_file}"
    );
    assert_eq!(session.ledger.summary().entries, 0);
    assert_eq!(session.ledger.summary().accounted_bytes, 0);

    let status_before = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"status"}}}"#,
    )
    .unwrap();
    assert!(
        status_before.contains("accounted_bytes=0") && status_before.contains("evictions=0"),
        "got: {status_before}"
    );

    // Valid extract commits to session.ledger and status reports accounted_bytes > 0.
    let ok_extract = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/lib.rs:valid_extract_target","repo":"{}","delta":true}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    assert!(
        ok_extract.contains("\"isError\":false") && ok_extract.contains("x + 1"),
        "got: {ok_extract}"
    );
    let summary = session.ledger.summary();
    assert_eq!(summary.entries, 1);
    assert!(summary.accounted_bytes > 0);

    let status_after = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"status"}}}"#,
    )
    .unwrap();
    assert!(
        status_after.contains(&format!("accounted_bytes={}", summary.accounted_bytes))
            && status_after.contains(&format!("evictions={}", summary.evictions)),
        "got: {status_after}"
    );

    let _ = fs::remove_dir_all(&base);
}
