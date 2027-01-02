use super::*;

#[test]
fn noise_path_covers_go_rust_tests_and_keeps_prod() {
    for p in [
        "pkg/server/handler_test.go",
        "pkg/testdata/fixture.go",
        "crates/wasmi/benches/benches.rs",
        "crates/foo/bar_test.rs",
        "src/test_auth.py",
        "src/app.spec.ts",
        "src/app.test.js",
        "docs/guide.md",
        "sphinx/themes/basic/static/jquery-3.5.1.js",
        "web/dist/app.min.js",
        "web/dist/vendor.bundle.js",
        "release/fabfile.py",
        "xarray/util/print_versions.py",
    ] {
        assert!(Graph::is_noise_path(p), "expected noise: {p}");
    }
    for p in [
        "pkg/server/handler.go",
        "src/attest.go",
        "crates/wasmi/src/engine/code_map.rs",
        "mobly/base_test.py",
        "src/auth.py",
        "src/app.ts",
    ] {
        assert!(!Graph::is_noise_path(p), "unexpected noise: {p}");
    }
}

#[test]
fn non_test_noise_allows_tests_but_blocks_vendor() {
    assert!(!Graph::is_non_test_noise("app/tests/kodi_browse.rs"));
    assert!(Graph::is_non_test_noise("vendor/foo.rs"));
    assert!(!Graph::is_non_test_noise("src/test_auth.py"));
    assert!(!Graph::is_non_test_noise("pkg/server/handler_test.go"));
    assert!(!Graph::is_non_test_noise("src/app.spec.ts"));
    assert!(Graph::is_non_test_noise("docs/guide.md"));
    assert!(Graph::is_noise_path("app/tests/kodi_browse.rs"));
}

#[test]
fn z2c_save_load_and_owned_fast_loc_roundtrip() {
    let tmp = std::env::temp_dir().join(format!("zincos_z2c_rt_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(tmp.join("src/a.rs"), "pub fn entry() { helper(); }\n").unwrap();
    fs::write(tmp.join("src/b.rs"), "pub fn helper() {}\n").unwrap();
    let g = crate::scan::scan_dir_with_inv(&tmp, None);
    let idx = tmp.join("idx");
    g.save(&idx).unwrap();

    let loaded = Graph::load(&idx).unwrap();
    assert_eq!(loaded.nodes.len(), g.nodes.len());
    assert_eq!(loaded.edges.len(), g.edges.len());

    let raw = fs::read(&idx).unwrap();
    let fg = OwnedFastLoc::from_bytes(&raw).expect("OwnedFastLoc parse");
    assert_eq!(fg.n_nodes(), g.nodes.len());
    assert_eq!(fg.paths.len(), 2);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn graph_save_atomic_no_tmp_leftover_and_cleans_on_error() {
    let tmp = std::env::temp_dir().join(format!("zincos_graph_atomic_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(tmp.join("src/a.rs"), "pub fn alpha() {}\n").unwrap();
    let g = crate::scan::scan_dir_with_inv(&tmp, None);
    let idx = tmp.join("out/idx");
    g.save(&idx).unwrap();

    let entries: Vec<String> = fs::read_dir(tmp.join("out"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(entries.iter().any(|n| n == "idx"));
    assert!(
        !entries.iter().any(|n| n.contains(".tmp.")),
        "leftover tmp files: {entries:?}"
    );
    let loaded = Graph::load(&idx).unwrap();
    assert_eq!(loaded.nodes.len(), g.nodes.len());

    // Error path: destination is an existing directory, so rename fails and tmp must be cleaned up.
    let bad_idx = tmp.join("dir_target");
    fs::create_dir_all(&bad_idx).unwrap();
    assert!(g.save(&bad_idx).is_err());
    let root_entries: Vec<String> = fs::read_dir(&tmp)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        !root_entries.iter().any(|n| n.contains(".tmp.")),
        "leftover tmp on err: {root_entries:?}"
    );

    let _ = fs::remove_dir_all(&tmp);
}
