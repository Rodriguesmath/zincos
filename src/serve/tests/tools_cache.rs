use super::*;

#[test]
fn mcp_comp_cache_brief_reordered_recased_and_plan_diagnostics() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_comp_plan_{}", std::process::id())),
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
        tmp.join("src/session_util.rs"),
        "pub fn check_session() -> bool { true }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/token_util.rs"),
        "pub fn format_token() -> &'static str { \"\" }\n",
    )
    .unwrap();
    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = None;
    let mut session = SessionState::new("comp-plan-test");

    // tools/list validates as strict JSON and names every tool the roster promises. A
    // pinned count said nothing about which tool went missing when it did.
    let parsed_tools = crate::json::parse(mcp_tools_list_json()).unwrap();
    let tools_arr = parsed_tools.get("tools").unwrap();
    let crate::json::Value::Arr(tools) = tools_arr else {
        panic!("tools must be an array");
    };
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|t| t.get("name").and_then(crate::json::Value::as_str))
        .collect();
    for expected in [
        "zincos_brief",
        "zincos_loc",
        "zincos_ctx",
        "zincos_session",
        "zincos_memory",
        "zincos_diagnose",
    ] {
        assert!(
            names.contains(&expected),
            "{expected} missing from {names:?}"
        );
    }
    assert!(tools.len() >= names.len(), "every tool carries a name");

    // Turn 1: zincos_brief with plan=true -> cache miss, populates CompositionalCache + appends [plan=...] and [conf=...].
    let br_1 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"verify session token","repo":"{}","n":3,"budget":1500,"plan":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(br_1.contains("\"isError\":false"), "got: {br_1}");
    assert!(br_1.contains("src/auth.rs"), "got: {br_1}");
    assert!(br_1.contains("[plan="), "missing [plan=...]: {br_1}");
    assert!(br_1.contains("[conf="), "missing [conf=...]: {br_1}");
    assert_eq!(session.comp_cache.stats().0, 1);
    assert_eq!(session.comp_cache.stats().2, 0);

    // Turn 2: reordered and re-cased query -> CompositionalCache HIT!
    let br_2 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"TOKEN, Verify SESSION!","repo":"{}","n":3,"budget":1500,"plan":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(br_2.contains("\"isError\":false"), "got: {br_2}");
    assert!(br_2.contains("src/auth.rs"), "got: {br_2}");
    assert!(br_2.contains("[plan="), "missing [plan=...]: {br_2}");
    assert!(br_2.contains("[conf="), "missing [conf=...]: {br_2}");
    assert_eq!(session.comp_cache.stats().2, 1);

    // File mtime modification invalidates cached brief and serves fresh content.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(
        &auth_file,
        "pub fn verify_session_token(tok: &str, min_token_len: usize) -> bool {\n    tok.len() >= min_token_len\n}\n",
    )
    .unwrap();
    let br_3 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"verify session token","repo":"{}","n":3,"budget":1500,"plan":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        br_3.contains("min_token_len"),
        "expected refreshed signature/slice: {br_3}"
    );
    assert_eq!(session.comp_cache.stats().2, 1);

    // zincos_loc and zincos_ctx with plan=true emit [plan=...] and [conf=...] (and ctx caches on reordered task).
    let loc_plan = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}","plan":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(loc_plan.contains("\"isError\":false"), "got: {loc_plan}");
    assert!(loc_plan.contains("zconf="), "got: {loc_plan}");
    assert!(
        loc_plan.contains("[plan=ExactSymbol next=zincos_loc delta=false]"),
        "got: {loc_plan}"
    );
    assert!(loc_plan.contains("[conf="), "got: {loc_plan}");

    let ctx_1 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"verify session token","repo":"{}","budget":2000,"plan":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        ctx_1.contains("\"isError\":false") && ctx_1.contains("[plan=") && ctx_1.contains("[conf="),
        "got: {ctx_1}"
    );
    let ctx_2 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"TOKEN verify SESSION","repo":"{}","budget":2000,"plan":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        ctx_2.contains("\"isError\":false") && ctx_2.contains("[plan=") && ctx_2.contains("[conf="),
        "got: {ctx_2}"
    );
    assert_eq!(session.comp_cache.stats().2, 2);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_prefetch_on_loc_and_brief_emits_line_and_warms_comp_cache() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_prefetch_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/core.rs"),
        "pub fn core_dispatch(x: usize) -> usize { crate::callee::callee_helper(x) }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/caller.rs"),
        "pub fn api_entry(v: usize) -> usize { crate::core::core_dispatch(v) }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/callee.rs"),
        "pub fn callee_helper(x: usize) -> usize { x + 1 }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/peer.rs"),
        "pub fn peer_cochange_fn() -> bool { true }\n",
    )
    .unwrap();

    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();
    // Add .hist co-change peer and repack ZBND1 bundle so RamIndex serves it via mmap.
    fs::write(
        format!("{}.hist", idx.display()),
        "CO\tsrc/core.rs\tsrc/peer.rs\t2.500\n",
    )
    .unwrap();
    write_bundle(&idx).unwrap();

    let repo_key = repo_key_str(&tmp);

    // 1. zincos_loc with prefetch: true
    let mut ram = None;
    let mut session = SessionState::new("prefetch-loc-test");
    let loc_resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"core_dispatch","repo":"{}","n":1,"prefetch":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(loc_resp.contains("\"isError\":false"), "got: {loc_resp}");
    assert!(
        loc_resp.contains("[prefetch: "),
        "missing [prefetch: ...]: {loc_resp}"
    );
    assert!(
        loc_resp.contains("src/peer.rs"),
        "expected hist cochange peer: {loc_resp}"
    );
    let cur_gen = session.repo_generation(&repo_key);
    let warmed_sig =
        session
            .comp_cache
            .get_if_fresh(&repo_key, "sig", "src/peer.rs", cur_gen, &tmp);
    assert!(
        warmed_sig
            .as_deref()
            .is_some_and(|s| s.contains("peer_cochange_fn")),
        "expected pre-warmed sig in comp_cache, got: {:?}",
        warmed_sig
    );

    // 2. zincos_brief with prefetch: true starting with ram=None
    let mut ram_b = None;
    let mut session_b = SessionState::new("prefetch-brief-test");
    let brief_resp = mcp_handle_line(
        &mut ram_b,
        &mut session_b,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"core_dispatch","repo":"{}","n":1,"budget":1500,"prefetch":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        brief_resp.contains("\"isError\":false"),
        "got: {brief_resp}"
    );
    assert!(
        brief_resp.contains("[prefetch: "),
        "missing [prefetch: ...]: {brief_resp}"
    );
    assert!(
        brief_resp.contains("src/peer.rs"),
        "expected cochange peer in brief prefetch: {brief_resp}"
    );
    assert!(
        ram_b.is_some(),
        "expected RamIndex loaded for brief prefetch"
    );
    let cur_gen_b = session_b.repo_generation(&repo_key);
    let warmed_brief_sig =
        session_b
            .comp_cache
            .get_if_fresh(&repo_key, "sig", "src/peer.rs", cur_gen_b, &tmp);
    assert!(
        warmed_brief_sig
            .as_deref()
            .is_some_and(|s| s.contains("peer_cochange_fn")),
        "expected brief prefetch to warm sig in comp_cache, got: {:?}",
        warmed_brief_sig
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_adaptive_low_conf_streak_shifts_plan_to_fallback_grep() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_streak_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/auth.rs"),
        "pub fn verify_session_token(tok: &str) -> bool { !tok.is_empty() }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/session_util.rs"),
        "pub fn check_session() -> bool { true }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/token_util.rs"),
        "pub fn format_token() -> &'static str { \"\" }\n",
    )
    .unwrap();
    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = None;
    let mut session = SessionState::new("adaptive-streak-test");
    assert_eq!(session.low_conf_streak, 0);

    // Turn 1: 0hit query -> streak increments to 1
    let t1 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"nonexistent_alpha_symbol_xyz","repo":"{}","plan":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        t1.contains("\"isError\":false") && t1.contains("[conf=EMPTY"),
        "got: {t1}"
    );
    assert_eq!(session.low_conf_streak, 1);

    // Turn 2: second 0hit query -> streak increments to 2 and plan reflects FallbackGrep
    let t2 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"nonexistent_beta_symbol_xyz","repo":"{}","plan":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        t2.contains("[plan=FallbackGrep next=zincos_grep delta=false]"),
        "got: {t2}"
    );
    assert_eq!(session.low_conf_streak, 2);

    // Turn 3: exact-symbol query while low_conf_streak == 2 -> shifted to FallbackGrep, then resets streak to 0 on High conf!
    let t3 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}","plan":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        t3.contains("[plan=FallbackGrep next=zincos_grep delta=false]"),
        "expected adaptive FallbackGrep on streak>=2, got: {t3}"
    );
    assert!(
        t3.contains("[conf=HIGH"),
        "expected High conf on valid symbol: {t3}"
    );
    assert_eq!(session.low_conf_streak, 0);

    // Turn 4: streak is now 0 -> exact-symbol query returns to ExactSymbol
    let t4 = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}","plan":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        t4.contains("[plan=ExactSymbol next=zincos_loc delta=false]"),
        "expected ExactSymbol after streak reset, got: {t4}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_zincos_sig_hits_compositional_cache_from_prefetch() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_sig_cache_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    let peer_file = tmp.join("src/peer.rs");
    fs::write(
        tmp.join("src/core.rs"),
        "pub fn core_sig_dispatch(x: usize) -> usize { x + 1 }\n",
    )
    .unwrap();
    fs::write(
        &peer_file,
        "pub fn peer_sig_target(a: u32) -> u32 { a + 2 }\n",
    )
    .unwrap();

    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();
    fs::write(
        format!("{}.hist", idx.display()),
        "CO\tsrc/core.rs\tsrc/peer.rs\t2.500\n",
    )
    .unwrap();
    write_bundle(&idx).unwrap();

    let mut ram = None;
    let mut session = SessionState::new("sig-cache-test");

    // Pre-warm comp_cache via zincos_loc with prefetch: true
    let loc_resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"core_sig_dispatch","repo":"{}","n":1,"prefetch":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        loc_resp.contains("src/peer.rs"),
        "expected prefetch peer: {loc_resp}"
    );
    assert_eq!(session.comp_cache.stats().2, 0);

    // Relative path hits the pre-warmed CompositionalCache entry
    let sig_rel = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_sig","arguments":{"path":"src/peer.rs"}}}"#,
    )
    .unwrap();
    assert!(
        sig_rel.contains("\"isError\":false") && sig_rel.contains("peer_sig_target"),
        "got: {sig_rel}"
    );
    assert_eq!(session.comp_cache.stats().2, 1);

    // Absolute path under repo_root normalizes to the same cache key and hits
    let sig_abs = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_sig","arguments":{{"path":"{}"}}}}}}"#,
            jpath(&peer_file)
        ),
    )
    .unwrap();
    assert!(
        sig_abs.contains("\"isError\":false") && sig_abs.contains("peer_sig_target"),
        "got: {sig_abs}"
    );
    assert_eq!(session.comp_cache.stats().2, 2);

    // compact: false bypasses CompositionalCache
    let sig_full = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"zincos_sig","arguments":{"path":"src/peer.rs","compact":false}}}"#,
    )
    .unwrap();
    assert!(sig_full.contains("\"isError\":false"), "got: {sig_full}");
    assert_eq!(session.comp_cache.stats().2, 2);

    // File mtime modification invalidates cached sig and serves updated signature
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(
        &peer_file,
        "pub fn peer_sig_target_updated(a: u32) -> u32 { a + 3 }\n",
    )
    .unwrap();
    let sig_refreshed = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_sig","arguments":{"path":"src/peer.rs"}}}"#,
    )
    .unwrap();
    assert!(
        sig_refreshed.contains("peer_sig_target_updated"),
        "expected refreshed sig: {sig_refreshed}"
    );
    assert_eq!(session.comp_cache.stats().2, 2);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_zincos_brief_executes_via_ram_index() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_brief_ram_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/auth.rs"),
        "pub fn brief_ram_verify(tok: &str) -> bool {\n    !tok.is_empty()\n}\n",
    )
    .unwrap();
    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = None;
    let mut session = SessionState::new("brief-ram-test");

    let resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"brief_ram_verify","repo":"{}"}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(resp.contains("\"isError\":false"), "got: {resp}");
    assert!(
        resp.contains("LOC:") && resp.contains("src/auth.rs") && resp.contains("brief_ram_verify"),
        "got: {resp}"
    );
    assert!(
        ram.as_ref().is_some_and(|r| r.queries > 0),
        "expected RamIndex queries > 0 after zincos_brief"
    );

    // Adding a new symbol triggers rebuild + RamIndex reload + retry in zincos_brief
    fs::write(
        tmp.join("src/extra.rs"),
        "pub fn brief_ram_brand_new_sym() -> usize { 99 }\n",
    )
    .unwrap();
    let resp_new = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"brief_ram_brand_new_sym","repo":"{}"}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        resp_new.contains("src/extra.rs") && resp_new.contains("brief_ram_brand_new_sym"),
        "got: {resp_new}"
    );
    assert_eq!(ram.as_ref().unwrap().generation, 2);
    assert!(ram.as_ref().unwrap().queries > 0);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_zincos_brief_concise_vs_full_and_cache_isolation() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_brief_concise_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/engine.rs"),
        concat!(
            "pub struct EngineConfig { pub limit: usize }\n",
            "pub fn helper_alpha(x: usize) -> usize { x + 1 }\n",
            "pub fn helper_beta(x: usize) -> usize { x + 2 }\n",
            "pub fn concise_target_dispatch(seed: usize) -> usize {\n",
            "    let a = helper_alpha(seed);\n",
            "    let b = helper_beta(a);\n",
            "    let c = a + b + 3;\n",
            "    let d = c + 4;\n",
            "    let e = d + 5;\n",
            "    let f = e + 6;\n",
            "    let g = f + 7;\n",
            "    let h = g + 8;\n",
            "    let i = h + 9;\n",
            "    let j = i + 10;\n",
            "    let k = j + 11;\n",
            "    let l = k + 12;\n",
            "    l\n",
            "}\n",
        ),
    )
    .unwrap();
    fs::write(
        tmp.join("src/secondary.rs"),
        "pub fn secondary_dispatch(x: usize) -> usize { x }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/tertiary.rs"),
        "pub fn tertiary_dispatch(x: usize) -> usize { x }\n",
    )
    .unwrap();
    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = None;
    let mut session = SessionState::new("brief-concise-test");

    let list = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"zincos_session","arguments":{}}}"#,
    )
    .unwrap();
    assert!(list.contains("\"isError\":false"), "got: {list}");
    let tools_list = mcp_tools_list_json();
    assert!(tools_list.contains("\"concise\""), "missing concise schema");

    let full_resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"concise_target_dispatch","repo":"{}","concise":false}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(full_resp.contains("\"isError\":false"), "got: {full_resp}");
    assert!(
        full_resp.contains("SLICE (") && full_resp.contains("SIG ("),
        "expected full slice+sig: {full_resp}"
    );

    let concise_resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"concise_target_dispatch","repo":"{}","concise":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        concise_resp.contains("\"isError\":false"),
        "got: {concise_resp}"
    );
    assert!(
        concise_resp.contains("SLICE (") && !concise_resp.contains("SIG ("),
        "concise must skip SIG when slice emitted: {concise_resp}"
    );
    assert!(
        concise_resp.len() < full_resp.len(),
        "expected concise < full"
    );

    let key = repo_key_str(&tmp);
    let gen_now = session.repo_generation(&key);
    assert!(session
        .comp_cache
        .get_if_fresh(
            &key,
            "brief",
            "3:1500:exact:concise_target_dispatch",
            gen_now,
            &tmp
        )
        .is_some());
    assert!(session
        .comp_cache
        .get_if_fresh(
            &key,
            "brief",
            "3:1500:exact:concise:concise_target_dispatch",
            gen_now,
            &tmp
        )
        .is_some());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_auto_exact_activates_on_exact_symbol_query() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_auto_exact_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::create_dir_all(tmp.join("tests")).unwrap();
    fs::write(tmp.join("src/core.rs"), "pub fn core_auto_entry() {}\n").unwrap();
    fs::write(
        tmp.join("tests/probe_suite.rs"),
        "pub fn obscure_auto_exact_probe() -> usize { 42 }\n",
    )
    .unwrap();
    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = None;
    let mut session = SessionState::new("auto-exact-test");

    // Omitting `exact` on snake_case ExactSymbol query auto-enables exact and surfaces test file.
    let loc_auto = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"obscure_auto_exact_probe","repo":"{}"}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        loc_auto.contains("\"isError\":false") && loc_auto.contains("tests/probe_suite.rs"),
        "auto-exact should surface test file: {loc_auto}"
    );

    // `exact: null` also triggers auto-exact.
    let loc_null = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"obscure_auto_exact_probe","repo":"{}","exact":null}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        loc_null.contains("tests/probe_suite.rs"),
        "null exact should auto-enable: {loc_null}"
    );

    // Explicit `exact: false` overrides Planner and keeps default test-file filtering.
    let loc_false = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"obscure_auto_exact_probe","repo":"{}","exact":false}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        !loc_false.contains("tests/probe_suite.rs"),
        "explicit exact=false must filter test file: {loc_false}"
    );

    // zincos_brief also auto-activates exact on ExactSymbol query.
    let brief_auto = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"obscure_auto_exact_probe","repo":"{}"}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        brief_auto.contains("tests/probe_suite.rs")
            && brief_auto.contains("obscure_auto_exact_probe"),
        "brief auto-exact should surface test file: {brief_auto}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn mcp_ctx_and_impact_execute_via_ram_index() {
    use std::process::Command;

    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_ctx_impact_ram_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::create_dir_all(tmp.join("tests")).unwrap();

    let git_ok = Command::new("git")
        .arg("init")
        .current_dir(&tmp)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(git_ok, "git init failed");
    let _ = Command::new("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(&tmp)
        .status();
    let _ = Command::new("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(&tmp)
        .status();

    fs::write(
        tmp.join("src/core_auth.rs"),
        "pub fn ram_ctx_auth_check(tok: &str) -> bool {\n    !tok.is_empty()\n}\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/caller.rs"),
        "use crate::core_auth::ram_ctx_auth_check;\npub fn run_check(t: &str) -> bool { ram_ctx_auth_check(t) }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("tests/test_caller.rs"),
        "fn test_run() { let _ = run_check(\"ok\"); }\n",
    )
    .unwrap();
    let _ = Command::new("git")
        .args(["add", "."])
        .current_dir(&tmp)
        .status();
    let committed = Command::new("git")
        .args(["commit", "-m", "init auth"])
        .current_dir(&tmp)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(committed, "git commit failed");

    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    // Dirty src/core_auth.rs so `git diff --name-only` reports it for zincos_impact.
    fs::write(
        tmp.join("src/core_auth.rs"),
        "pub fn ram_ctx_auth_check(tok: &str) -> bool {\n    tok.len() > 2\n}\n",
    )
    .unwrap();

    let mut ram: Option<RamIndex> = None;
    let mut session = SessionState::new("ctx-impact-ram");

    // Remove disk idx + hist after RamIndex loads on first call? First verify cold load + query count.
    let ctx_resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"ram_ctx_auth_check","repo":"{}","budget":2000}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        ctx_resp.contains("\"isError\":false") && ctx_resp.contains("src/core_auth.rs"),
        "got: {ctx_resp}"
    );
    assert!(
        ram.as_ref()
            .is_some_and(|r| r.idx_bytes().is_some() && r.queries == 1),
        "expected RamIndex loaded with queries=1 after zincos_ctx"
    );

    let imp_resp = mcp_handle_line(
        &mut ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_impact","arguments":{{"repo":"{}","topo":true}}}}}}"#,
            jpath(&tmp)
        ),
    )
    .unwrap();
    assert!(
        imp_resp.contains("\"isError\":false") && imp_resp.contains("CHG:1 MATCH:1"),
        "got: {imp_resp}"
    );
    assert!(
        imp_resp.contains("IMP[topo]:src/caller.rs"),
        "got: {imp_resp}"
    );
    assert_eq!(ram.as_ref().unwrap().queries, 2);

    let _ = fs::remove_dir_all(&tmp);
}
