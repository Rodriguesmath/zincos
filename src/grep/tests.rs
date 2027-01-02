use super::*;

#[cfg(target_arch = "x86_64")]
#[test]
fn avx2_matches_scalar_find_ci_ascii() {
    if !is_x86_feature_detected!("avx2") {
        return;
    }
    let hay = format!("{}AbCdEf{}z", "x".repeat(40), "y".repeat(40));
    let needle = b"abcdef";
    let got = unsafe { find_ci_ascii_avx2(hay.as_bytes(), needle) };
    assert_eq!(got, Some(40));
    assert_eq!(
        unsafe { find_ci_ascii_avx2(hay.as_bytes(), b"notfound") },
        None
    );
}

#[test]
fn rank_and_per_file_prioritizes_code_and_caps_hits() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp =
        std::env::temp_dir().join(format!("zincos_grep_rank_{}_{}", std::process::id(), nanos));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("tests")).unwrap();

    fs::write(
        tmp.join("a_doc.md"),
        "# doc needle_tok\nsecond needle_tok\nthird needle_tok\n",
    )
    .unwrap();
    fs::write(
        tmp.join("b_cfg.json"),
        "{\"a\": \"needle_tok\",\n \"b\": \"needle_tok\",\n \"c\": \"needle_tok\"}\n",
    )
    .unwrap();
    fs::write(
        tmp.join("tests/t_case.rs"),
        "fn t1() { /* needle_tok */ }\nfn t2() { /* needle_tok */ }\nfn t3() { /* needle_tok */ }\n",
    )
    .unwrap();
    fs::write(
        tmp.join("z_src.rs"),
        "fn main() { /* needle_tok */ }\nfn helper() { /* needle_tok */ }\n",
    )
    .unwrap();

    let ranked = cmd_grep_opts(
        "needle_tok",
        &tmp,
        &GrepOpts {
            rank: true,
            per_file: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(ranked.hits, 11);

    let pos_src = ranked.out.find("z_src.rs").unwrap();
    let pos_test = ranked.out.find("tests/t_case.rs").unwrap();
    let pos_md = ranked.out.find("a_doc.md").unwrap();
    let pos_json = ranked.out.find("b_cfg.json").unwrap();
    assert!(
        pos_src < pos_test,
        "expected z_src.rs before tests/t_case.rs:\n{}",
        ranked.out
    );
    assert!(
        pos_test < pos_json,
        "expected tests/t_case.rs before b_cfg.json:\n{}",
        ranked.out
    );
    assert!(
        pos_json < pos_md,
        "expected b_cfg.json before a_doc.md:\n{}",
        ranked.out
    );

    // Verify per_file: 1 caps rendered hit lines to 1 per file and shows +Nh truncation markers.
    assert!(
        ranked.out.contains("  1:fn main()"),
        "missing first hit in z_src.rs:\n{}",
        ranked.out
    );
    assert!(
        !ranked.out.contains("  2:fn helper()"),
        "second hit should be capped:\n{}",
        ranked.out
    );
    assert!(
        ranked.out.contains("  +1h\n"),
        "missing +1h for z_src.rs:\n{}",
        ranked.out
    );
    assert!(
        ranked.out.contains("  +2h\n"),
        "missing +2h for 3-hit files:\n{}",
        ranked.out
    );

    // Default behavior (rank: false, per_file: 0) remains alphabetical and uncapped at 1.
    let default_res = cmd_grep_opts("needle_tok", &tmp, &GrepOpts::default()).unwrap();
    assert!(
        default_res.out.find("a_doc.md").unwrap() < default_res.out.find("z_src.rs").unwrap(),
        "expected alphabetical order when rank=false:\n{}",
        default_res.out
    );
    assert!(default_res.out.contains("  2:fn helper()"));

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn r01_repo_relative_paths_multi_filter_and_roundtrip() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let repo =
        std::env::temp_dir().join(format!("zincos_r01_rel_{}_{}", std::process::id(), nanos));
    let _ = fs::remove_dir_all(&repo);
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join("Core/Inc")).unwrap();
    fs::create_dir_all(repo.join("Core/Src")).unwrap();
    fs::create_dir_all(repo.join("Drivers/HAL/Src")).unwrap();

    fs::write(repo.join("Core/Inc/bmp280.h"), "int bmp280_init(void);\n").unwrap();
    fs::write(
        repo.join("Core/Src/bmp280.c"),
        "#include \"bmp280.h\"\nint bmp280_init(void) {\n    return HAL_SPI_Transmit();\n}\n",
    )
    .unwrap();
    fs::write(
        repo.join("Drivers/HAL/Src/hal_spi.c"),
        "int HAL_SPI_Transmit(void) { return 0; }\n",
    )
    .unwrap();

    // 1. Single subdirectory filter preserves repo-relative prefix in `f`
    let f_res = cmd_find_in_repo(&repo, &repo, ".h", &[PathBuf::from("Core")]).unwrap();
    assert_eq!(f_res.hits, 1);
    assert!(
        f_res.out.starts_with("Core/Inc/bmp280.h\n"),
        "got:\n{}",
        f_res.out
    );
    assert_eq!(f_res.matches[0].path, "Core/Inc/bmp280.h");

    // 2. Standalone cmd_find on subdirectory inside a git repo also preserves prefix
    let f_sub = cmd_find(".h", &repo.join("Core")).unwrap();
    assert!(
        f_sub.out.starts_with("Core/Inc/bmp280.h\n"),
        "got:\n{}",
        f_sub.out
    );

    // 3. Multi-filter grep (literal + regex) emits full repo-relative prefixes and deduplicates overlaps
    let g_lit = cmd_grep_in_repo(
        &repo,
        &repo,
        "HAL_SPI_Transmit",
        &[
            PathBuf::from("Core"),
            PathBuf::from("Core/Src"),
            PathBuf::from("Drivers"),
        ],
        &GrepOpts {
            collect_matches: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        g_lit.hits, 2,
        "overlapping Core + Core/Src must deduplicate:\n{}",
        g_lit.out
    );
    assert!(
        g_lit.out.contains("Core/Src/bmp280.c\n"),
        "got:\n{}",
        g_lit.out
    );
    assert!(
        g_lit.out.contains("Drivers/HAL/Src/hal_spi.c\n"),
        "got:\n{}",
        g_lit.out
    );
    assert_eq!(
        g_lit.out.matches("-- ").count(),
        1,
        "must emit single footer:\n{}",
        g_lit.out
    );
    assert_eq!(
        g_lit.matches,
        vec![
            GrepMatch {
                path: "Core/Src/bmp280.c".into(),
                line: 3,
                column: 12
            },
            GrepMatch {
                path: "Drivers/HAL/Src/hal_spi.c".into(),
                line: 1,
                column: 5
            },
        ]
    );

    let g_rx = cmd_grep_in_repo(
        &repo,
        &repo,
        "HAL_SPI_[A-Za-z]+",
        &[PathBuf::from("Core"), PathBuf::from("Drivers")],
        &GrepOpts {
            regex: true,
            collect_matches: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(g_rx.hits, 2);
    assert_eq!(g_rx.matches[0].path, "Core/Src/bmp280.c");
    assert_eq!(g_rx.matches[0].line, 3);
    assert_eq!(g_rx.matches[0].column, 12);
    assert_eq!(g_rx.matches[1].path, "Drivers/HAL/Src/hal_spi.c");

    // 4. Invocation from a subdirectory (`base_dir = repo/Core`, target = `Inc`) still emits repo-relative path
    let f_from_sub =
        cmd_find_in_repo(&repo, &repo.join("Core"), ".h", &[PathBuf::from("Inc")]).unwrap();
    assert!(
        f_from_sub.out.starts_with("Core/Inc/bmp280.h\n"),
        "got:\n{}",
        f_from_sub.out
    );

    // 5. Round-trip: every path emitted by `f` and `g` resolves directly against `repo` for read, sig, and extract
    for rel in [
        f_res.matches[0].path.as_str(),
        g_lit.matches[0].path.as_str(),
        g_lit.matches[1].path.as_str(),
    ] {
        let full = repo.join(rel);
        assert!(
            full.is_file(),
            "round-trip read missing: {}",
            full.display()
        );
        let sig = crate::tools::cmd_sig(&full).unwrap();
        assert!(!sig.is_empty(), "round-trip sig empty for {rel}");
    }
    let spec = format!(
        "{}:bmp280_init",
        repo.join(&g_lit.matches[0].path).display()
    );
    let extracted =
        crate::tools::cmd_extract(&spec, &repo.join(".git/zincos/idx"), false, None, None).unwrap();
    assert!(
        extracted.contains("HAL_SPI_Transmit"),
        "round-trip extract failed: {extracted}"
    );

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn r01_spaces_unicode_and_colon_paths_preserve_coordinates() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let repo = std::env::temp_dir().join(format!(
        "zincos_r01_special_{}_{}",
        std::process::id(),
        nanos
    ));
    let _ = fs::remove_dir_all(&repo);
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join("dir with spaces/módulo café")).unwrap();
    fs::write(
        repo.join("dir with spaces/módulo café/ação.rs"),
        "pub fn café_token() { /* special_hit */ }\n",
    )
    .unwrap();

    #[cfg(unix)]
    {
        fs::create_dir_all(repo.join("ns:v1")).unwrap();
        fs::write(
            repo.join("ns:v1/mod:part.rs"),
            "pub fn colon_path() { /* special_hit */ }\n",
        )
        .unwrap();
    }

    let f_res = cmd_find_in_repo(&repo, &repo, ".rs", &[PathBuf::from("dir with spaces")]).unwrap();
    assert_eq!(f_res.hits, 1);
    assert_eq!(f_res.matches[0].path, "dir with spaces/módulo café/ação.rs");

    let g_res = cmd_grep_in_repo(
        &repo,
        &repo,
        "special_hit",
        &[PathBuf::from(".")],
        &GrepOpts {
            collect_matches: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(g_res.matches.iter().any(|m| {
        m.path == "dir with spaces/módulo café/ação.rs" && m.line == 1 && m.column > 1
    }));
    #[cfg(unix)]
    {
        assert!(
            g_res
                .matches
                .iter()
                .any(|m| { m.path == "ns:v1/mod:part.rs" && m.line == 1 && m.column == 26 }),
            "colon path match missing: {:?}",
            g_res.matches
        );
        assert!(repo.join("ns:v1/mod:part.rs").is_file());
    }

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn r01_symlinks_and_root_mismatch_cannot_escape_root() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let parent =
        std::env::temp_dir().join(format!("zincos_r01_sec_{}_{}", std::process::id(), nanos));
    let _ = fs::remove_dir_all(&parent);
    let repo_a = parent.join("repo_a");
    let repo_b = parent.join("repo_b");
    let outside = parent.join("outside_secret");
    fs::create_dir_all(repo_a.join(".git")).unwrap();
    fs::create_dir_all(repo_a.join("src/sub")).unwrap();
    fs::create_dir_all(repo_b.join(".git")).unwrap();
    fs::create_dir_all(repo_b.join("src")).unwrap();
    fs::create_dir_all(&outside).unwrap();

    fs::write(repo_a.join("src/inside.rs"), "fn needle_safe() {}\n").unwrap();
    fs::write(repo_b.join("src/other.rs"), "fn needle_safe() {}\n").unwrap();
    fs::write(
        outside.join("secret.rs"),
        "fn needle_safe() { /* LEAKED_OUTSIDE */ }\n",
    )
    .unwrap();

    // Root mismatch via relative escape `../outside_secret`
    let err_rel = cmd_grep_in_repo(
        &repo_a,
        &repo_a,
        "needle_safe",
        &[PathBuf::from("../outside_secret")],
        &GrepOpts::default(),
    )
    .unwrap_err();
    assert!(
        err_rel.contains("escapes repository root"),
        "got: {err_rel}"
    );

    // Root mismatch across two different repositories
    let resolved_root =
        resolve_search_repo_root(None, &parent, &[repo_a.join("src"), repo_b.join("src")]).unwrap();
    let err_mismatch = cmd_grep_in_repo(
        &resolved_root,
        &parent,
        "needle_safe",
        &[repo_a.join("src"), repo_b.join("src")],
        &GrepOpts::default(),
    )
    .unwrap_err();
    assert!(
        err_mismatch.contains("escapes repository root"),
        "got: {err_mismatch}"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        // Internal file symlink, internal cyclic dir symlink, external file & dir symlinks
        symlink(
            repo_a.join("src/inside.rs"),
            repo_a.join("src/sub/internal_link.rs"),
        )
        .unwrap();
        symlink(repo_a.join("src"), repo_a.join("src/sub/loop_dir")).unwrap();
        symlink(outside.join("secret.rs"), repo_a.join("src/ext_file.rs")).unwrap();
        symlink(&outside, repo_a.join("src/ext_dir")).unwrap();

        // Directory walk (literal, regex, find) must skip external symlinks, not loop, and deduplicate internal symlinks
        let g_lit = cmd_grep_in_repo(
            &repo_a,
            &repo_a,
            "needle_safe",
            &[PathBuf::from("src")],
            &GrepOpts::default(),
        )
        .unwrap();
        assert_eq!(
            g_lit.hits, 1,
            "must not leak external or duplicate internal symlink:\n{}",
            g_lit.out
        );
        assert!(!g_lit.out.contains("LEAKED_OUTSIDE") && !g_lit.out.contains("secret.rs"));
        assert!(g_lit.out.contains("src/inside.rs"));

        let g_rx = cmd_grep_in_repo(
            &repo_a,
            &repo_a,
            "needle_.*",
            &[PathBuf::from("src")],
            &GrepOpts {
                regex: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            g_rx.hits, 1,
            "regex walk leaked or duplicated:\n{}",
            g_rx.out
        );
        assert!(!g_rx.out.contains("LEAKED_OUTSIDE"));

        let f_res = cmd_find_in_repo(&repo_a, &repo_a, ".rs", &[PathBuf::from("src")]).unwrap();
        assert_eq!(f_res.hits, 1, "find leaked or duplicated:\n{}", f_res.out);
        assert_eq!(f_res.matches[0].path, "src/inside.rs");

        // Explicit target pointing to external symlink must error out
        let err_ext = cmd_grep_in_repo(
            &repo_a,
            &repo_a,
            "needle_safe",
            &[PathBuf::from("src/ext_file.rs")],
            &GrepOpts::default(),
        )
        .unwrap_err();
        assert!(
            err_ext.contains("escapes repository root"),
            "got: {err_ext}"
        );

        // Explicit target pointing to internal symlink resolves cleanly to canonical repo-relative path
        let ok_int = cmd_grep_in_repo(
            &repo_a,
            &repo_a,
            "needle_safe",
            &[PathBuf::from("src/sub/internal_link.rs")],
            &GrepOpts::default(),
        )
        .unwrap();
        assert_eq!(ok_int.hits, 1);
        assert!(
            ok_int.out.starts_with("src/inside.rs\n"),
            "got:\n{}",
            ok_int.out
        );
    }

    let _ = fs::remove_dir_all(&parent);
}

#[test]
fn r06_hidden_config_allowlist_flag_gitignore_and_secret_protection() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let repo = std::env::temp_dir().join(format!(
        "zincos_r06_hidden_{}_{}",
        std::process::id(),
        nanos
    ));
    let _ = fs::remove_dir_all(&repo);
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join(".github/workflows")).unwrap();
    fs::create_dir_all(repo.join(".vscode")).unwrap();
    fs::create_dir_all(repo.join(".hidden_nested/sub")).unwrap();
    fs::create_dir_all(repo.join(".hidden_ignored")).unwrap();

    fs::write(
        repo.join(".git/config"),
        "[core]\n\tmarker_token = GIT_SECRET\n",
    )
    .unwrap();
    fs::write(
        repo.join(".github/workflows/ci.yml"),
        "run: pytest # marker_token\n",
    )
    .unwrap();
    fs::write(
        repo.join(".gitlab-ci.yml"),
        "script: pytest # marker_token\n",
    )
    .unwrap();
    fs::write(
        repo.join(".vscode/settings.json"),
        "{\"note\": \"marker_token\"}\n",
    )
    .unwrap();
    fs::write(
        repo.join(".env.example"),
        "API_KEY=example # marker_token\n",
    )
    .unwrap();
    fs::write(
        repo.join(".env"),
        "API_KEY=REAL_SECRET_MARKER marker_token\n",
    )
    .unwrap();
    fs::write(
        repo.join(".env.production"),
        "DB_PASS=PROD_SECRET marker_token\n",
    )
    .unwrap();
    fs::write(repo.join("tls.key"), "PRIVATE KEY marker_token\n").unwrap();
    fs::write(
        repo.join(".hidden_nested/sub/cfg.yml"),
        "nested: marker_token\n",
    )
    .unwrap();
    fs::write(
        repo.join(".hidden_ignored/skip.yml"),
        "ignored: marker_token\n",
    )
    .unwrap();
    fs::write(repo.join(".gitignore"), ".hidden_ignored/\n").unwrap();

    // 1. Default policy: allowlisted CI/editor config visible; .git, secrets, and non-allowlisted hidden excluded
    let f_def = cmd_find_in_repo_opts(
        &repo,
        &repo,
        ".yml|.json|.env|config",
        &[PathBuf::from(".")],
        false,
    )
    .unwrap();
    assert!(
        f_def.out.contains(".github/workflows/ci.yml"),
        "missing .github/workflows: {}",
        f_def.out
    );
    assert!(
        f_def.out.contains(".gitlab-ci.yml"),
        "missing .gitlab-ci.yml: {}",
        f_def.out
    );
    assert!(
        f_def.out.contains(".vscode/settings.json"),
        "missing .vscode: {}",
        f_def.out
    );
    assert!(
        f_def.out.contains(".env.example"),
        "missing .env.example: {}",
        f_def.out
    );
    assert!(
        !f_def.out.contains(".git/config"),
        "leaked .git/config: {}",
        f_def.out
    );
    assert!(
        !f_def.out.contains("\n.env\n") && !f_def.out.starts_with(".env\n"),
        "leaked .env: {}",
        f_def.out
    );
    assert!(
        !f_def.out.contains(".env.production"),
        "leaked .env.production: {}",
        f_def.out
    );
    assert!(
        !f_def.out.contains(".hidden_nested"),
        "unexpected hidden_nested without --hidden: {}",
        f_def.out
    );

    // 2. Literal and regex grep find .github/workflows/*.yml with full prefix by default
    let g_lit = cmd_grep_in_repo(
        &repo,
        &repo,
        "pytest",
        &[PathBuf::from(".")],
        &GrepOpts {
            globs: vec!["*.yml".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        g_lit.out.contains(".github/workflows/ci.yml"),
        "got:\n{}",
        g_lit.out
    );
    assert!(g_lit.out.contains(".gitlab-ci.yml"), "got:\n{}", g_lit.out);

    let g_rx = cmd_grep_in_repo(
        &repo,
        &repo,
        "(run|script):\\s+pytest",
        &[PathBuf::from(".")],
        &GrepOpts {
            regex: true,
            globs: vec!["*.yml".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        g_rx.hits, 2,
        "regex must scan allowlisted yml files:\n{}",
        g_rx.out
    );

    // 3. --hidden includes non-ignored nested hidden dirs while STILL excluding .git, .gitignore, and secrets
    let g_hid = cmd_grep_in_repo(
        &repo,
        &repo,
        "marker_token",
        &[PathBuf::from(".")],
        &GrepOpts {
            hidden: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        g_hid.out.contains(".hidden_nested/sub/cfg.yml"),
        "missing hidden nested:\n{}",
        g_hid.out
    );
    assert!(
        !g_hid.out.contains(".hidden_ignored"),
        "gitignore must still apply under --hidden:\n{}",
        g_hid.out
    );
    assert!(
        !g_hid.out.contains(".git/config") && !g_hid.out.contains("GIT_SECRET"),
        "leaked .git:\n{}",
        g_hid.out
    );
    assert!(
        !g_hid.out.contains("REAL_SECRET_MARKER") && !g_hid.out.contains("PROD_SECRET"),
        "leaked .env secrets:\n{}",
        g_hid.out
    );
    assert!(
        !g_hid.out.contains("tls.key"),
        "leaked .key secret:\n{}",
        g_hid.out
    );

    // 4. Explicit target targeting .git or .git/config is rejected
    let err_git = cmd_grep_in_repo(
        &repo,
        &repo,
        "marker_token",
        &[PathBuf::from(".git/config")],
        &GrepOpts {
            hidden: true,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err_git.contains(".git"), "got: {err_git}");
    let err_git_f =
        cmd_find_in_repo_opts(&repo, &repo, "config", &[PathBuf::from(".git")], true).unwrap_err();
    assert!(err_git_f.contains(".git"), "got: {err_git_f}");

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn r09_regex_grouping_nested_anchors_classes_limits_and_redos() {
    // 1. Grouping + alternation + exact column
    let rx = SimpleRegex::compile("(BMP280|HAL)_Init", true).unwrap();
    assert!(rx.is_match("void BMP280_Init(void);"));
    assert!(rx.is_match("HAL_Init();"));
    assert!(!rx.is_match("I2C_Init();"));
    assert!(!rx.is_match("hal_init();"));
    assert_eq!(rx.find_first_col("  HAL_Init();"), Some(3));

    // 2. Non-capturing group, nested groups, quantifiers on groups, empty alt, escapes, anchors, classes
    let rx_nested = SimpleRegex::compile("^(?:(pre_|post_)?(alpha|beta))+_[\\d]+$", false).unwrap();
    assert!(rx_nested.is_match("pre_alpha_42"));
    assert!(rx_nested.is_match("POST_BETAalpha_7"));
    assert!(!rx_nested.is_match("gamma_42"));
    assert!(!rx_nested.is_match("x pre_alpha_42"));

    let rx_empty_alt = SimpleRegex::compile("(a|)b", true).unwrap();
    assert!(
        rx_empty_alt.is_match("ab") && rx_empty_alt.is_match("b") && !rx_empty_alt.is_match("a")
    );

    let rx_esc = SimpleRegex::compile("fn\\s+\\w+\\((a|b)\\)", true).unwrap();
    assert!(rx_esc.is_match("fn run(a)"));
    assert!(!rx_esc.is_match("fn run(c)"));

    let rx_neg = SimpleRegex::compile("^[^0-9]+\\D$", true).unwrap();
    assert!(rx_neg.is_match("abc"));
    assert!(!rx_neg.is_match("abc9"));

    // 3. Invalid syntax and unsupported features return explicit errors
    for bad in [
        "",
        "(unclosed",
        "extra)",
        "[unclosed",
        "[z-a]",
        "(?=lookahead)",
        "(?<=lookbehind)",
        "(foo)\\1",
        "*leading",
        "a**",
        "^*foo",
        "foo\\",
    ] {
        assert!(
            SimpleRegex::compile(bad, true).is_err(),
            "expected compile error for invalid regex '{bad}'"
        );
    }

    // 4. Hard limits: length, nesting depth, and NFA state cap
    let too_long = "a".repeat(MAX_REGEX_PATTERN_LEN + 1);
    assert!(SimpleRegex::compile(&too_long, true)
        .unwrap_err()
        .contains("length limit"));

    let too_deep = format!(
        "{}a{}",
        "(".repeat(MAX_REGEX_GROUP_DEPTH + 1),
        ")".repeat(MAX_REGEX_GROUP_DEPTH + 1)
    );
    assert!(SimpleRegex::compile(&too_deep, true)
        .unwrap_err()
        .contains("nesting"));

    let too_many_states = "a*".repeat(256);
    assert!(SimpleRegex::compile(&too_many_states, true)
        .unwrap_err()
        .contains("state limit"));

    // 5. ReDoS immunity: catastrophic-backtracking pattern runs in linear time via Thompson-NFA
    let evil = SimpleRegex::compile("(a+)+b", true).unwrap();
    let hay = "a".repeat(5_000);
    let t0 = std::time::Instant::now();
    assert!(!evil.is_match(&hay));
    assert!(
        t0.elapsed().as_millis() < 200,
        "Thompson-NFA took too long: {:?}",
        t0.elapsed()
    );
}

#[test]
fn regex_braced_quantifiers_and_find_all_glob() {
    let rx_range = SimpleRegex::compile(r"\d{2,4}", true).unwrap();
    assert!(!rx_range.is_match("x5y"));
    assert!(rx_range.is_match("x12y"));
    assert!(rx_range.is_match("2026"));

    let rx_exact = SimpleRegex::compile("^[0-9]{3}$", true).unwrap();
    assert!(!rx_exact.is_match("12"));
    assert!(rx_exact.is_match("123"));
    assert!(!rx_exact.is_match("1234"));

    let rx_min = SimpleRegex::compile("^(ab){2,}$", true).unwrap();
    assert!(!rx_min.is_match("ab"));
    assert!(rx_min.is_match("abab"));
    assert!(rx_min.is_match("ababab"));

    // Non-quantifier brace stays literal so code patterns still work
    let rx_lit = SimpleRegex::compile(r"fn main\(\) \{", true).unwrap();
    assert!(rx_lit.is_match("fn main() {"));
    let rx_lit2 = SimpleRegex::compile("struct Foo {", true).unwrap();
    assert!(rx_lit2.is_match("struct Foo {"));

    // Invalid bounds fail explicitly
    assert!(SimpleRegex::compile(r"\d{4,2}", true).is_err());
    assert!(SimpleRegex::compile(r"a{100}", true).is_err());
    assert!(SimpleRegex::compile(r"^{2}", true).is_err());

    // Word boundary assertions \b and \B
    let rx_wb = SimpleRegex::compile(r"\bdef\s+\w+\(", true).unwrap();
    assert!(!rx_wb.is_match("bdef foo("));
    assert!(rx_wb.is_match("def bar("));
    assert!(rx_wb.is_match("    def _helper(x):"));
    assert_eq!(rx_wb.find_first_col("  def bar("), Some(3));

    let rx_nwb = SimpleRegex::compile(r"\Bdef", true).unwrap();
    assert!(rx_nwb.is_match("bdef foo"));
    assert!(!rx_nwb.is_match("def bar"));
    assert!(SimpleRegex::compile(r"\b*", true).is_err());

    // FindOpts: --all disables 50-file cap and --glob excludes paths
    let repo = std::env::temp_dir().join(format!("zincos_find_all_glob_{}", std::process::id()));
    let _ = fs::remove_dir_all(&repo);
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join("src")).unwrap();
    fs::create_dir_all(repo.join("vendor")).unwrap();
    for i in 0..55 {
        fs::write(repo.join(format!("src/f{i:02}.rs")), "fn f() {}\n").unwrap();
    }
    fs::write(repo.join("vendor/skip.rs"), "fn s() {}\n").unwrap();

    let capped = cmd_find_in_repo_with_opts(
        &repo,
        &repo,
        ".rs",
        &[PathBuf::from(".")],
        &FindOpts::default(),
    )
    .unwrap();
    assert!(
        capped.out.contains("+6f (-a for all)"),
        "got:\n{}",
        capped.out
    );

    let all_no_vendor = cmd_find_in_repo_with_opts(
        &repo,
        &repo,
        ".rs",
        &[PathBuf::from(".")],
        &FindOpts {
            hidden: false,
            all: true,
            globs: vec!["!vendor/*".to_string()],
        },
    )
    .unwrap();
    assert_eq!(all_no_vendor.hits, 55);
    assert!(!all_no_vendor.out.contains("+"));
    assert!(!all_no_vendor.out.contains("vendor/skip.rs"));
    assert!(all_no_vendor.out.contains("src/f54.rs"));
    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn b05_context_marks_adjacent_matches_with_colon_in_literal_and_regex_and_m01_find_glob_only() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let repo = std::env::temp_dir().join(format!("zincos_b05_m01_{}_{nanos}", std::process::id()));
    let _ = fs::remove_dir_all(&repo);
    fs::create_dir_all(repo.join("app/ui")).unwrap();
    fs::create_dir_all(repo.join("db")).unwrap();
    fs::write(
        repo.join("app/ui/app.slint"),
        "// header\nexport struct FirstRow { x: int }\nexport struct HistoryRow { y: int }\n// trailer\n",
    )
    .unwrap();
    fs::write(
        repo.join("db/001_init.sql"),
        "CREATE TABLE users (id INT);\n",
    )
    .unwrap();

    // B-05: adjacent matches L2 and L3 with -C 1 MUST BOTH render with `:` (never `-`) in regex AND literal modes.
    let rx_out = cmd_grep_opts(
        r"export (struct|component) \w+",
        &repo.join("app/ui/app.slint"),
        &GrepOpts {
            regex: true,
            context: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        rx_out.out.contains("1-// header")
            && rx_out.out.contains("2:export struct FirstRow")
            && rx_out.out.contains("3:export struct HistoryRow")
            && rx_out.out.contains("4-// trailer"),
        "regex -C 1 downgraded adjacent match:\n{}",
        rx_out.out
    );

    let lit_out = cmd_grep_opts(
        "export struct",
        &repo.join("app/ui/app.slint"),
        &GrepOpts {
            context: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        lit_out.out.contains("1-// header")
            && lit_out.out.contains("2:export struct FirstRow")
            && lit_out.out.contains("3:export struct HistoryRow")
            && lit_out.out.contains("4-// trailer"),
        "literal -C 1 downgraded adjacent match:\n{}",
        lit_out.out
    );

    // M-01: find with empty pattern + --glob "*.sql" succeeds and matches only .sql files.
    let glob_only = cmd_find_in_repo_with_opts(
        &repo,
        &repo,
        "",
        &[PathBuf::from(".")],
        &FindOpts {
            globs: vec!["*.sql".to_string()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(glob_only.hits, 1);
    assert!(glob_only.out.contains("db/001_init.sql"));
    assert!(!glob_only.out.contains("app.slint"));

    // Empty pattern without globs still fails.
    assert!(cmd_find_in_repo_with_opts(
        &repo,
        &repo,
        "",
        &[PathBuf::from(".")],
        &FindOpts::default()
    )
    .is_err());

    // Positional glob patterns (* and ?) work directly in find alongside alternation and substrings.
    let pos_glob = cmd_find_in_repo_with_opts(
        &repo,
        &repo,
        "*.sql",
        &[PathBuf::from(".")],
        &FindOpts::default(),
    )
    .unwrap();
    assert_eq!(pos_glob.hits, 1);
    assert!(pos_glob.out.contains("db/001_init.sql"));
    assert!(!pos_glob.out.contains("app.slint"));

    let pos_alt_glob = cmd_find_in_repo_with_opts(
        &repo,
        &repo,
        "*.sql|*.slint",
        &[PathBuf::from(".")],
        &FindOpts::default(),
    )
    .unwrap();
    assert_eq!(pos_alt_glob.hits, 2);
    assert!(pos_alt_glob.out.contains("db/001_init.sql"));
    assert!(pos_alt_glob.out.contains("app.slint"));

    let pos_dir_glob = cmd_find_in_repo_with_opts(
        &repo,
        &repo,
        "db/*.sql",
        &[PathBuf::from(".")],
        &FindOpts::default(),
    )
    .unwrap();
    assert_eq!(pos_dir_glob.hits, 1);
    assert!(pos_dir_glob.out.contains("db/001_init.sql"));

    // Literal 0-hit grep hints `-E` when pattern looks like regex, stays quiet on plain literals.
    let regex_forgot = cmd_grep_in_repo(
        &repo,
        &repo,
        r"FirstRow\s*\{",
        &[PathBuf::from(".")],
        &GrepOpts::default(),
    )
    .unwrap();
    assert_eq!(regex_forgot.hits, 0);
    assert!(
        regex_forgot
            .out
            .contains("pattern looks like regex; try -E"),
        "expected -E hint:\n{}",
        regex_forgot.out
    );

    let plain_miss = cmd_grep_in_repo(
        &repo,
        &repo,
        "DEFINITELY_NOT_HERE",
        &[PathBuf::from(".")],
        &GrepOpts::default(),
    )
    .unwrap();
    assert_eq!(plain_miss.hits, 0);
    assert!(!plain_miss.out.contains("try -E"));

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn r_regex_unsupported_escapes_fail_loudly_instead_of_matching_nothing() {
    // `\p{L}`, `\x41`, `\A`, `\z` used to compile as bare literals, which guarantees 0 hits.
    for bad in [r"\p{L}", r"\P{L}", r"\x41", r"\A", r"\z", r"\cA", r"\Z"] {
        let err = match SimpleRegex::compile(bad, true) {
            Ok(_) => panic!("expected compile error for '{bad}'"),
            Err(e) => e,
        };
        assert!(
            err.contains("unsupported regex escape"),
            "unexpected error for '{bad}': {err}"
        );
    }
    // A negated shorthand cannot be expressed as a range set inside a class.
    for bad in [r"[\D]", r"[\W]", r"[\S]"] {
        let err = SimpleRegex::compile(bad, true).unwrap_err();
        assert!(
            err.contains("negated escape") && err.contains("character class"),
            "unexpected error for '{bad}': {err}"
        );
    }
    // Escaped metacharacters still mean the literal character.
    let rx = SimpleRegex::compile(r"foo\.bar", true).unwrap();
    assert!(rx.is_match("foo.bar"));
    assert!(!rx.is_match("fooXbar"));
    assert!(SimpleRegex::compile(r"[\]]", true).unwrap().is_match("]"));
}

#[test]
fn r_literal_zero_hit_hint_covers_bare_metacharacters_and_unknown_escapes() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let repo = std::env::temp_dir().join(format!("zincos_hint_{}_{nanos}", std::process::id()));
    let _ = fs::remove_dir_all(&repo);
    fs::create_dir_all(&repo).unwrap();
    fs::write(repo.join("mod.rs"), "pub fn alpha() -> u32 { 1 }\n").unwrap();

    for pat in [
        "a+",
        "[A-Z]+",
        "a{2,3}",
        "(alpha|beta)",
        r"\p{L}",
        "(?i)alpha",
    ] {
        let out = cmd_grep_in_repo(
            &repo,
            &repo,
            pat,
            &[PathBuf::from(".")],
            &GrepOpts::default(),
        )
        .unwrap();
        assert_eq!(out.hits, 0, "pattern '{pat}' unexpectedly matched");
        assert!(
            out.out.contains("pattern looks like regex; try -E"),
            "missing -E hint for '{pat}':\n{}",
            out.out
        );
    }

    // A plain literal miss must stay quiet.
    let plain = cmd_grep_in_repo(
        &repo,
        &repo,
        "NOT_A_SYMBOL",
        &[PathBuf::from(".")],
        &GrepOpts::default(),
    )
    .unwrap();
    assert_eq!(plain.hits, 0);
    assert!(!plain.out.contains("try -E"), "{}", plain.out);

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn r_footer_reports_files_skipped_by_extension_in_literal_regex_and_find() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let repo = std::env::temp_dir().join(format!("zincos_skip_{}_{nanos}", std::process::id()));
    let _ = fs::remove_dir_all(&repo);
    fs::create_dir_all(&repo).unwrap();
    fs::write(repo.join("keep.py"), "NEEDLE\n").unwrap();
    fs::write(repo.join("skip.log"), "NEEDLE\n").unwrap();

    let lit = cmd_grep_in_repo(
        &repo,
        &repo,
        "NEEDLE",
        &[PathBuf::from(".")],
        &GrepOpts::default(),
    )
    .unwrap();
    assert_eq!(lit.hits, 1, "{}", lit.out);
    assert!(
        lit.out.contains("1 file skipped (unsupported extension)"),
        "literal footer lost the skip note:\n{}",
        lit.out
    );

    let rx = cmd_grep_in_repo(
        &repo,
        &repo,
        "NEEDLE",
        &[PathBuf::from(".")],
        &GrepOpts {
            regex: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rx.hits, 1, "{}", rx.out);
    assert!(
        rx.out.contains("1 file skipped (unsupported extension)"),
        "regex footer lost the skip note:\n{}",
        rx.out
    );

    let found = cmd_find_in_repo_with_opts(
        &repo,
        &repo,
        "skip",
        &[PathBuf::from(".")],
        &FindOpts::default(),
    )
    .unwrap();
    assert_eq!(found.hits, 0, "{}", found.out);
    assert!(
        found.out.contains("1 file skipped (unsupported extension)"),
        "find footer lost the skip note:\n{}",
        found.out
    );

    let _ = fs::remove_dir_all(&repo);
}
