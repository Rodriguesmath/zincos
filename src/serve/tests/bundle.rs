use super::*;

#[test]
fn zbnd1_mmap_and_ram_index_work() {
    let tmp =
        fresh_canon_dir(std::env::temp_dir().join(format!("zincos_srv_{}", std::process::id())));
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/auth.rs"),
        "pub fn check_token(tok: &str) -> bool { !tok.is_empty() }\n",
    )
    .unwrap();
    let idx = tmp.join("idx");
    let inv = PathBuf::from(format!("{}.inv", idx.display()));
    let g = crate::scan::scan_dir_with_inv(&tmp, Some(&inv));
    g.save(&idx).unwrap();
    let bnd = write_bundle(&idx).unwrap();
    assert!(bnd.is_file());
    let mb = MappedBuf::open_ro(&bnd).unwrap();
    let sp = parse_bundle_spans(mb.as_slice()).unwrap();
    assert_eq!(
        sp.idx.1 - sp.idx.0,
        fs::metadata(&idx).unwrap().len() as usize
    );

    let mut ram = RamIndex::load(&idx).unwrap();
    let (r1, q1) = handle_line(
        &mut ram,
        r#"{"cmd":"loc","q":"check_token","n":5,"coarse":true}"#,
    );
    assert!(
        !q1 && r1.contains("\"ok\":true") && r1.contains("src/auth.rs"),
        "got: {r1}"
    );
    let (r2, _) = handle_line(
        &mut ram,
        r#"{"cmd":"loc","q":"check_token","n":5,"coarse":true}"#,
    );
    assert!(r2.contains("src/auth.rs"));
    assert_eq!(ram.cache_hits, 1);
    let (st, _) = handle_line(&mut ram, r#"{"cmd":"stats"}"#);
    assert!(st.contains("zbnd1_mmap"), "got: {st}");
    let (bad, _) = handle_line(&mut ram, r#"{not json"#);
    assert!(bad.contains("invalid json"), "got: {bad}");
    let (_, q2) = handle_line(&mut ram, r#"{"cmd":"quit"}"#);
    assert!(q2);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn zbnd1_atomic_rewrite_keeps_live_mmap_valid() {
    let tmp =
        fresh_canon_dir(std::env::temp_dir().join(format!("zincos_atomic_{}", std::process::id())));
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(tmp.join("src/a.rs"), "pub fn first_fn() {}\n").unwrap();
    let idx = tmp.join("idx");
    let inv = PathBuf::from(format!("{}.inv", idx.display()));
    crate::scan::scan_dir_with_inv(&tmp, Some(&inv))
        .save(&idx)
        .unwrap();
    let bnd = write_bundle(&idx).unwrap();
    let live_mb = MappedBuf::open_ro(&bnd).unwrap();
    let old_len = live_mb.as_slice().len();

    // Rewrite bundle atomically while old mmap stays alive
    fs::write(
        tmp.join("src/b.rs"),
        "pub fn second_fn_with_longer_name() {}\n",
    )
    .unwrap();
    crate::scan::scan_dir_with_inv(&tmp, Some(&inv))
        .save(&idx)
        .unwrap();
    let _ = write_bundle(&idx).unwrap();
    // Old mapping must remain intact and valid
    assert_eq!(live_mb.as_slice().len(), old_len);
    assert!(live_mb.as_slice().starts_with(BND_MAGIC));
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn ram_index_generation_increments_on_reload_and_rebuild() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_ram_gen_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(tmp.join("src/a.rs"), "pub fn first_token() -> u32 { 1 }\n").unwrap();
    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = RamIndex::load(&idx).unwrap();
    assert_eq!(ram.generation, 1);
    assert_eq!(ram.reloads, 1);

    // Touch bundle with new content after a short delay so mtime changes.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(tmp.join("src/b.rs"), "pub fn second_token() -> u32 { 2 }\n").unwrap();
    rebuild_mcp_idx(&idx).unwrap();
    assert!(ram.check_reload().unwrap());
    assert_eq!(ram.generation, 2);
    assert_eq!(ram.reloads, 2);

    // MCP auto-rebuild preserves monotonic generation (old_gen + 1 = 3).
    let mut opt_ram = Some(ram);
    let mut session = SessionState::new("gen-test");
    fs::write(
        tmp.join("src/c.rs"),
        "pub fn brand_new_gen_sym() -> u32 { 3 }\n",
    )
    .unwrap();
    let resp = mcp_handle_line(
        &mut opt_ram,
        &mut session,
        &idx,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"brand_new_gen_sym","repo":"{}"}}}}}}"#,
            jpath(&tmp)
        ),
    ).unwrap();
    assert!(
        resp.contains("\"isError\":false") && resp.contains("src/c.rs"),
        "got: {resp}"
    );
    assert_eq!(opt_ram.as_ref().unwrap().generation, 3);
    assert_eq!(session.generation, 3);

    // Missing index on check_reload propagates Err instead of discarding silently.
    let _ = fs::remove_file(bundle_path_for(&idx));
    let _ = fs::remove_file(&idx);
    assert!(opt_ram
        .as_mut()
        .unwrap()
        .loc("first_token", 5, true, false)
        .is_err());

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn infer_repo_root_handles_relative_paths() {
    assert_eq!(
        infer_repo_root(Path::new(".git/zincos/idx")).as_deref(),
        Some(Path::new("."))
    );
    assert_eq!(
        infer_repo_root(Path::new(".zincos/idx")).as_deref(),
        Some(Path::new("."))
    );
    assert_eq!(
        infer_repo_root(Path::new("/repo/.git/zincos/idx")).as_deref(),
        Some(Path::new("/repo"))
    );
    assert_eq!(
        infer_repo_root(Path::new("/repo/.zincos/idx")).as_deref(),
        Some(Path::new("/repo"))
    );
}

#[test]
fn ram_pool_retains_repo_a_across_repo_b_switch_without_reload() {
    let base = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_mcp_rampool_{}", std::process::id())),
    );
    let repo_a = base.join("repo_a");
    let repo_b = base.join("repo_b");
    let repo_c = base.join("repo_c");
    for (repo, file, sym) in [
        (&repo_a, "src/a.rs", "pool_alpha_fn"),
        (&repo_b, "src/b.rs", "pool_beta_fn"),
        (&repo_c, "src/c.rs", "pool_gamma_fn"),
    ] {
        fs::create_dir_all(repo.join(".git/zincos")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(
            repo.join(file),
            format!("pub fn {sym}(x: usize) -> usize {{ x + 1 }}\n"),
        )
        .unwrap();
        rebuild_mcp_idx(&repo.join(".git/zincos/idx")).unwrap();
    }
    let idx_a = repo_a.join(".git/zincos/idx");
    let idx_b = repo_b.join(".git/zincos/idx");
    let idx_c = repo_c.join(".git/zincos/idx");

    let mut pool = RamPool::default();
    assert_eq!(pool.max_slots, 4);
    let mut session = SessionState::new("rampool-test");

    // Query A -> load 1
    let ra1 = mcp_handle_line_pooled(
        &mut pool,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"pool_alpha_fn","repo":"{}"}}}}}}"#,
            jpath(&repo_a)
        ),
    )
    .unwrap();
    assert!(ra1.contains("src/a.rs"), "got: {ra1}");
    assert_eq!(pool.active(&idx_a).unwrap().reloads, 1);

    // Switch to B -> load 1, A stays resident
    let rb = mcp_handle_line_pooled(
        &mut pool,
        &mut session,
        &idx_b,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"pool_beta_fn","repo":"{}"}}}}}}"#,
            jpath(&repo_b)
        ),
    )
    .unwrap();
    assert!(rb.contains("src/b.rs"), "got: {rb}");
    assert_eq!(pool.slots.len(), 2);
    assert_eq!(pool.active(&idx_b).unwrap().reloads, 1);

    // Switch back to A -> reloads stays 1 (zero reload!) and A moves to MRU back
    let ra2 = mcp_handle_line_pooled(
        &mut pool,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"pool_alpha_fn","repo":"{}"}}}}}}"#,
            jpath(&repo_a)
        ),
    )
    .unwrap();
    assert!(ra2.contains("src/a.rs"), "got: {ra2}");
    assert_eq!(pool.active(&idx_a).unwrap().reloads, 1);
    assert_eq!(pool.active(&idx_a).unwrap().queries, 2);
    assert_eq!(pool.slots.last().unwrap().idx_path, idx_a);

    // LRU eviction check with max_slots = 2: A is MRU, B is LRU -> loading C evicts B, keeps A.
    let mut small_pool = RamPool {
        slots: Vec::new(),
        max_slots: 2,
    };
    assert_eq!(small_pool.get_or_load(&idx_a, 1).unwrap().reloads, 1);
    assert_eq!(small_pool.get_or_load(&idx_b, 1).unwrap().reloads, 1);
    assert_eq!(small_pool.get_or_load(&idx_a, 1).unwrap().reloads, 1); // touch A to MRU
    assert_eq!(small_pool.get_or_load(&idx_c, 1).unwrap().reloads, 1); // evicts B (front)
    assert!(small_pool.active(&idx_a).is_some());
    assert!(small_pool.active(&idx_b).is_none());
    assert!(small_pool.active(&idx_c).is_some());

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn ram_index_idempotent_reload_preserves_generation_and_cache() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_idem_reload_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(tmp.join("src/a.rs"), "pub fn idem_alpha() -> u32 { 1 }\n").unwrap();
    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = RamIndex::load(&idx).unwrap();
    let gen_before = ram.generation;
    let fp_before = ram.fingerprint;
    let mtime_before = ram.mtime;
    assert_ne!(fp_before, 0);

    let out1 = ram.loc("idem_alpha", 5, true, false).unwrap();
    assert!(out1.contains("src/a.rs"), "got: {out1}");
    assert_eq!(ram.cache.len(), 1);
    assert_eq!(ram.cache_hits, 0);

    // Rewrite identical bundle with a newer mtime -> check_reload returns Ok(false) and preserves generation + cache.
    std::thread::sleep(std::time::Duration::from_millis(20));
    write_bundle(&idx).unwrap();
    assert!(!ram.check_reload().unwrap());
    assert_eq!(ram.generation, gen_before);
    assert_eq!(ram.fingerprint, fp_before);
    assert_eq!(ram.reloads, 1);
    assert_ne!(ram.mtime, mtime_before);
    assert_eq!(ram.cache.len(), 1);

    let out2 = ram.loc("idem_alpha", 5, true, false).unwrap();
    assert_eq!(out2, out1);
    assert_eq!(ram.cache_hits, 1);

    // Fallback mode (no .bnd) with identical idx/inv bytes and newer mtime is also idempotent.
    let _ = fs::remove_file(bundle_path_for(&idx));
    let idx_bytes = fs::read(&idx).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&idx, &idx_bytes).unwrap();
    assert!(!ram.check_reload().unwrap());
    assert_eq!(ram.generation, gen_before);
    assert_eq!(ram.fingerprint, fp_before);
    assert_eq!(ram.reloads, 1);
    assert_eq!(ram.cache.len(), 1);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn ram_index_failed_reload_preserves_previous_snapshot() {
    let tmp = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_fail_reload_{}", std::process::id())),
    );
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/a.rs"),
        "pub fn stable_token() -> u32 { 42 }\n",
    )
    .unwrap();
    let idx = tmp.join(".git/zincos/idx");
    rebuild_mcp_idx(&idx).unwrap();

    let mut ram = RamIndex::load(&idx).unwrap();
    let out1 = ram.loc("stable_token", 5, true, false).unwrap();
    assert!(out1.contains("src/a.rs"), "got: {out1}");
    let gen_before = ram.generation;
    let fp_before = ram.fingerprint;
    let reloads_before = ram.reloads;
    let bnd_path = bundle_path_for(&idx);
    let orig_bnd = fs::read(&bnd_path).unwrap();

    // Corrupt bundle -> transactional reload rejects without mutating RamIndex.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&bnd_path, b"CORRUPT_ZBND1").unwrap();
    let err = ram.check_reload().unwrap_err();
    assert!(err.contains("corrupt index"), "got: {err}");
    assert_eq!(ram.generation, gen_before);
    assert_eq!(ram.fingerprint, fp_before);
    assert_eq!(ram.reloads, reloads_before);
    assert!(ram.bundle.is_some());
    assert!(ram.fast_loc().is_some());
    assert!(ram.ram_inv.is_some());
    assert_eq!(ram.cache.len(), 1);

    // Corrupt fallback idx (without .bnd) -> also rejects without mutating RamIndex.
    let _ = fs::remove_file(&bnd_path);
    let orig_idx = fs::read(&idx).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&idx, b"CORRUPT_Z2C").unwrap();
    let err_fb = ram.check_reload().unwrap_err();
    assert!(err_fb.contains("corrupt index"), "got: {err_fb}");
    assert_eq!(ram.generation, gen_before);
    assert_eq!(ram.fingerprint, fp_before);
    assert_eq!(ram.reloads, reloads_before);
    assert!(ram.bundle.is_some());
    assert!(ram.fast_loc().is_some());
    assert!(ram.ram_inv.is_some());
    assert_eq!(ram.cache.len(), 1);

    // Previous in-memory snapshot and query capability remain fully intact.
    {
        let fg = ram.fast_loc().unwrap();
        let inv = ram.ram_inv.as_ref().unwrap();
        let mut scratch = tools::RamScratch::new(fg.n_nodes(), fg.paths.len(), inv.n_files);
        let direct = tools::cmd_loc_ram(
            "stable_token",
            fg,
            inv,
            None,
            None,
            &mut scratch,
            5,
            true,
            false,
            false,
        )
        .unwrap();
        assert!(direct.contains("src/a.rs"), "got: {direct}");
    }
    fs::write(&idx, &orig_idx).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(&bnd_path, &orig_bnd).unwrap();
    let out2 = ram.loc("stable_token", 5, true, false).unwrap();
    assert_eq!(out2, out1);
    assert_eq!(ram.cache_hits, 1);

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn ram_pool_cross_repo_index_identity_isolation() {
    let base = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_pool_identity_{}", std::process::id())),
    );
    let repo_a = base.join("repo_a");
    let repo_b = base.join("repo_b");
    for (repo, file, sym) in [
        (&repo_a, "src/alpha.rs", "identity_alpha_fn"),
        (&repo_b, "src/beta.rs", "identity_beta_fn"),
    ] {
        fs::create_dir_all(repo.join(".git/zincos")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(repo.join(file), format!("pub fn {sym}() -> u32 {{ 1 }}\n")).unwrap();
        rebuild_mcp_idx(&repo.join(".git/zincos/idx")).unwrap();
    }
    let idx_a = repo_a.join(".git/zincos/idx");
    let idx_b = repo_b.join(".git/zincos/idx");
    let key_a = repo_key_str(&repo_a);
    let key_b = repo_key_str(&repo_b);

    let mut pool = RamPool::default();
    let mut session = SessionState::new("pool-identity-test");

    let ra = mcp_handle_line_pooled(
        &mut pool,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"identity_alpha_fn","repo":"{}"}}}}}}"#,
            jpath(&repo_a)
        ),
    )
    .unwrap();
    assert!(ra.contains("src/alpha.rs"), "got: {ra}");

    let rb = mcp_handle_line_pooled(
        &mut pool,
        &mut session,
        &idx_b,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"identity_beta_fn","repo":"{}"}}}}}}"#,
            jpath(&repo_b)
        ),
    )
    .unwrap();
    assert!(rb.contains("src/beta.rs"), "got: {rb}");

    let fp_a1 = pool.active(&idx_a).unwrap().fingerprint;
    let fp_b1 = pool.active(&idx_b).unwrap().fingerprint;
    assert_ne!(fp_a1, 0);
    assert_ne!(fp_b1, 0);
    assert_ne!(fp_a1, fp_b1);

    let id_a1 = session.repo_identity(&key_a).unwrap().clone();
    let id_b1 = session.repo_identity(&key_b).unwrap().clone();
    assert_eq!(id_a1.repo_key, key_a);
    assert_eq!(id_a1.generation, crate::session::IndexGeneration(1));
    assert_eq!(id_a1.content_fingerprint, fp_a1);
    assert_eq!(id_b1.repo_key, key_b);
    assert_eq!(id_b1.generation, crate::session::IndexGeneration(1));
    assert_eq!(id_b1.content_fingerprint, fp_b1);

    // Mutate repo_a only -> repo_a identity bumps to gen 2 + new fingerprint; repo_b stays unchanged.
    std::thread::sleep(std::time::Duration::from_millis(20));
    fs::write(
        repo_a.join("src/alpha2.rs"),
        "pub fn identity_alpha2_fn() -> u32 { 2 }\n",
    )
    .unwrap();
    rebuild_mcp_idx(&idx_a).unwrap();
    let ra2 = mcp_handle_line_pooled(
        &mut pool,
        &mut session,
        &idx_a,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"identity_alpha2_fn","repo":"{}"}}}}}}"#,
            jpath(&repo_a)
        ),
    )
    .unwrap();
    assert!(ra2.contains("src/alpha2.rs"), "got: {ra2}");

    let fp_a2 = pool.active(&idx_a).unwrap().fingerprint;
    assert_ne!(fp_a2, fp_a1);
    let id_a2 = session.repo_identity(&key_a).unwrap();
    assert_eq!(id_a2.generation, crate::session::IndexGeneration(2));
    assert_eq!(id_a2.content_fingerprint, fp_a2);

    let id_b2 = session.repo_identity(&key_b).unwrap();
    assert_eq!(id_b2, &id_b1);

    let _ = fs::remove_dir_all(&base);
}

#[test]
fn mcp_ensure_idx_auto_upgrades_legacy_index_without_bnd() {
    let base = fresh_canon_dir(
        std::env::temp_dir().join(format!("zincos_legacy_upgrade_{}", std::process::id())),
    );
    fs::create_dir_all(base.join(".git/zincos")).unwrap();
    fs::create_dir_all(base.join("src")).unwrap();
    fs::write(
        base.join("src/engine.rs"),
        "pub fn legacy_upgrade_probe() -> u32 { 7 }\n",
    )
    .unwrap();
    let idx = base.join(".git/zincos/idx");
    // Simulate legacy pre-ZINV3 index without .bnd
    fs::write(&idx, b"Z2C\0LEGACY").unwrap();
    fs::write(base.join(".git/zincos/idx.inv"), b"ZINV2_OLD").unwrap();

    ensure_mcp_idx(&idx).unwrap();
    assert!(
        bundle_path_for(&idx).is_file(),
        "must build ZBND1 bundle on legacy upgrade"
    );
    let mut ram = RamIndex::load(&idx).unwrap();
    let out = ram.loc("legacy_upgrade_probe", 5, true, false).unwrap();
    assert!(out.contains("src/engine.rs"), "got: {out}");
    let _ = fs::remove_dir_all(&base);
}

/// The daemon answers `loc` with the raw text, and the estimate used to exist only inside
/// the `-- low conf` line of that text. A caller that reads JSON never saw it. This pins
/// the field to the same function the CLI uses, over the scores the daemon already emits.
#[test]
fn the_daemon_reports_the_estimate_with_the_answer() {
    let tmp =
        fresh_canon_dir(std::env::temp_dir().join(format!("zincos_srvp_{}", std::process::id())));
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/auth.rs"),
        "pub fn check_token(tok: &str) -> bool { !tok.is_empty() }\n\
         pub fn revoke_token(tok: &str) -> bool { tok.is_empty() }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/session.rs"),
        "pub fn session_token(token: &str) -> String { token.into() }\n",
    )
    .unwrap();
    let idx = tmp.join("idx");
    let inv = PathBuf::from(format!("{}.inv", idx.display()));
    let g = crate::scan::scan_dir_with_inv(&tmp, Some(&inv));
    g.save(&idx).unwrap();
    let mut ram = RamIndex::load(&idx).unwrap();

    let (resp, _) = handle_line(
        &mut ram,
        r#"{"cmd":"loc","q":"token","n":3,"coarse":true,"scores":true}"#,
    );
    assert!(resp.contains("\"ok\":true"), "got: {resp}");
    // Either a calibrated number or an explicit null -- never a missing field and never a
    // default that a caller cannot tell from a real estimate.
    assert!(
        resp.contains("\"p\":") && !resp.contains("\"p\":,"),
        "no estimate field: {resp}"
    );
    let out = resp
        .split("\"out\":\"")
        .nth(1)
        .and_then(|rest| rest.split("\"}").next())
        .unwrap_or("")
        .to_string();
    let expected =
        crate::tools::confidence_from_answer(&out.replace("\\t", "\t").replace("\\n", "\n"));
    // The fixture has two scored candidates, so this exercises the calibrated branch and
    // not only the `null` one -- otherwise the test would pass with the fit removed.
    assert!(
        expected.is_some(),
        "the fixture must produce a margin: {resp}"
    );
    match expected {
        Some(p) => assert!(resp.contains(&format!("\"p\":{p:.4}")), "got: {resp}"),
        None => assert!(resp.contains("\"p\":null"), "got: {resp}"),
    }
    let _ = fs::remove_dir_all(&tmp);
}
