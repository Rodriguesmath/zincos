use super::*;

#[test]
fn mcp_session_metrics_are_aggregate_only_and_track_saturation() {
    let base = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_secret_metrics_repo_{}", std::process::id())),
    );
    fs::create_dir_all(base.join(".git/zincos")).unwrap();
    fs::create_dir_all(base.join("src")).unwrap();
    let secret_file = "src/confidential_vault.rs";
    let secret_sym = "ultra_secret_vault_token_991";
    fs::write(
        base.join(secret_file),
        format!("pub fn {secret_sym}(input: &str) -> bool {{\n    !input.is_empty()\n}}\n"),
    )
    .unwrap();
    let idx = base.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut pool = RamPool::default();
    let mut mgr = SessionManager::with_limits(crate::session::SessionLimits {
        max_sessions: 2,
        max_ledger_entries: 1,
        max_ledger_bytes: 16 * 1024,
        default_ttl_secs: 300,
    });
    let mut default_session = SessionState::new("metrics-default");

    let parse_metrics = |resp: &str| -> crate::json::Value {
        let outer = crate::json::parse(resp).expect("valid rpc json");
        let text = outer
            .get("result")
            .and_then(|r| r.get("content"))
            .and_then(|c| match c {
                crate::json::Value::Arr(a) => a.first(),
                _ => None,
            })
            .and_then(|item| item.get("text"))
            .and_then(crate::json::Value::as_str)
            .expect("metrics text payload");
        crate::json::parse(text).expect("metrics json")
    };

    // tools/list includes "metrics" in zincos_session action enum.
    let list = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
    )
    .unwrap();
    assert!(list.contains(r#""metrics""#), "got: {list}");

    // Initial metrics reflect zero activity and configured limits.
    let m0_resp = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"metrics"}}}"#,
    )
    .unwrap();
    let m0 = parse_metrics(&m0_resp);
    assert_eq!(
        m0.get("active_sessions").and_then(|v| v.as_usize()),
        Some(0)
    );
    assert_eq!(m0.get("total_opened").and_then(|v| v.as_usize()), Some(0));
    assert_eq!(m0.get("total_closed").and_then(|v| v.as_usize()), Some(0));
    assert_eq!(m0.get("total_queries").and_then(|v| v.as_usize()), Some(0));
    assert_eq!(m0.get("ram_pool_slots").and_then(|v| v.as_usize()), Some(0));
    assert_eq!(m0.get("max_sessions").and_then(|v| v.as_usize()), Some(2));
    assert_eq!(
        m0.get("max_ledger_entries").and_then(|v| v.as_usize()),
        Some(1)
    );
    assert_eq!(
        m0.get("max_ledger_bytes").and_then(|v| v.as_usize()),
        Some(16 * 1024)
    );
    assert_eq!(
        m0.get("default_ttl_secs").and_then(|v| v.as_usize()),
        Some(300)
    );

    // Open sid=1 and sid=2.
    for (req_id, expected_active) in [(3, 1usize), (4, 2usize)] {
        let open_resp = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":{req_id},"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"open"}}}}}}"#
            ),
        )
        .unwrap();
        assert!(
            open_resp.contains(&format!("active_sessions={expected_active}")),
            "got: {open_resp}"
        );
    }

    // Run sensitive queries on sid=1 and sid=2 (exceeding max_ledger_entries=1 on sid=1).
    let q1 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"{secret_sym}","repo":"{}","envelope":true,"sid":1}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    assert!(q1.contains("\"isError\":false"), "got: {q1}");

    let q2 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"{}/{secret_file}:{secret_sym}","envelope":true,"sid":1}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    assert!(q2.contains("\"isError\":false"), "got: {q2}");

    let q3 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"{secret_sym}","repo":"{}","envelope":true,"sid":2}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    assert!(q3.contains("\"isError\":false"), "got: {q3}");

    // Metrics reflect active sessions, queries, accounted bytes, ledger evictions, and pool slots,
    // without leaking any repo path, file name, or symbol name.
    let m1_resp = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"metrics"}}}"#,
    )
    .unwrap();
    let m1 = parse_metrics(&m1_resp);
    assert_eq!(
        m1.get("active_sessions").and_then(|v| v.as_usize()),
        Some(2)
    );
    assert_eq!(m1.get("total_opened").and_then(|v| v.as_usize()), Some(2));
    assert_eq!(m1.get("total_closed").and_then(|v| v.as_usize()), Some(0));
    assert_eq!(m1.get("total_queries").and_then(|v| v.as_usize()), Some(3));
    assert!(
        m1.get("total_accounted_bytes")
            .and_then(|v| v.as_usize())
            .is_some_and(|b| b > 0),
        "expected positive total_accounted_bytes: {m1_resp}"
    );
    assert_eq!(
        m1.get("total_ledger_evictions").and_then(|v| v.as_usize()),
        Some(1)
    );
    assert_eq!(m1.get("ram_pool_slots").and_then(|v| v.as_usize()), Some(1));

    let repo_str = base.display().to_string();
    for forbidden in [
        repo_str.as_str(),
        "zincos_secret_metrics_repo",
        secret_file,
        "confidential_vault",
        secret_sym,
        "pub fn",
    ] {
        assert!(
            !m1_resp.contains(forbidden),
            "metrics response leaked sensitive token '{forbidden}': {m1_resp}"
        );
    }

    // Open sid=3 at max_sessions=2 -> evicts oldest active session; then close sid=3.
    let open3 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
    )
    .unwrap();
    assert!(open3.contains("sid=3"), "got: {open3}");

    let close3 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"close","sid":3}}}"#,
    )
    .unwrap();
    assert!(close3.contains("closed sid=3"), "got: {close3}");

    let m2_resp = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"metrics"}}}"#,
    )
    .unwrap();
    let m2 = parse_metrics(&m2_resp);
    assert_eq!(
        m2.get("active_sessions").and_then(|v| v.as_usize()),
        Some(1)
    );
    assert_eq!(m2.get("total_opened").and_then(|v| v.as_usize()), Some(3));
    assert_eq!(m2.get("total_closed").and_then(|v| v.as_usize()), Some(1));
    assert_eq!(m2.get("total_evicted").and_then(|v| v.as_usize()), Some(1));

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn mcp_stateful_end_to_end_lifecycle_and_stateless_compat() {
    let base = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_e2e_lifecycle_{}", std::process::id())),
    );
    fs::create_dir_all(base.join(".git/zincos")).unwrap();
    fs::create_dir_all(base.join("src")).unwrap();
    fs::write(
        base.join("src/alpha.rs"),
        "pub fn alpha_lifecycle_probe(x: usize) -> usize {\n    x + 7\n}\n",
    )
    .unwrap();
    fs::write(
        base.join("src/beta.rs"),
        "pub fn beta_lifecycle_caller() -> usize {\n    crate::alpha::alpha_lifecycle_probe(3)\n}\n",
    )
    .unwrap();

    let idx = base.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut pool = RamPool::default();
    let mut mgr = SessionManager::default();
    let mut default_session = SessionState::new("stateless-compat");

    // 1. Open explicit managed session.
    let open_resp = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
    )
    .unwrap();
    assert!(
        open_resp.contains("\"isError\":false")
            && open_resp.contains("sid=1")
            && open_resp.contains("seq=0"),
        "got: {open_resp}"
    );

    // 2. zincos_brief(sid: 1, envelope: true, mode: "full") -> sequence 1, mode "full".
    let brief_full = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_lifecycle_probe","repo":"{}","sid":1,"envelope":true,"mode":"full"}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    let env1 = parse_envelope_from_mcp(&brief_full);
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

    // 3. zincos_brief(sid: 1, envelope: true, mode: "delta", ack_seq: 1) -> delta, unchanged_count > 0.
    let brief_delta = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_lifecycle_probe","repo":"{}","sid":1,"envelope":true,"mode":"delta","ack_seq":1}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    let env2 = parse_envelope_from_mcp(&brief_delta);
    assert_eq!(env2.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(env2.get("sequence").and_then(|v| v.as_usize()), Some(2));
    assert_eq!(
        env2.get("requires_resync").and_then(|v| v.as_bool()),
        Some(false)
    );
    let crate::json::Value::Arr(added2) = env2.get("added").expect("added") else {
        panic!("expected added array");
    };
    assert!(
        added2.is_empty(),
        "expected empty added on delta repeat: {env2:?}"
    );
    assert!(
        env2.get("unchanged_count")
            .and_then(|v| v.as_usize())
            .is_some_and(|c| c > 0),
        "expected positive unchanged_count in {env2:?}"
    );

    // 4. Stale ack_seq: 0 triggers resync (requires_resync: true, mode: "full").
    let brief_resync = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_lifecycle_probe","repo":"{}","sid":1,"envelope":true,"mode":"delta","ack_seq":0}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    let env3 = parse_envelope_from_mcp(&brief_resync);
    assert_eq!(
        env3.get("requires_resync").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(env3.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(env3.get("sequence").and_then(|v| v.as_usize()), Some(3));
    let crate::json::Value::Arr(added3) = env3.get("added").expect("added") else {
        panic!("expected added array");
    };
    assert!(
        !added3.is_empty(),
        "expected full payload on resync in {env3:?}"
    );

    // 5. Concurrent stateless call (no sid, no envelope) succeeds unchanged.
    let stateless_before = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_lifecycle_probe","repo":"{}"}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    assert!(
        stateless_before.contains("\"isError\":false")
            && stateless_before.contains("LOC:")
            && !stateless_before.contains("protocol_version"),
        "got: {stateless_before}"
    );
    assert_eq!(default_session.next_seq.0, 0);

    // 6. zincos_session metrics reports session activity before close.
    let metrics_resp = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"metrics"}}}"#,
    )
    .unwrap();
    let metrics = parse_envelope_from_mcp(&metrics_resp);
    assert_eq!(
        metrics.get("active_sessions").and_then(|v| v.as_usize()),
        Some(1)
    );
    assert_eq!(
        metrics.get("total_opened").and_then(|v| v.as_usize()),
        Some(1)
    );
    assert_eq!(
        metrics.get("total_closed").and_then(|v| v.as_usize()),
        Some(0)
    );
    assert_eq!(
        metrics.get("total_queries").and_then(|v| v.as_usize()),
        Some(3)
    );
    assert_eq!(
        metrics.get("ram_pool_slots").and_then(|v| v.as_usize()),
        Some(1)
    );

    // 7. Close sid=1 -> subsequent call with sid=1 returns "unknown session".
    let close_resp = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"close","sid":1}}}"#,
    )
    .unwrap();
    assert!(
        close_resp.contains("\"isError\":false") && close_resp.contains("closed sid=1"),
        "got: {close_resp}"
    );

    let after_close = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_lifecycle_probe","repo":"{}","sid":1,"envelope":true}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    assert!(
        after_close.contains("\"isError\":true") && after_close.contains("unknown session"),
        "got: {after_close}"
    );

    // 8. Stateless call still succeeds unchanged after managed session closes.
    let stateless_after = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_lifecycle_probe","repo":"{}"}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    assert!(
        stateless_after.contains("\"isError\":false")
            && stateless_after.contains("LOC:")
            && !stateless_after.contains("protocol_version"),
        "got: {stateless_after}"
    );

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn gate2_adversarial_auto_rebuild_failure_and_ack_variants() {
    let base = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_gate2_adv_{}", std::process::id())),
    );
    fs::create_dir_all(base.join(".zincos")).unwrap();
    fs::create_dir_all(base.join("src")).unwrap();
    fs::write(
        base.join("src/alpha.rs"),
        "pub fn gate2_alpha_probe(x: usize) -> usize {\n    x + 11\n}\n",
    )
    .unwrap();

    // Build valid index under .zincos/idx WITHOUT .git so rebuild_mcp_idx fails.
    let idx = base.join(".zincos/idx");
    let inv = PathBuf::from(format!("{}.inv", idx.display()));
    let g = crate::scan::scan_dir_with_inv(&base, Some(&inv));
    g.save(&idx).unwrap();
    let hist = PathBuf::from(format!("{}.hist", idx.display()));
    crate::intel::build_hist_index(&base, &hist);
    write_bundle(&idx).unwrap();
    assert!(!base.join(".git").exists());

    let mut pool = RamPool::default();
    let mut mgr = SessionManager::default();
    let mut default_session = SessionState::new("gate2-stateless");

    // 1. Load valid RamIndex via valid query, then trigger 0hit auto-rebuild failure.
    let valid_resp1 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}"}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    assert!(
        valid_resp1.contains("\"isError\":false") && valid_resp1.contains("src/alpha.rs"),
        "got: {valid_resp1}"
    );
    let (orig_gen, orig_fp) = {
        let r = pool.active(&idx).expect("RamIndex should be loaded");
        (r.generation, r.fingerprint)
    };
    assert!(orig_gen >= 1);

    // 0hit query invokes rebuild_mcp_idx, which fails because .git does not exist.
    let miss_resp = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"zzzzqqqqnonexistent","repo":"{}"}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    assert!(
        miss_resp.contains("\"isError\":false") && miss_resp.contains("0hit"),
        "got: {miss_resp}"
    );

    let after_fail = pool
        .active(&idx)
        .expect("RamIndex snapshot must be preserved on rebuild failure");
    assert_eq!(after_fail.generation, orig_gen);
    assert_eq!(after_fail.fingerprint, orig_fp);

    // Subsequent valid query still succeeds using the preserved snapshot.
    let valid_resp2 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}"}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    assert!(
        valid_resp2.contains("\"isError\":false") && valid_resp2.contains("src/alpha.rs"),
        "got: {valid_resp2}"
    );

    // 2. ACK absent / delayed / future / replay in MCP envelope: true.
    let open_resp = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
    )
    .unwrap();
    assert!(
        open_resp.contains("\"isError\":false") && open_resp.contains("sid=1"),
        "got: {open_resp}"
    );

    // Turn 1: initial full delivery -> sequence: 1
    let turn1 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}","sid":1,"envelope":true}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    let env1 = parse_envelope_from_mcp(&turn1);
    assert_eq!(env1.get("sequence").and_then(|v| v.as_usize()), Some(1));
    assert_eq!(env1.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(
        env1.get("requires_resync").and_then(|v| v.as_bool()),
        Some(false)
    );

    // Turn 2: valid ack_seq: 1 -> sequence: 2, mode: "delta"
    let turn2 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}","sid":1,"envelope":true,"ack_seq":1}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    let env2 = parse_envelope_from_mcp(&turn2);
    assert_eq!(env2.get("sequence").and_then(|v| v.as_usize()), Some(2));
    assert_eq!(env2.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(
        env2.get("requires_resync").and_then(|v| v.as_bool()),
        Some(false)
    );

    // Turn 3: absent ack_seq -> requires_resync: true, mode: "full", sequence: 3
    let turn3 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}","sid":1,"envelope":true}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    let env3 = parse_envelope_from_mcp(&turn3);
    assert_eq!(
        env3.get("requires_resync").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(env3.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(env3.get("sequence").and_then(|v| v.as_usize()), Some(3));

    // Turn 4: future ack_seq: 99 -> requires_resync: true, mode: "full", sequence: 4
    let turn4 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}","sid":1,"envelope":true,"ack_seq":99}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    let env4 = parse_envelope_from_mcp(&turn4);
    assert_eq!(
        env4.get("requires_resync").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(env4.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(env4.get("sequence").and_then(|v| v.as_usize()), Some(4));

    // Turn 5: delayed/replay ack_seq: 3 -> requires_resync: true, mode: "full", sequence: 5
    let turn5 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}","sid":1,"envelope":true,"ack_seq":3}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    let env5 = parse_envelope_from_mcp(&turn5);
    assert_eq!(
        env5.get("requires_resync").and_then(|v| v.as_bool()),
        Some(true)
    );
    assert_eq!(env5.get("mode").and_then(|v| v.as_str()), Some("full"));
    assert_eq!(env5.get("sequence").and_then(|v| v.as_usize()), Some(5));

    // Turn 6: valid ack_seq: 5 -> requires_resync: false, mode: "delta", sequence: 6
    let turn6 = mcp_handle_line_managed(
        &mut pool,
        &mut mgr,
        &mut default_session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}","sid":1,"envelope":true,"ack_seq":5}}}}}}"#,
            jpath(&base)
        ),
    )
    .unwrap();
    let env6 = parse_envelope_from_mcp(&turn6);
    assert_eq!(
        env6.get("requires_resync").and_then(|v| v.as_bool()),
        Some(false)
    );
    assert_eq!(env6.get("mode").and_then(|v| v.as_str()), Some("delta"));
    assert_eq!(env6.get("sequence").and_then(|v| v.as_usize()), Some(6));

    let _ = fs::remove_dir_all(&base);
}
