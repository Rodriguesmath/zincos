use super::*;

#[test]
fn zinv3_flat_and_bm25f_field_weighting_works() {
    let files = [
        (
            "src/noise.rs".to_string(),
            "fn a() { /* token token */ }\n".to_string(),
        ),
        (
            "src/auth_token.rs".to_string(),
            "pub fn verify_session() -> bool { true }\n".to_string(),
        ),
        (
            "src/other.rs".to_string(),
            "fn unrelated() { let x = 1; }\n".to_string(),
        ),
    ];
    let pairs: Vec<(String, String)> = files.iter().map(|(p, c)| (p.clone(), c.clone())).collect();
    let tmp = std::env::temp_dir().join(format!("zincos_intel_z3_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    for (p, c) in &pairs {
        fs::write(tmp.join(p), c).unwrap();
    }
    let inv_path = tmp.join("idx.inv");
    let _g = crate::scan::scan_dir_with_inv(&tmp, Some(&inv_path));
    let bytes = fs::read(&inv_path).unwrap();
    assert!(bytes.starts_with(b"ZINV3\0"));

    let flat = FlatInv3::from_zinv3_bytes(&bytes).expect("FlatInv3 parse");
    assert_eq!(flat.n_files, 3);
    let q1: crate::graph::FxHashMap<String, f32> = weighted_query_tokens_pub("auth_token")
        .into_iter()
        .collect();
    let hits = query_inv_bm25f_zinv3(&bytes, &q1, 3);
    assert!(!hits.is_empty());
    assert_eq!(
        hits[0].0, "src/auth_token.rs",
        "path/sym field should outrank body noise: {hits:?}"
    );

    let mut q2: crate::graph::FxHashMap<String, f32> = crate::graph::FxHashMap::default();
    q2.insert("sessio".to_string(), 1.0);
    let hits_prefix = query_inv_bm25f_zinv3(&bytes, &q2, 3);
    assert!(
        hits_prefix.iter().any(|(p, _)| p == "src/auth_token.rs"),
        "prefix fallback failed: {hits_prefix:?}"
    );

    // Non-ASCII / CJK query must never panic on prefix slicing
    let mut sc = Vec::new();
    let mut touched = Vec::new();
    let _ = flat.query_bm25f("ログ解析 线程エラー", 3, &mut sc, &mut touched);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn hist_boost_handles_cochange_and_msg_tokens() {
    let hist = "CO\tsrc/a.rs\tsrc/b.rs\t1.5\nMSG\tsrc/c.rs\tsession timeout token\n";
    let boosts = query_hist_boost_str(hist, "fix session timeout", &["src/a.rs"]);
    let b_map: std::collections::HashMap<_, _> = boosts.into_iter().collect();
    assert!(
        b_map.get("src/b.rs").copied().unwrap_or(0.0) > 0.0,
        "expected co-change boost for src/b.rs"
    );
    assert!(
        b_map.get("src/c.rs").copied().unwrap_or(0.0) > 0.0,
        "expected commit-msg boost for src/c.rs"
    );
}

#[test]
fn weighted_query_tokens_downweights_boilerplate() {
    let issue = "Crash in ParseHeader\nExpected behavior:\nshould not panic please\n";
    let toks = weighted_query_tokens_pub(issue);
    let map: std::collections::HashMap<_, _> = toks.into_iter().collect();
    assert!(
        map.get("parseheader").copied().unwrap_or(0.0) > 0.0
            || map.get("parse").copied().unwrap_or(0.0) > 0.0
    );
    assert!(
        !map.contains_key("please"),
        "issue template stopword should be filtered"
    );
}

#[test]
fn deps_for_snippet_includes_same_file_helper_callees_outside_snippet() {
    let tmp = std::env::temp_dir().join(format!("zincos_deps_samefile_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join(".zincos")).unwrap();
    let c_file = tmp.join("sensor.c");
    fs::write(
        &c_file,
        "int read_raw(void) {\n    return 1;\n}\n\nint read_data(void) {\n    return read_raw();\n}\n",
    )
    .unwrap();
    let idx = tmp.join(".zincos/idx");
    let g = crate::scan::scan_dir_with_inv(&tmp, None);
    g.save(&idx).unwrap();
    let snip = "sensor.c#5-7 (read_data)\n5|int read_data(void) {\n6|    return read_raw();\n7|}\n";
    let deps = deps_for_snippet(Path::new("./sensor.c"), Some(snip), &idx, 8, false).unwrap();
    assert!(
        deps.contains("read_raw@sensor.c#1"),
        "expected same-file helper in DEPS:\n{deps}"
    );
    assert!(
        !deps.contains("read_data@sensor.c#5"),
        "snippet should not list itself:\n{deps}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn m02_deps_for_snippet_filters_unrelated_stdlib_method_collisions() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp = std::env::temp_dir().join(format!("zincos_m02_deps_{}_{nanos}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join(".zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/cache.rs"),
        "pub struct Cache;\nimpl Cache {\n    pub fn insert(&mut self, k: &str) { let _ = k; }\n}\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/helper.rs"),
        "pub fn custom_domain_helper() -> u32 { 42 }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/grep.rs"),
        "use std::collections::HashSet;\npub fn run() -> u32 {\n    let mut seen_rel = HashSet::new();\n    seen_rel.insert(\"a\");\n    custom_domain_helper()\n}\n",
    )
    .unwrap();
    let idx = tmp.join(".zincos/idx");
    let g = crate::scan::scan_dir_with_inv(&tmp, None);
    g.save(&idx).unwrap();

    let snip = "src/grep.rs#2-6 (run)\n2|pub fn run() -> u32 {\n3|    let mut seen_rel = HashSet::new();\n4|    seen_rel.insert(\"a\");\n5|    custom_domain_helper()\n6|}\n";
    let deps = deps_for_snippet(Path::new("src/grep.rs"), Some(snip), &idx, 8, false).unwrap();
    assert!(
        deps.contains("custom_domain_helper@src/helper.rs"),
        "real custom callee should stay in DEPS:\n{deps}"
    );
    assert!(
        !deps.contains("insert@src/cache.rs"),
        "stdlib HashSet::insert must not collide with unrelated Cache::insert:\n{deps}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

/// A frame outside every indexed definition gets a landmark, not a name: Rust test functions
/// are skipped by the indexer on purpose, so a failing `tests::adds` has no symbol of its own
/// and `f:add@1` would claim the failure is inside `add`.
#[test]
fn a_trace_frame_outside_a_definition_is_marked_as_a_landmark() {
    let dir = std::env::temp_dir().join(format!("zincos_trace_land_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn adds() {\n        assert_eq!(add(1, 2), 4);\n    }\n}\n",
    )
    .unwrap();
    // `.zincos/` is how a caller spells "this index belongs to this tree", and it is what the
    // root inference reads; an index at an arbitrary path falls back to the process cwd.
    let idx = dir.join(".zincos/idx");
    fs::create_dir_all(idx.parent().unwrap()).unwrap();
    let g = crate::scan::scan_dir(&dir);
    g.save(&idx).unwrap();

    let inside = super::trace_str("panicked at src/lib.rs:2:5", &idx).unwrap();
    assert!(inside.contains("src/lib.rs#2 -> f:add@1"), "got:\n{inside}");
    assert!(!inside.contains('~'), "got:\n{inside}");

    let outside = super::trace_str("panicked at src/lib.rs:10:9", &idx).unwrap();
    assert!(
        outside.contains("src/lib.rs#10 -> ~f:add@1"),
        "got:\n{outside}"
    );
    assert!(outside.contains("marks a landmark"), "got:\n{outside}");
    let _ = fs::remove_dir_all(&dir);
}

/// A cargo run prints its build progress whether it passes or fails, so those lines say
/// nothing about why it failed; the failure and its frame are what the caller needs.
#[test]
fn a_failure_report_drops_toolchain_progress() {
    let raw = "   Compiling chk v0.1.0 (/tmp/chk)\n    Finished `test` profile in 0.56s\n     Running unittests src/lib.rs\n\
               test tests::adds ... FAILED\n\
               thread 'tests::adds' panicked at src/lib.rs:10:9:\n\
               note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n\
               error: test failed, to rerun pass `--lib`\n";
    let out = super::ops::compact_log_str(raw, 40);
    assert!(!out.contains("Compiling chk"), "got:\n{out}");
    assert!(!out.contains("Running unittests"), "got:\n{out}");
    assert!(!out.contains("RUST_BACKTRACE"), "got:\n{out}");
    assert!(out.contains("tests::adds ... FAILED"), "got:\n{out}");
    assert!(out.contains("panicked at src/lib.rs:10:9"), "got:\n{out}");
}
