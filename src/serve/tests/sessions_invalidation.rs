use super::*;

#[test]
fn mcp_context_delta_envelope_turns_resync_and_failed_extract() {

    let base = std::env::temp_dir().join(format!(
        "zincos_mcp_context_delta_envelope_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(base.join(".git/zincos")).unwrap();
    fs::create_dir_all(base.join("src")).unwrap();
    fs::write(
        base.join("src/alpha.rs"),
        "pub fn alpha_delta_probe() -> usize {\n    42\n}\n",
    )
    .unwrap();
    fs::write(
        base.join("src/beta.rs"),
        "pub fn beta_delta_probe() -> usize {\n    alpha_delta_probe() + 1\n}\n",
    )
    .unwrap();

    let idx = base.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = None;
    let mut session = SessionState::new("envelope-test");

    // Verify tools/list exposes envelope, ack_seq, mode, scope on all 4 delta-capable tools.
    let list_raw = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        r#"{"jsonrpc":"2.0","id":0,"method":"tools/list"}"#,
    )
    .unwrap();
    let list_json = crate::json::parse(&list_raw).unwrap();
    let crate::json::Value::Arr(tools) = list_json
        .get("result")
        .and_then(|r| r.get("tools"))
        .expect("tools array")
    else {
        panic!("expected tools array");
    };
    for name in ["zincos_loc", "zincos_brief", "zincos_ctx", "zincos_extract"] {
        let tool_obj = tools
            .iter()
            .find(|t| t.get("name").and_then(|v| v.as_str()) == Some(name))
            .unwrap_or_else(|| panic!("missing tool {name}"));
        let props = tool_obj
            .get("inputSchema")
            .and_then(|s| s.get("properties"))
            .expect("properties");
        for prop in ["envelope", "ack_seq", "mode", "scope"] {
            assert!(
                props.get(prop).is_some(),
                "tool {name} missing property {prop}"
            );
        }
    }

    // Turn 1 (envelope: true) -> protocol_version:1, mode:"full", sequence:1, added:[...]
    let turn1_resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"alpha_delta_probe","repo":"{}","envelope":true}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env1 = parse_envelope_from_mcp(&turn1_resp);
    assert_eq!(
        env1.get("protocol_version").and_then(|v| v.as_usize()),
        Some(1)
    );
    assert_eq!(env1.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(env1.get("sequence").and_then(|v| v.as_usize()), Some(1));
    assert_eq!(
        env1.get("requires_resync").and_then(|v| v.as_bool()),
        Some(false)
    );
    let crate::json::Value::Arr(added1) = env1.get("added").expect("added") else {
        panic!("expected added array");
    };
    assert!(!added1.is_empty(), "expected non-empty added in {env1:?}");
    assert_eq!(session.next_seq.0, 1);

    // Turn 2 (envelope: true, ack_seq: 1) -> mode:"delta", added:[], unchanged_count > 0, sequence:2
    let turn2_resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"alpha_delta_probe","repo":"{}","envelope":true,"ack_seq":1}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env2 = parse_envelope_from_mcp(&turn2_resp);
    assert_eq!(env2.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(env2.get("sequence").and_then(|v| v.as_usize()), Some(2));
    assert_eq!(
        env2.get("requires_resync").and_then(|v| v.as_bool()),
        Some(false)
    );
    let crate::json::Value::Arr(added2) = env2.get("added").expect("added") else {
        panic!("expected added array");
    };
    assert!(added2.is_empty(), "expected empty added in {env2:?}");
    let unchanged2 = env2
        .get("unchanged_count")
        .and_then(|v| v.as_usize())
        .unwrap_or(0);
    assert!(unchanged2 > 0, "expected unchanged_count > 0 in {env2:?}");
    assert_eq!(session.next_seq.0, 2);

    // Turn 3 (replay/loss: ack_seq: 0 when next_seq == 2) -> mode:"full", requires_resync:true, sequence:3
    let turn3_resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"alpha_delta_probe","repo":"{}","envelope":true,"ack_seq":0}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env3 = parse_envelope_from_mcp(&turn3_resp);
    assert_eq!(env3.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(
        env3.get("requires_resync").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(env3.get("sequence").and_then(|v| v.as_usize()), Some(3));
    assert_eq!(session.next_seq.0, 3);

    // Turn 4 (failed tool call: zincos_extract on missing file with envelope: true) does NOT advance sequence.
    let failed_resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/missing.rs:nope","repo":"{}","envelope":true,"ack_seq":3}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    assert!(
        failed_resp.contains("\"isError\":true"),
        "got: {failed_resp}"
    );
    assert_eq!(session.next_seq.0, 3);

    // Verify brief, ctx, and extract also produce valid envelopes with scoped inputs and no double-seq advance in managed sessions.
    let mut pool = RamPool::default();
    let mut mgr = SessionManager::default();
    let mut default_session = SessionState::new("default-env");
    let open = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
    )
    .unwrap();
    assert!(open.contains("sid=1"));

    let brief_resp = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_delta_probe","repo":"{}","envelope":true,"sid":1,"scope":"task1"}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let brief_env = parse_envelope_from_mcp(&brief_resp);
    assert_eq!(brief_env.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(brief_env.get("sequence").and_then(|v| v.as_usize()), Some(1));
    assert_eq!(
        brief_env.get("scope").and_then(|v| v.as_str()),
        Some("task1")
    );

    let ctx_resp = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"alpha_delta_probe","repo":"{}","envelope":true,"ack_seq":1,"sid":1}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let ctx_env = parse_envelope_from_mcp(&ctx_resp);
    assert_eq!(ctx_env.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(ctx_env.get("sequence").and_then(|v| v.as_usize()), Some(2));
    let crate::json::Value::Arr(ctx_added) = ctx_env.get("added").expect("added") else {
        panic!("expected added array");
    };
    assert!(!ctx_added.is_empty(), "expected ctx added in {ctx_env:?}");

    let ext_resp = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/alpha.rs:alpha_delta_probe","repo":"{}","envelope":true,"ack_seq":2,"sid":1}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let ext_env = parse_envelope_from_mcp(&ext_resp);
    assert_eq!(ext_env.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(ext_env.get("sequence").and_then(|v| v.as_usize()), Some(3));
    let crate::json::Value::Arr(ext_added) = ext_env.get("added").expect("added") else {
        panic!("expected added array");
    };
    assert_eq!(ext_added.len(), 1);

    let ext_repeat = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/alpha.rs:alpha_delta_probe","repo":"{}","envelope":true,"ack_seq":3,"sid":1}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let ext_repeat_env = parse_envelope_from_mcp(&ext_repeat);
    assert_eq!(
        ext_repeat_env.get("sequence").and_then(|v| v.as_usize()),
        Some(4)
    );
    let crate::json::Value::Arr(ext_repeat_added) =
        ext_repeat_env.get("added").expect("added")
    else {
        panic!("expected added array");
    };
    assert!(ext_repeat_added.is_empty());
    assert_eq!(
        ext_repeat_env
            .get("unchanged_count")
            .and_then(|v| v.as_usize()),
        Some(1)
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn mcp_reload_generation_bump_forces_full_resync_even_with_valid_ack_seq() {
    let base = std::env::temp_dir().join(format!(
        "zincos_mcp_reload_resync_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(base.join(".git/zincos")).unwrap();
    fs::create_dir_all(base.join("src")).unwrap();
    fs::write(
        base.join("src/alpha.rs"),
        "pub fn reload_alpha_probe(x: u32) -> u32 {\n    x + 1\n}\n",
    )
    .unwrap();
    let idx = base.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = None;
    let mut session = SessionState::new("reload-resync");

    let turn1 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"reload_alpha_probe","repo":"{}","envelope":true}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env1 = parse_envelope_from_mcp(&turn1);
    assert_eq!(env1.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(
        env1.get("requires_resync").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(env1.get("sequence").and_then(|v| v.as_usize()), Some(1));
    assert_eq!(env1.get("generation").and_then(|v| v.as_usize()), Some(1));

    let turn2 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"reload_alpha_probe","repo":"{}","envelope":true,"ack_seq":1}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env2 = parse_envelope_from_mcp(&turn2);
    assert_eq!(env2.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(
        env2.get("requires_resync").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(env2.get("sequence").and_then(|v| v.as_usize()), Some(2));

    // Rebuild index after adding a new file -> check_reload bumps generation and fingerprint.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(
        base.join("src/beta.rs"),
        "pub fn reload_beta_probe(x: u32) -> u32 {\n    x + 2\n}\n",
    )
    .unwrap();
    rebuild_mcp_idx(&idx).unwrap();

    // Even with valid ack_seq == 2, next envelope:true query emits mode:"full" and requires_resync:true.
    let turn3 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"reload_alpha_probe","repo":"{}","envelope":true,"ack_seq":2}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env3 = parse_envelope_from_mcp(&turn3);
    assert_eq!(env3.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(
        env3.get("requires_resync").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(env3.get("sequence").and_then(|v| v.as_usize()), Some(3));
    assert_eq!(env3.get("generation").and_then(|v| v.as_usize()), Some(2));

    // Subsequent query with ack_seq == 3 resumes normal delta mode.
    let turn4 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"reload_alpha_probe","repo":"{}","envelope":true,"ack_seq":3}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env4 = parse_envelope_from_mcp(&turn4);
    assert_eq!(env4.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(
        env4.get("requires_resync").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(env4.get("sequence").and_then(|v| v.as_usize()), Some(4));

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn mcp_corrupt_bundle_reload_marks_resync_without_advancing_seq_and_recovers() {
    let base = std::env::temp_dir().join(format!(
        "zincos_mcp_corrupt_resync_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(base.join(".git/zincos")).unwrap();
    fs::create_dir_all(base.join("src")).unwrap();
    fs::write(
        base.join("src/alpha.rs"),
        "pub fn corrupt_resync_probe(x: u32) -> u32 {\n    x + 3\n}\n",
    )
    .unwrap();
    let idx = base.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();
    let bnd = bundle_path_for(&idx);
    let orig_bnd = fs::read(&bnd).unwrap();
    let repo_key = repo_key_str(&base);

    let mut ram = None;
    let mut session = SessionState::new("corrupt-resync");

    let turn1 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"corrupt_resync_probe","repo":"{}","envelope":true}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env1 = parse_envelope_from_mcp(&turn1);
    assert_eq!(env1.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(env1.get("sequence").and_then(|v| v.as_usize()), Some(1));
    assert_eq!(session.next_seq.0, 1);

    // Corrupt .bnd on disk -> reload fails, marks resync required, does NOT advance sequence.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&bnd, b"CORRUPT_ZBND1").unwrap();
    let failed = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"corrupt_resync_probe","repo":"{}","envelope":true,"ack_seq":1}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    assert!(failed.contains("\"isError\":true"), "got: {failed}");
    assert_eq!(session.next_seq.0, 1);
    assert!(session.is_resync_required(&repo_key));

    // Restore valid .bnd -> next envelope:true query emits requires_resync:true + mode:"full".
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&bnd, &orig_bnd).unwrap();
    let recovered = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"corrupt_resync_probe","repo":"{}","envelope":true,"ack_seq":1}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env3 = parse_envelope_from_mcp(&recovered);
    assert_eq!(env3.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(
        env3.get("requires_resync").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(env3.get("sequence").and_then(|v| v.as_usize()), Some(2));
    assert!(!session.is_resync_required(&repo_key));

    // Follow-up query with ack_seq == 2 returns to normal delta mode.
    let turn4 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"corrupt_resync_probe","repo":"{}","envelope":true,"ack_seq":2}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env4 = parse_envelope_from_mcp(&turn4);
    assert_eq!(env4.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(
        env4.get("requires_resync").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(env4.get("sequence").and_then(|v| v.as_usize()), Some(3));

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn mcp_file_modification_and_deletion_invalidates_cached_evidence_deterministically() {
    let base = std::env::temp_dir().join(format!(
        "zincos_mcp_file_invalidation_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(base.join(".git/zincos")).unwrap();
    fs::create_dir_all(base.join("src")).unwrap();
    let alpha_path = base.join("src/alpha.rs");
    fs::write(
        &alpha_path,
        "pub fn disk_inv_probe(x: u32) -> u32 {\n    x + 10\n}\n",
    )
    .unwrap();
    let idx = base.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = None;
    let mut session = SessionState::new("file-invalidation");

    // Turn 1: initial full delivery.
    let turn1 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","envelope":true}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env1 = parse_envelope_from_mcp(&turn1);
    assert_eq!(env1.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(env1.get("sequence").and_then(|v| v.as_usize()), Some(1));

    // Turn 2: unchanged -> Cached.
    let turn2 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","envelope":true,"ack_seq":1}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env2 = parse_envelope_from_mcp(&turn2);
    assert_eq!(env2.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(
        env2.get("unchanged_count").and_then(|v| v.as_usize()),
        Some(1)
    );
    let crate::json::Value::Arr(upd2) = env2.get("updated").expect("updated") else {
        panic!("expected updated array");
    };
    assert!(upd2.is_empty());

    // Immediate modification on disk (potentially same-second) -> invalidates Cached via content_revision.
    fs::write(
        &alpha_path,
        "pub fn disk_inv_probe(x: u32) -> u32 {\n    x + 99\n}\n",
    )
    .unwrap();
    let turn3 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","envelope":true,"ack_seq":2}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env3 = parse_envelope_from_mcp(&turn3);
    assert_eq!(env3.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(
        env3.get("unchanged_count").and_then(|v| v.as_usize()),
        Some(0)
    );
    let crate::json::Value::Arr(upd3) = env3.get("updated").expect("updated") else {
        panic!("expected updated array");
    };
    assert_eq!(upd3.len(), 1);

    // Turn 4: re-cached after Turn 3 commit.
    let turn4 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","envelope":true,"ack_seq":3}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env4 = parse_envelope_from_mcp(&turn4);
    assert_eq!(
        env4.get("unchanged_count").and_then(|v| v.as_usize()),
        Some(1)
    );

    // Delete file on disk -> file_mtime_ns=None & file_content_revision=None -> never Cached.
    fs::remove_file(&alpha_path).unwrap();
    let turn5 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","envelope":true,"ack_seq":4}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    let env5 = parse_envelope_from_mcp(&turn5);
    assert_eq!(env5.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(
        env5.get("unchanged_count").and_then(|v| v.as_usize()),
        Some(0)
    );
    let crate::json::Value::Arr(upd5) = env5.get("updated").expect("updated") else {
        panic!("expected updated array");
    };
    assert_eq!(upd5.len(), 1);

    // Text delta=true mode: prime -> cached -> delete -> stale (0 cached, 1 stale).
    fs::write(
        &alpha_path,
        "pub fn disk_inv_probe(x: u32) -> u32 {\n    x + 99\n}\n",
    )
    .unwrap();
    let text_prime = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","delta":true}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    assert!(text_prime.contains("1 new, 0 cached"), "got: {text_prime}");

    let text_cached = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","delta":true}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    assert!(text_cached.contains("0 new, 1 cached, 0 stale"), "got: {text_cached}");

    fs::remove_file(&alpha_path).unwrap();
    let text_deleted = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","delta":true}}}}}}"#,
            base.display()
        ),
    )
    .unwrap();
    assert!(text_deleted.contains("0 cached, 1 stale"), "got: {text_deleted}");

    let _ = fs::remove_dir_all(&base);
}

