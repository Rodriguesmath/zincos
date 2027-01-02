use super::*;

#[test]
fn traceback_extracts_go_and_rust_frames() {
    let tb = "goroutine 1 [running]:\n\
              pkg/server/handler.go:42 +0x1a\n\
              /usr/local/go/src/runtime/panic.go:100\n\
              thread 'main' panicked at ./src/engine/vm.rs:88:13:\n";
    let frames = extract_traceback_frames(tb);
    let paths: Vec<&str> = frames.iter().map(|(p, _)| p.as_str()).collect();
    assert!(paths.contains(&"pkg/server/handler.go"));
    assert!(paths.contains(&"src/engine/vm.rs"));
    assert!(!paths.iter().any(|p| p.contains("/go/src/")));
}

#[test]
fn find_sig_impl_case_sensitive_and_large_note() {
    let tmp = std::env::temp_dir().join("zincos_gaps_test");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/player.rs"),
        "pub struct Player;\nimpl Player {\n    pub fn play(&self) {}\n}\n",
    )
    .unwrap();
    // cmd_find
    let f = cmd_find("player|missing", &tmp).unwrap();
    assert_eq!(f.hits, 1);
    assert!(f.out.contains("src/player.rs"));
    assert_eq!(cmd_find("zzz_nope", &tmp).unwrap().hits, 0);
    // cmd_sig impl grouping
    let s = cmd_sig(&tmp.join("src/player.rs")).unwrap();
    assert!(s.contains("impl Player") && s.contains("Player:: pub fn play"));
    // -s case-sensitive
    let g_ci = cmd_grep_opts("player", &tmp, &GrepOpts::default()).unwrap();
    assert_eq!(g_ci.hits, 2);
    let g_cs = cmd_grep_opts(
        "player",
        &tmp,
        &GrepOpts {
            case_sensitive: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g_cs.hits, 0);
    // >1MB skipped footer note
    fs::write(tmp.join("src/big.json"), vec![b'a'; 1_100_000]).unwrap();
    let g_big = cmd_grep_opts("play", &tmp, &GrepOpts::default()).unwrap();
    assert!(
        g_big.out.contains("1 files >1MB skipped"),
        "got: {}",
        g_big.out
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn sig_compact_and_folding_work() {
    assert_eq!(
        compact_sig_line("pub fn foo<'a, T>(x: &'a str) -> &'static str"),
        "pub fn foo<T>(x: &str) -> &str"
    );
    let tmp = std::env::temp_dir().join(format!("zincos_sig_fold_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let mut go = String::from("package p\ntype BigCfg struct {\n");
    for i in 0..18 {
        go.push_str(&format!("  F{i} string\n"));
    }
    go.push_str("}\n");
    fs::write(tmp.join("cfg.go"), go).unwrap();
    let s_go = cmd_sig_opts(&tmp.join("cfg.go"), false).unwrap();
    assert!(s_go.contains("[struct: 18 fields folded]"), "got: {s_go}");

    let ts = "export type Huge = 'a' | 'b' | 'c' | 'd' | 'e' | 'f' | 'g';\n";
    fs::write(tmp.join("u.ts"), ts).unwrap();
    let s_ts = cmd_sig_opts(&tmp.join("u.ts"), false).unwrap();
    assert!(s_ts.contains("| ... (+3 more)"), "got: {s_ts}");
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cmd_brief_combines_loc_slice_and_sig_within_budget() {
    let tmp = std::env::temp_dir().join(format!("zincos_brief_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/auth.rs"),
        "pub fn verify_token(tok: &str) -> bool {\n    !tok.is_empty()\n}\npub fn revoke() {}\n",
    )
    .unwrap();
    let idx = tmp.join("idx");
    let inv = std::path::PathBuf::from(format!("{}.inv", idx.display()));
    crate::scan::scan_dir_with_inv(&tmp, Some(&inv))
        .save(&idx)
        .unwrap();
    let out = cmd_brief("verify_token", &idx, &tmp, 3, 400).unwrap();
    assert!(
        out.contains("LOC:") && out.contains("src/auth.rs"),
        "got: {out}"
    );
    assert!(
        out.contains("SLICE (") && out.contains("verify_token"),
        "got: {out}"
    );
    assert!(out.len() <= 400 * 4 + 64, "exceeded budget: {}", out.len());
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cmd_brief_auto_rebuilds_stale_git_idx() {
    let tmp = std::env::temp_dir().join(format!("zincos_brief_stale_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(tmp.join("src/old.rs"), "pub fn old_sym() {}\n").unwrap();
    let idx = tmp.join(".git/zincos/idx");
    let inv = std::path::PathBuf::from(format!("{}.inv", idx.display()));
    crate::scan::scan_dir_with_inv(&tmp, Some(&inv))
        .save(&idx)
        .unwrap();
    // Add a brand new file after index build (stale index scenario)
    fs::write(
        tmp.join("src/fresh.rs"),
        "pub fn brand_new_cache_sym() -> usize { 42 }\n",
    )
    .unwrap();
    let out = cmd_brief("brand_new_cache_sym", &idx, &tmp, 3, 600).unwrap();
    assert!(
        out.contains("src/fresh.rs") && out.contains("brand_new_cache_sym"),
        "got: {out}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cmd_loc_ram_coarse_vs_fine_format() {
    let tmp = std::env::temp_dir().join(format!("zincos_loc_ram_fmt_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/auth.rs"),
        "pub fn check_token(tok: &str) -> bool {\n    !tok.is_empty()\n}\n",
    )
    .unwrap();
    let idx = tmp.join("idx");
    let inv_path = std::path::PathBuf::from(format!("{}.inv", idx.display()));
    crate::scan::scan_dir_with_inv(&tmp, Some(&inv_path))
        .save(&idx)
        .unwrap();

    let raw_idx = fs::read(&idx).unwrap();
    let raw_inv = fs::read(&inv_path).unwrap();
    let raw_ninv = fs::read(format!("{}.ninv", idx.display())).ok();
    let fg = crate::graph::OwnedFastLoc::from_bytes(&raw_idx).unwrap();
    let inv = crate::intel::FlatInv3::from_zinv3_bytes(&raw_inv).unwrap();
    let mut sc = RamScratch::new(fg.n_nodes(), fg.paths.len(), inv.n_files);

    let coarse_out = cmd_loc_ram(
        "check_token",
        &fg,
        &inv,
        raw_ninv.as_deref(),
        None,
        &mut sc,
        5,
        true,
        false,
        false,
    )
    .unwrap();
    assert!(coarse_out.contains("src/auth.rs"), "got: {coarse_out}");
    assert!(
        !coarse_out.contains("->"),
        "coarse should omit symbols: {coarse_out}"
    );

    let fine_out = cmd_loc_ram(
        "check_token",
        &fg,
        &inv,
        raw_ninv.as_deref(),
        None,
        &mut sc,
        5,
        false,
        false,
        false,
    )
    .unwrap();
    assert!(
        fine_out.contains("src/auth.rs -> ") && fine_out.contains("check_token@1"),
        "got: {fine_out}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn has_test_intent_detects_test_queries_only() {
    for q in [
        "where are the kodi browse tests",
        "pytest fixture setup",
        "conftest mock server",
        "test_auth login",
        "handler_test.go",
        "UnitTest assert helper",
        "app.spec.ts",
    ] {
        assert!(has_test_intent(q), "expected test intent: {q}");
    }
    for q in [
        "verify_token",
        "attestation logic",
        "contest leaderboard",
        "inspect payload",
    ] {
        assert!(!has_test_intent(q), "unexpected test intent: {q}");
    }
}

#[test]
fn cmd_brief_from_loc_formats_slice_and_sig() {
    let tmp = std::env::temp_dir().join(format!("zincos_brief_from_loc_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/auth.rs"),
        "pub fn verify_token(tok: &str) -> bool {\n    !tok.is_empty()\n}\npub fn revoke() {}\n",
    )
    .unwrap();
    let loc_out = "src/auth.rs -> f:verify_token@1\n";
    let out = cmd_brief_from_loc("verify_token", loc_out, &tmp, 400).unwrap();
    assert!(
        out.starts_with("LOC:\nsrc/auth.rs -> f:verify_token@1\n"),
        "got: {out}"
    );
    assert!(
        out.contains("SLICE (src/auth.rs:1):") && out.contains("verify_token"),
        "got: {out}"
    );
    assert!(out.contains("SIG (src/auth.rs):"), "got: {out}");

    let zero = cmd_brief_from_loc("verify_token", "0hit\n", &tmp, 400).unwrap();
    assert_eq!(zero, "LOC:\n0hit\n");
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cmd_brief_from_loc_opts_concise_trims_and_skips_sig() {
    let tmp = std::env::temp_dir().join(format!("zincos_brief_concise_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    let mut src = String::from("pub fn verify_token(tok: &str) -> bool {\n");
    for i in 0..40 {
        src.push_str(&format!("    let _step_{i} = tok.len() + {i};\n"));
    }
    src.push_str("    !tok.is_empty()\n}\npub fn revoke_all() {}\n");
    fs::write(tmp.join("src/auth.rs"), src).unwrap();

    let loc_out =
        "src/auth.rs -> f:verify_token@1\nsrc/other.rs -> f:helper@5\nsrc/third.rs -> f:extra@9\n";
    let full = cmd_brief_from_loc_opts("verify_token", loc_out, &tmp, 800, false).unwrap();
    let concise = cmd_brief_from_loc_opts("verify_token", loc_out, &tmp, 800, true).unwrap();

    assert!(
        concise.len() < full.len(),
        "concise ({}) should be shorter than full ({})",
        concise.len(),
        full.len()
    );
    assert!(
        concise.starts_with("LOC:\nsrc/auth.rs -> f:verify_token@1\nsrc/other.rs -> f:helper@5\n"),
        "got: {concise}"
    );
    assert!(
        !concise.contains("src/third.rs"),
        "expected at most 2 LOC lines: {concise}"
    );
    assert!(
        concise.contains("SLICE (src/auth.rs:1):"),
        "missing SLICE: {concise}"
    );
    assert!(
        !concise.contains("SIG (src/auth.rs):"),
        "expected SIG skipped when SLICE emitted: {concise}"
    );
    let slice_idx = concise.find("\nSLICE (src/auth.rs:1):").unwrap();
    assert!(
        concise[slice_idx..].len() <= 600,
        "SLICE section exceeded 600 bytes: {}",
        concise[slice_idx..].len()
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn test_intent_allows_test_files_in_loc() {
    let tmp = std::env::temp_dir().join(format!("zincos_test_intent_loc_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("app/tests")).unwrap();
    fs::create_dir_all(tmp.join("vendor")).unwrap();
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(tmp.join("src/prod.rs"), "pub fn prod_helper() {}\n").unwrap();
    fs::write(
        tmp.join("app/tests/kodi_browse.rs"),
        "pub fn test_kodi_browse_menu() {}\n",
    )
    .unwrap();
    fs::write(
        tmp.join("vendor/kodi_browse.rs"),
        "pub fn vendor_kodi_browse_menu() {}\n",
    )
    .unwrap();
    let idx = tmp.join("idx");
    let inv_path = std::path::PathBuf::from(format!("{}.inv", idx.display()));
    crate::scan::scan_dir_with_inv(&tmp, Some(&inv_path))
        .save(&idx)
        .unwrap();

    let raw_idx = fs::read(&idx).unwrap();
    let raw_inv = fs::read(&inv_path).unwrap();
    let raw_ninv = fs::read(format!("{}.ninv", idx.display())).ok();

    let out_no_test = cmd_loc_mem(
        "kodi_browse_menu",
        &raw_idx,
        Some(&raw_inv),
        raw_ninv.as_deref(),
        None,
        5,
        false,
        &LocOpts::default(),
    )
    .unwrap();
    assert!(
        !out_no_test.contains("app/tests/kodi_browse.rs")
            && !out_no_test.contains("vendor/kodi_browse.rs"),
        "expected tests filtered without test intent: {out_no_test}"
    );

    let out_with_test = cmd_loc_mem(
        "test kodi_browse_menu",
        &raw_idx,
        Some(&raw_inv),
        raw_ninv.as_deref(),
        None,
        5,
        false,
        &LocOpts::default(),
    )
    .unwrap();
    assert!(
        out_with_test.contains("app/tests/kodi_browse.rs"),
        "expected test file: {out_with_test}"
    );
    assert!(
        !out_with_test.contains("vendor/kodi_browse.rs"),
        "vendor must remain filtered: {out_with_test}"
    );

    let fg = crate::graph::OwnedFastLoc::from_bytes(&raw_idx).unwrap();
    let inv = crate::intel::FlatInv3::from_zinv3_bytes(&raw_inv).unwrap();
    let mut sc = RamScratch::new(fg.n_nodes(), fg.paths.len(), inv.n_files);
    let out_ram = cmd_loc_ram(
        "test kodi_browse_menu",
        &fg,
        &inv,
        raw_ninv.as_deref(),
        None,
        &mut sc,
        5,
        false,
        false,
        false,
    )
    .unwrap();
    assert!(
        out_ram.contains("app/tests/kodi_browse.rs"),
        "expected test file in ram: {out_ram}"
    );
    assert!(
        !out_ram.contains("vendor/kodi_browse.rs"),
        "vendor must remain filtered in ram: {out_ram}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn exact_surfaces_symbol_in_test_and_peripheral_file() {
    let tmp = std::env::temp_dir().join(format!("zincos_exact_loc_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::create_dir_all(tmp.join("tests")).unwrap();
    fs::create_dir_all(tmp.join("examples")).unwrap();
    fs::write(tmp.join("src/core.rs"), "pub fn core_entry() {}\n").unwrap();
    fs::write(
        tmp.join("tests/helper_suite.rs"),
        "pub fn obscure_exact_probe() {}\n",
    )
    .unwrap();
    fs::write(
        tmp.join("examples/demo_usage.rs"),
        "pub fn example_exact_runner() {}\n",
    )
    .unwrap();
    let idx = tmp.join("idx");
    let inv_path = std::path::PathBuf::from(format!("{}.inv", idx.display()));
    crate::scan::scan_dir_with_inv(&tmp, Some(&inv_path))
        .save(&idx)
        .unwrap();

    let raw_idx = fs::read(&idx).unwrap();
    let raw_inv = fs::read(&inv_path).unwrap();
    let raw_ninv = fs::read(format!("{}.ninv", idx.display())).ok();

    let out_default = cmd_loc_mem(
        "obscure_exact_probe",
        &raw_idx,
        Some(&raw_inv),
        raw_ninv.as_deref(),
        None,
        5,
        false,
        &LocOpts::default(),
    )
    .unwrap();
    assert!(
        !out_default.contains("tests/helper_suite.rs"),
        "default opts must filter test file: {out_default}"
    );

    let exact_opts = LocOpts {
        exact: true,
        ..Default::default()
    };
    let out_exact_test = cmd_loc_mem(
        "OBSCURE_EXACT_PROBE",
        &raw_idx,
        Some(&raw_inv),
        raw_ninv.as_deref(),
        None,
        5,
        false,
        &exact_opts,
    )
    .unwrap();
    assert!(
        out_exact_test.contains("tests/helper_suite.rs")
            && out_exact_test.contains("obscure_exact_probe"),
        "exact opts must surface test file symbol: {out_exact_test}"
    );

    let out_exact_peripheral = cmd_loc_mem(
        "example_exact_runner",
        &raw_idx,
        Some(&raw_inv),
        raw_ninv.as_deref(),
        None,
        5,
        false,
        &exact_opts,
    )
    .unwrap();
    assert!(
        out_exact_peripheral.contains("examples/demo_usage.rs")
            && out_exact_peripheral.contains("example_exact_runner"),
        "exact opts must surface peripheral file symbol: {out_exact_peripheral}"
    );

    let out_exact_no_inv = cmd_loc_mem(
        "obscure_exact_probe",
        &raw_idx,
        None,
        raw_ninv.as_deref(),
        None,
        5,
        false,
        &exact_opts,
    )
    .unwrap();
    assert!(
        out_exact_no_inv.contains("tests/helper_suite.rs"),
        "exact opts without inv must surface test file symbol: {out_exact_no_inv}"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn brief_picks_highest_relevance_symbol_instead_of_first_line() {
    let syms = "f:malloc_trim@23, f:audio_snapshot@944, f:play@1000, f:set_audio_track@1075, f:decode_state@1237";
    let picked = pick_best_brief_sym(syms, "playback stream audio decode").unwrap();
    assert_ne!(
        picked.0, "malloc_trim",
        "must not pick unrelated line-1 symbol"
    );
    assert!(
        matches!(
            picked.0,
            "audio_snapshot" | "set_audio_track" | "decode_state"
        ),
        "got: {picked:?}"
    );

    let c_syms = "f:bmp280_reset@17, f:bmp280_is_measuring@36, f:bmp280_read_raw@167, f:bmp280_read_data@185";
    let picked_c = pick_best_brief_sym(c_syms, "mpu6050 bmp280 i2c read calibration").unwrap();
    assert_eq!(picked_c.0, "bmp280_read_raw");
    assert_eq!(picked_c.1, 167);
}

/// Naming the type a goal mentions is often right; slicing it is not, because a newtype is
/// one line and the declaration is already in the signature block above the slice.
#[test]
fn brief_slices_a_sibling_with_a_body_when_the_best_name_has_none() {
    let tmp = std::env::temp_dir().join(format!("zincos_brief_span_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let file = tmp.join("session.rs");
    fs::write(
        &file,
        "pub struct SessionId(pub u64);\n\npub fn verify_session_token(raw: &str) -> bool {\n    let id = raw.len();\n    id > 0\n}\n",
    )
    .unwrap();

    let syms = "t:SessionId@1, f:verify_session_token@3";
    let picked = pick_brief_sym_with_body(&file, syms, "session token verification").unwrap();
    assert_eq!(
        picked,
        ("verify_session_token", 3),
        "a one-line type cannot answer a body question"
    );

    // Nothing better in the list: the best name is still the answer.
    let only_thin = "t:SessionId@1";
    let picked = pick_brief_sym_with_body(&file, only_thin, "session token verification");
    assert_eq!(picked, Some(("SessionId", 1)));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn sig_extracts_cpp_header_class_methods_and_out_of_line_defs() {
    let tmp = std::env::temp_dir().join(format!("zincos_sig_cpp_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let hpp = tmp.join("DspEngine.hpp");
    let cpp = tmp.join("DspEngine.cpp");
    fs::write(
        &hpp,
        "class DspEngine\n{\npublic:\n    DspEngine();\n    ~DspEngine() = default;\n    float ProcessSample(float x);\nprivate:\n    float sr_;\n};\n",
    )
    .unwrap();
    fs::write(
        &cpp,
        "DspEngine::DspEngine() : sr_(48000.0f) {}\nfloat DspEngine::ProcessSample(float x) { return x; }\n",
    )
    .unwrap();

    let sig_h = cmd_sig_opts(&hpp, true).unwrap();
    assert!(sig_h.contains(":C: class DspEngine"), "got: {sig_h}");
    assert!(sig_h.contains("DspEngine:: DspEngine()"), "got: {sig_h}");
    assert!(sig_h.contains("DspEngine:: ~DspEngine()"), "got: {sig_h}");
    assert!(
        sig_h.contains("DspEngine:: float ProcessSample(float x)"),
        "got: {sig_h}"
    );

    let sig_c = cmd_sig_opts(&cpp, true).unwrap();
    assert!(
        sig_c.contains("L1:f: DspEngine::DspEngine()"),
        "got: {sig_c}"
    );
    assert!(
        sig_c.contains("L2:f: float DspEngine::ProcessSample(float x)"),
        "got: {sig_c}"
    );
    let _ = fs::remove_dir_all(&tmp);
}

/// The marker is an instruction, not decoration: a low-confidence loc already told the
/// caller to widen, so the brief must widen too instead of slicing one body and stopping.
#[test]
fn a_low_confidence_brief_slices_more_than_one_candidate() {
    let tmp = std::env::temp_dir().join(format!("zincos_brief_widen_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::write(
        tmp.join("src/auth.rs"),
        "pub fn verify_token(tok: &str) -> bool {\n    !tok.is_empty()\n}\n",
    )
    .unwrap();
    fs::write(
        tmp.join("src/session.rs"),
        "pub fn verify_session(sid: u64) -> bool {\n    sid != 0\n}\n",
    )
    .unwrap();
    let plain = "src/auth.rs -> f:verify_token@1\nsrc/session.rs -> f:verify_session@1\n";
    let low = format!("{plain}-- low conf (top=0.71 p=0.31); ranks 2-10 hold the edit ~3x more often -- read them before zincos g\n");

    let confident = cmd_brief_from_loc("verify_token", plain, &tmp, 800).unwrap();
    assert_eq!(
        confident.matches("SLICE (").count(),
        1,
        "a confident answer must not spend budget on a second body: {confident}"
    );

    let widened = cmd_brief_from_loc("verify_token", &low, &tmp, 800).unwrap();
    assert_eq!(
        widened.matches("SLICE (").count(),
        2,
        "the low-confidence brief should slice the ranked candidates too: {widened}"
    );
    assert!(
        widened.contains("SLICE (src/auth.rs:1):") && widened.contains("SLICE (src/session.rs:1):"),
        "got: {widened}"
    );
    assert_eq!(
        widened.matches("SIG (").count(),
        1,
        "only the primary candidate earns a signature block: {widened}"
    );
    assert!(widened.len() <= 800 * 4, "budget blown: {}", widened.len());
    let _ = fs::remove_dir_all(&tmp);
}

/// The cut-off summary names directories, not files, so prefixing it would invent a path.
#[test]
fn map_rows_take_the_repo_relative_prefix_and_the_summary_does_not() {
    let out = "args.rs: parse_build_args (+2)\n+106 more in 17 dirs: tests/fixtures 25\n";
    let relabeled = crate::tools::relabel_map_paths(out, "src/cli/");
    assert!(
        relabeled.starts_with("src/cli/args.rs: parse_build_args (+2)\n"),
        "got:{relabeled}"
    );
    assert!(
        relabeled.contains("\n+106 more in 17 dirs"),
        "got:{relabeled}"
    );
    // Mapping the root itself needs no prefix.
    assert_eq!(crate::tools::relabel_map_paths(out, "."), out);
}

/// `sig` answers "what does this file offer"; the doc sentence is most of that answer, and it
/// lives outside the definition. `--compact` keeps the old budget shape for `brief`.
#[test]
fn sig_carries_the_doc_sentence_unless_compact() {
    let dir = std::env::temp_dir().join(format!("zincos_sig_doc_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("lib.rs");
    std::fs::write(
        &f,
        "/// Fuses the three score channels into `fused`, in place.\n\
         pub fn blend_stage2(a: f32, b: f32) -> f32 {\n    a + b\n}\n",
    )
    .unwrap();

    let full = crate::tools::cmd_sig_opts(&f, false).unwrap();
    assert!(
        full.contains("-- Fuses the three score channels into `fused`, in place."),
        "got:\n{full}"
    );
    let compact = crate::tools::cmd_sig_opts(&f, true).unwrap();
    assert!(
        !compact.contains("Fuses the three"),
        "a brief must not pay for prose:\n{compact}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
