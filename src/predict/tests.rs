use super::*;
use crate::graph::{Graph, Kind, Op};
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};

static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(prefix: &str) -> std::path::PathBuf {
    let id = TEST_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let dir = std::env::temp_dir().join(format!("zincos_{prefix}_{}_{}", std::process::id(), id));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn build_fast_loc(build: impl FnOnce(&mut Graph)) -> OwnedFastLoc {
    let mut g = Graph::default();
    build(&mut g);
    let dir = temp_dir("predict_fg");
    let idx = dir.join("idx");
    g.save(&idx).unwrap();
    let bytes = fs::read(&idx).unwrap();
    let _ = fs::remove_dir_all(&dir);
    OwnedFastLoc::from_bytes(&bytes).expect("OwnedFastLoc roundtrip")
}

#[test]
fn parse_hist_cochanges_aggregates_and_sorts() {
    let hist = "\
CO\tsrc/a.rs\tsrc/b.rs\t1.200
CO\tsrc/c.rs\tsrc/a.rs\t0.800
CO\tsrc/d.rs\tsrc/b.rs\t2.500
CO\tsrc/a.rs\tsrc/d.rs\t0.500
MSG\tsrc/a.rs\tauth token
BAD\tline
CO\tsrc/a.rs\tsrc/x.rs\tnot_a_float
";
    let res = parse_hist_cochanges(hist, &["src/a.rs", "src/d.rs"]);
    // b: 1.2 + 2.5 = 3.7, c: 0.8; a and d excluded because both are seeds
    assert_eq!(res.len(), 2);
    assert_eq!(res[0].0, "src/b.rs");
    assert!((res[0].1 - 3.7).abs() < 1e-4);
    assert_eq!(res[1].0, "src/c.rs");
    assert!((res[1].1 - 0.8).abs() < 1e-4);
}

#[test]
fn prefetch_candidates_combines_graph_and_hist_with_filters() {
    let fg = build_fast_loc(|g| {
        let core = g.add_node(Kind::Fn, "core".into(), "src/core.rs".into(), 1);
        let caller = g.add_node(Kind::Fn, "api".into(), "src/api.rs".into(), 1);
        let callee = g.add_node(Kind::Fn, "store".into(), "src/store.rs".into(), 1);
        let seen = g.add_node(Kind::Fn, "seen".into(), "src/seen.rs".into(), 1);
        let test_n = g.add_node(Kind::Fn, "t".into(), "tests/core_test.rs".into(), 1);

        g.add_edge(caller, Op::Call, core);
        g.add_edge(core, Op::Call, callee);
        g.add_edge(seen, Op::Call, core);
        g.add_edge(test_n, Op::Call, core);
    });

    let hist = "CO\tsrc/core.rs\tsrc/api.rs\t1.500\nCO\tsrc/core.rs\tsrc/config.rs\t0.750\n";
    let cands = prefetch_candidates(
        &fg,
        Some(hist),
        &["src/core.rs"],
        &|p| p == "src/seen.rs",
        10,
    );

    let paths: Vec<&str> = cands.iter().map(|c| c.path.as_str()).collect();
    assert!(!paths.contains(&"src/core.rs"));
    assert!(!paths.contains(&"src/seen.rs"));
    assert!(!paths.contains(&"tests/core_test.rs"));
    assert_eq!(cands[0].path, "src/api.rs");
    assert_eq!(cands[0].reason, "graph+hist");
    assert!(paths.contains(&"src/store.rs"));
    assert!(paths.contains(&"src/config.rs"));

    let limited = prefetch_candidates(&fg, Some(hist), &["src/core.rs"], &|_| false, 1);
    assert_eq!(limited.len(), 1);
}

#[test]
fn counterfactual_simulation_depths_risk_and_format() {
    let fg = build_fast_loc(|g| {
        let target = g.add_node(Kind::Fn, "target_fn".into(), "src/target.rs".into(), 1);
        let d1 = g.add_node(Kind::Fn, "d1".into(), "src/d1.rs".into(), 1);
        let d2 = g.add_node(Kind::Fn, "d2".into(), "src/d2.rs".into(), 1);
        let t1 = g.add_node(Kind::Fn, "t1".into(), "src/d1_test.rs".into(), 1);
        let trans = g.add_node(Kind::Fn, "tr".into(), "src/trans.rs".into(), 1);

        g.add_edge(d1, Op::Call, target);
        g.add_edge(d2, Op::Call, target);
        g.add_edge(t1, Op::Call, target);
        g.add_edge(trans, Op::Call, d1);
    });

    let hist = "CO\tsrc/target.rs\tsrc/schema.rs\t1.100\n";
    let rep = simulate_counterfactual(&fg, Some(hist), "target_fn", 3);
    assert_eq!(rep.matched_files, 1);
    assert_eq!(rep.direct_callers, vec!["src/d1.rs", "src/d2.rs"]);
    assert_eq!(rep.transitive_callers, vec!["src/trans.rs"]);
    assert_eq!(rep.tests, vec!["src/d1_test.rs"]);
    assert_eq!(rep.risk, RiskLevel::Medium);

    let text = rep.format_report();
    assert!(text.contains("CF_TARGET: target_fn (matched_files=1)"));
    assert!(text.contains("RISK: Medium"));
    assert!(text.contains("DIRECT (2): src/d1.rs, src/d2.rs"));
    assert!(text.contains("TRANSITIVE (1): src/trans.rs"));
    assert!(text.contains("TESTS (1): src/d1_test.rs"));
    assert!(text.contains("COCHANGE (1): src/schema.rs:1.10"));
    assert!(text.contains("BLIND_SPOTS: unlinked_cochange:src/schema.rs"));

    // High risk when >= 2 direct callers and no tests
    let fg_untested = build_fast_loc(|g| {
        let target = g.add_node(Kind::Fn, "core".into(), "src/core.rs".into(), 1);
        let c1 = g.add_node(Kind::Fn, "c1".into(), "src/c1.rs".into(), 1);
        let c2 = g.add_node(Kind::Fn, "c2".into(), "src/c2.rs".into(), 1);
        g.add_edge(c1, Op::Call, target);
        g.add_edge(c2, Op::Call, target);
    });
    let high_rep = simulate_counterfactual(&fg_untested, None, "src/core.rs", 2);
    assert_eq!(high_rep.risk, RiskLevel::High);
    assert!(high_rep.format_report().contains("no_covering_tests"));

    // Critical risk when >= 8 direct callers
    let fg_crit = build_fast_loc(|g| {
        let target = g.add_node(Kind::Fn, "hub".into(), "src/hub.rs".into(), 1);
        for i in 0..8 {
            let c = g.add_node(Kind::Fn, format!("c{i}"), format!("src/c{i}.rs"), 1);
            g.add_edge(c, Op::Call, target);
        }
    });
    let crit_rep = simulate_counterfactual(&fg_crit, None, "hub.rs", 1);
    assert_eq!(crit_rep.risk, RiskLevel::Critical);
}

#[test]
fn temporal_profile_handles_non_git_and_real_git_repo() {
    let hist = "CO\tsrc/auth.rs\tsrc/session.rs\t1.800\nMSG\tsrc/auth.rs\ttoken verify expiry\n";

    // Non-git temp dir should gracefully return empty recent_commits
    let non_git = temp_dir("predict_nongit");
    let prof_ng = temporal_profile(&non_git, Some(hist), "src/auth.rs", 5);
    assert_eq!(prof_ng.cochange_peers.len(), 1);
    assert_eq!(prof_ng.hist_tokens, vec!["token", "verify", "expiry"]);
    assert!(prof_ng.recent_commits.is_empty());
    let formatted = prof_ng.format_profile();
    assert!(formatted.contains("TEMPORAL: src/auth.rs"));
    assert!(formatted.contains("COCHANGE (1): src/session.rs:1.80"));
    assert!(formatted.contains("HIST_TOKENS (3): token verify expiry"));
    assert!(formatted.contains("RECENT_COMMITS (0): none"));
    let _ = fs::remove_dir_all(&non_git);

    // Real git repo temp dir
    let git_dir = temp_dir("predict_git");
    let ok_init = Command::new("git")
        .arg("-C")
        .arg(&git_dir)
        .args(["init", "-q"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok_init {
        let _ = Command::new("git")
            .arg("-C")
            .arg(&git_dir)
            .args(["config", "user.email", "test@example.com"])
            .status();
        let _ = Command::new("git")
            .arg("-C")
            .arg(&git_dir)
            .args(["config", "user.name", "Test"])
            .status();
        fs::create_dir_all(git_dir.join("src")).unwrap();
        fs::write(git_dir.join("src/auth.rs"), "pub fn auth() {}\n").unwrap();
        let _ = Command::new("git")
            .arg("-C")
            .arg(&git_dir)
            .args(["add", "src/auth.rs"])
            .status();
        let committed = Command::new("git")
            .arg("-C")
            .arg(&git_dir)
            .args(["commit", "-q", "-m", "feat: add auth"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if committed {
            let prof_g = temporal_profile(&git_dir, Some(hist), "src/auth.rs", 5);
            assert_eq!(prof_g.recent_commits.len(), 1);
            assert!(prof_g.recent_commits[0].contains("feat: add auth"));
        }
    }
    let _ = fs::remove_dir_all(&git_dir);
}

#[test]
fn adapt_plan_handles_streaks_and_prefetch_hints() {
    let fallback = adapt_plan("authentication flow", 3, 2, Some("src/auth.rs"));
    assert_eq!(fallback.strategy, QueryStrategy::FallbackGrep);
    assert_eq!(fallback.recommended_tool, "zincos_grep");
    assert!(!fallback.use_delta);
    assert_eq!(
        fallback.reason,
        "adaptive: repeated low_conf -> fallback grep"
    );

    let single_low = adapt_plan("authentication flow", 3, 1, None);
    assert_eq!(single_low.strategy, QueryStrategy::FallbackGrep);

    let broad_hint = adapt_plan("how does token validation work", 2, 0, Some("src/auth.rs"));
    assert_eq!(broad_hint.strategy, QueryStrategy::BroadConceptual);
    assert!(broad_hint.use_delta);
    assert_eq!(
        broad_hint.reason,
        "adaptive: broad query with ledger + prefetch hint"
    );

    let broad_no_ledger = adapt_plan("how does token validation work", 0, 0, Some("src/auth.rs"));
    assert_eq!(broad_no_ledger.strategy, QueryStrategy::BroadConceptual);
    assert!(!broad_no_ledger.use_delta);
}

#[test]
fn counterfactual_edge_cases_low_depth_clamp_and_transitive_critical() {
    let fg = build_fast_loc(|g| {
        let t = g.add_node(Kind::Fn, "leaf".into(), "src/leaf.rs".into(), 1);
        let d = g.add_node(Kind::Fn, "d".into(), "src/d.rs".into(), 1);
        g.add_edge(d, Op::Call, t);
        // Chain of depth 5 beyond d: d <- n2 <- n3 <- n4 <- n5
        let mut prev = d;
        for depth in 2..=5 {
            let n = g.add_node(Kind::Fn, format!("n{depth}"), format!("src/n{depth}.rs"), 1);
            g.add_edge(n, Op::Call, prev);
            prev = n;
        }
        // Add 15 depth-2 transitive callers via d to trigger transitive >= 15 -> Critical
        for i in 0..15 {
            let m = g.add_node(Kind::Fn, format!("m{i}"), format!("src/m{i}.rs"), 1);
            g.add_edge(m, Op::Call, d);
        }
    });

    // Unmatched target -> Low + target_not_in_graph
    let miss = simulate_counterfactual(&fg, None, "nonexistent", 2);
    assert_eq!(miss.matched_files, 0);
    assert_eq!(miss.risk, RiskLevel::Low);
    assert!(miss.format_report().contains("target_not_in_graph"));

    // max_depth=0 clamps to 1 -> only direct caller src/d.rs, no transitive
    let d0 = simulate_counterfactual(&fg, None, "src/leaf.rs", 0);
    assert_eq!(d0.direct_callers, vec!["src/d.rs"]);
    assert!(d0.transitive_callers.is_empty());

    // max_depth=99 clamps to 4 -> n5 (depth 5) is excluded, transitive >= 15 -> Critical
    let d99 = simulate_counterfactual(&fg, None, "src/leaf.rs", 99);
    assert!(!d99.transitive_callers.contains(&"src/n5.rs".to_string()));
    assert!(d99.transitive_callers.len() >= 15);
    assert_eq!(d99.risk, RiskLevel::Critical);
}

#[test]
fn counterfactual_zero_cost_define_hop_and_indirect_module_blind_spot() {
    // Real scan topology: File --Define--> Symbol, ImporterFile --Import--> File
    let fg = build_fast_loc(|g| {
        let f_mod = g.add_node(Kind::File, "mod10".into(), "pkg/mod10.py".into(), 1);
        let fn_v = g.add_node(Kind::Fn, "validate_gtin".into(), "pkg/mod10.py".into(), 10);
        let f_imp = g.add_node(Kind::File, "models".into(), "api/models.py".into(), 1);
        let f_srv = g.add_node(Kind::File, "server".into(), "api/server.py".into(), 1);
        g.add_edge(f_mod, Op::Define, fn_v);
        g.add_edge(f_imp, Op::Import, f_mod);
        g.add_edge(f_srv, Op::Import, f_imp);
    });
    let rep = simulate_counterfactual(&fg, None, "validate_gtin", 2);
    assert_eq!(rep.direct_callers, vec!["api/models.py"]);
    assert_eq!(rep.transitive_callers, vec!["api/server.py"]);

    // Static callback symbol with no direct callers in a file whose public sibling IS called externally
    let fg_cb = build_fast_loc(|g| {
        let f_drv = g.add_node(Kind::File, "bmp280".into(), "Core/Src/bmp280.c".into(), 1);
        let fn_cb = g.add_node(
            Kind::Fn,
            "stm32_i2c_read".into(),
            "Core/Src/bmp280.c".into(),
            50,
        );
        let fn_pub = g.add_node(
            Kind::Fn,
            "bmp280_init_default".into(),
            "Core/Src/bmp280.c".into(),
            80,
        );
        let f_main = g.add_node(Kind::File, "main".into(), "Core/Src/main.c".into(), 1);
        g.add_edge(f_drv, Op::Define, fn_cb);
        g.add_edge(f_drv, Op::Define, fn_pub);
        g.add_edge(f_main, Op::Call, fn_pub);
    });
    let cb_rep = simulate_counterfactual(&fg_cb, None, "stm32_i2c_read", 2);
    assert!(cb_rep.direct_callers.is_empty());
    assert_eq!(cb_rep.indirect_module_callers, vec!["Core/Src/main.c"]);
    assert!(cb_rep
        .format_report()
        .contains("indirect_via_module:Core/Src/main.c"));
    assert!(cb_rep
        .format_report_with_hint(false)
        .contains("SEMANTIC_HINT: run `zincos sem-impact stm32_i2c_read`"));
    assert!(!rep
        .format_report_with_hint(false)
        .contains("SEMANTIC_HINT:"));
    assert!(rep
        .format_report_with_hint(true)
        .contains("SEMANTIC_HINT: run `zincos sem-impact validate_gtin`"));
    let pub_c_rep = simulate_counterfactual(&fg_cb, None, "bmp280_init_default", 2);
    assert!(!pub_c_rep
        .format_report_with_hint(false)
        .contains("SEMANTIC_HINT:"));
    assert!(pub_c_rep
        .format_report_with_hint(true)
        .contains("SEMANTIC_HINT: run `zincos sem-impact bmp280_init_default`"));

    // Support Python `Class.method` and `file:symbol` notations in counterfactual target resolution
    let fg_notations = build_fast_loc(|g| {
        let f_svc = g.add_node(Kind::File, "svc".into(), "src/svc.py".into(), 1);
        let cls = g.add_node(Kind::Class, "SafetyService".into(), "src/svc.py".into(), 5);
        let m_audit = g.add_node(Kind::Fn, "audit".into(), "src/svc.py".into(), 20);
        let f_other = g.add_node(Kind::File, "other".into(), "src/other.py".into(), 1);
        let m_other = g.add_node(Kind::Fn, "audit".into(), "src/other.py".into(), 10);
        let f_caller = g.add_node(Kind::File, "api".into(), "src/api.py".into(), 1);
        g.add_edge(f_svc, Op::Define, cls);
        g.add_edge(f_svc, Op::Define, m_audit);
        g.add_edge(f_other, Op::Define, m_other);
        g.add_edge(f_caller, Op::Call, m_audit);
    });
    let py_rep = simulate_counterfactual(&fg_notations, None, "SafetyService.audit", 2);
    assert_eq!(py_rep.matched_files, 1);
    assert_eq!(py_rep.direct_callers, vec!["src/api.py"]);
    let file_sym_rep = simulate_counterfactual(&fg_notations, None, "src/svc.py:audit", 2);
    assert_eq!(file_sym_rep.matched_files, 1);
    assert_eq!(file_sym_rep.direct_callers, vec!["src/api.py"]);
}

#[test]
fn m03_counterfactual_detects_inline_rust_cfg_test_module() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let repo = std::env::temp_dir().join(format!("zincos_m03_cf_{}_{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/core.rs"),
        "pub fn compute() -> u32 { 7 }\n\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn it_works() { assert_eq!(super::compute(), 7); }\n}\n",
    )
    .unwrap();
    std::fs::write(
        repo.join("src/main.rs"),
        "fn main() { let _ = compute(); }\n",
    )
    .unwrap();

    let fg = build_fast_loc(|g| {
        let f_core = g.add_node(Kind::File, "core".into(), "src/core.rs".into(), 1);
        let fn_compute = g.add_node(Kind::Fn, "compute".into(), "src/core.rs".into(), 1);
        let f_main = g.add_node(Kind::File, "main".into(), "src/main.rs".into(), 1);
        g.add_edge(f_core, Op::Define, fn_compute);
        g.add_edge(f_main, Op::Call, fn_compute);
    });

    let rep = simulate_counterfactual_in_repo(&fg, None, Some(&repo), "compute", 2);
    assert_eq!(rep.direct_callers, vec!["src/main.rs"]);
    assert!(
        rep.tests
            .iter()
            .any(|t| t == "src/core.rs (inline #[cfg(test)])"),
        "expected inline Rust test coverage, got: {:?}",
        rep.tests
    );
    let formatted = rep.format_report();
    assert!(
        !formatted.contains("no_covering_tests"),
        "must not emit false no_covering_tests:\n{formatted}"
    );
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn history_membership_covers_cochange_message_and_absent_paths() {
    let hist = "CO\tsrc/main.rs\tsrc/tools.rs\t8.579\nMSG\tsrc/grep/mod.rs\tparser skips\n";
    assert!(path_seen_in_history(Some(hist), "src/main.rs"));
    assert!(path_seen_in_history(Some(hist), "src/tools.rs"));
    assert!(path_seen_in_history(Some(hist), "src/grep/mod.rs"));
    assert!(
        path_seen_in_history(Some(hist), "grep/mod.rs"),
        "suffix match"
    );
    assert!(!path_seen_in_history(Some(hist), "src/removed.rs"));
    assert!(
        !path_seen_in_history(Some(hist), "src/grep"),
        "directory prefixes do not match"
    );
    assert!(!path_seen_in_history(None, "src/main.rs"));
}
