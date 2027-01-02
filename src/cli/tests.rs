use super::dsl;
use super::graph::{from_b36, to_b36, Graph, Kind, Op};
use super::scan;
use super::tools;
use std::fs;
use std::path::Path;

#[test]
fn b36_roundtrip() {
    for n in [0u32, 1, 9, 10, 35, 36, 1295, 99999] {
        assert_eq!(from_b36(&to_b36(n)), Some(n));
    }
}

#[test]
fn dsl_path_compression_and_ops() {
    let mut g = Graph::default();
    let a = g.add_node(
        Kind::File,
        "main".into(),
        "src/very/long/dir/main.rs".into(),
        1,
    );
    let b = g.add_node(
        Kind::Fn,
        "parseCfg".into(),
        "src/very/long/dir/main.rs".into(),
        10,
    );
    let c = g.add_node(
        Kind::Class,
        "Store".into(),
        "src/very/long/dir/db.rs".into(),
        5,
    );
    g.add_edge(a, Op::Import, b);
    g.add_edge(b, Op::Call, c);

    let search = dsl::eval(&g, "?parse").unwrap();
    assert!(search.contains("1:f:parseCfg@src/very/long/dir/main.rs#10"));

    let out_bfs = dsl::eval(&g, ">0:2").unwrap();
    assert!(out_bfs.contains("p0=src/very/long/dir/"));
    assert!(out_bfs.contains("@=#10"));
    assert!(out_bfs.contains("0:i1 1:>2"));

    let in_bfs = dsl::eval(&g, "<2:2").unwrap();
    assert!(in_bfs.contains("1:>2") && in_bfs.contains("0:i1"));

    let path = dsl::eval(&g, "0~2").unwrap();
    assert!(path.contains("0:i1 1:>2"));

    let hubs = dsl::eval(&g, "#2").unwrap();
    assert!(hubs.contains("parseCfg") && hubs.contains("D2"));

    let classes = dsl::eval(&g, "@C").unwrap();
    assert!(classes.contains("2:C:Store"));
}

#[test]
fn map_extract_grep_work() {
    let tmp = std::env::temp_dir().join("zincos_v2_test");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    let py = tmp.join("src/auth.py");
    fs::write(
        &py,
        "class AuthMgr:\n    pass\n\ndef verify_token(x):\n    # verbose comment\n\n    if x:\n        return True\n    return False\n",
    )
    .unwrap();

    let m = tools::cmd_map(&py, 20, None).unwrap();
    assert!(
        m.contains("L1-2:C:AuthMgr") && m.contains("L4-9:f:verify_token"),
        "ranges must be the symbol's own lines, not the next one's: {m}"
    );

    let ex = tools::cmd_extract(
        &format!("{}:verify_token", py.display()),
        Path::new("nope"),
        false,
        None,
        None,
    )
    .unwrap();
    assert!(
        ex.contains("def verify_token")
            && ex.contains("return False")
            && ex.contains("# verbose comment")
    );

    let ex_lean = tools::cmd_extract(
        &format!("{}:verify_token", py.display()),
        Path::new("nope"),
        true,
        None,
        None,
    )
    .unwrap();
    assert!(
        ex_lean.contains("def verify_token")
            && !ex_lean.contains("# verbose comment")
            && ex_lean.len() < ex.len()
    );

    let ex_slice = tools::cmd_extract(
        &format!("{}:verify_token", py.display()),
        Path::new("nope"),
        false,
        Some("x"),
        None,
    )
    .unwrap();
    assert!(ex_slice.contains("def verify_token") && ex_slice.contains("if x:"));

    let ex_hint = tools::cmd_extract(
        &format!("{}:verify_token", py.display()),
        Path::new("nope"),
        false,
        None,
        Some("return"),
    )
    .unwrap();
    // A six-line function is not worth pruning: the gap markers cost nearly what the body
    // does, and the body is the answer.
    assert!(
        ex_hint.contains("return True") && ex_hint.contains("return False"),
        "{ex_hint}"
    );

    let sig = tools::cmd_sig(&py).unwrap();
    assert!(sig.contains("def verify_token(x):") && !sig.contains("return False"));

    // BM25 camelCase/snake_case + PPR + k-core + loc
    let g = scan::scan_dir(&tmp);
    let q_bm = dsl::eval(&g, "?auth token").unwrap();
    assert!(q_bm.contains("verify_token") || q_bm.contains("AuthMgr"));
    let q_ppr = dsl::eval(&g, "*verify token:3").unwrap();
    assert!(q_ppr.contains("verify_token"));
    let q_kc = dsl::eval(&g, "^5").unwrap();
    assert!(q_kc.contains(":k"));
    let idx_loc = tmp.join("loc.idx");
    g.save(&idx_loc).unwrap();
    let loc_out = tools::cmd_loc(
        "verify token",
        &idx_loc,
        5,
        false,
        &tools::LocOpts::default(),
    )
    .unwrap();
    assert!(loc_out.contains("src/auth.py ->") && loc_out.contains("verify_token"));
    let loc_coarse = tools::cmd_loc(
        "verify token",
        &idx_loc,
        5,
        true,
        &tools::LocOpts::default(),
    )
    .unwrap();
    assert!(loc_coarse.contains("src/auth.py") && !loc_coarse.contains("->"));

    let gp = tools::cmd_grep("verify_token", &tmp).unwrap();
    assert!(
        gp.out.contains("src/auth.py") && gp.out.contains("4:def verify_token") && gp.hits >= 1
    );

    let g = scan::scan_dir(&tmp);
    let idx = tmp.join("idx");
    g.save(&idx).unwrap();
    let loaded = Graph::load(&idx).unwrap();
    assert_eq!(loaded.nodes.len(), g.nodes.len());
    assert_eq!(loaded.edges.len(), g.edges.len());
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn z2_lossless_b36_ops() {
    let mut g = Graph::default();
    for i in 0..40u32 {
        g.add_node(Kind::File, format!("f{i}"), format!("src/f{i}.py"), 1);
    }
    // IDs 13=d, 14=e, 18=i, 33=x collide with op chars in the old Z1 format!
    g.add_edge(13, Op::Import, 14);
    g.add_edge(14, Op::Call, 18);
    g.add_edge(18, Op::Extend, 33);
    g.add_edge(33, Op::Define, 13);
    let idx = std::env::temp_dir().join("zincos_z2_lossless.idx");
    g.save(&idx).unwrap();
    let loaded = Graph::load(&idx).unwrap();
    assert_eq!(loaded.edges.len(), g.edges.len());
    assert_eq!(loaded.edges, g.edges);
    let _ = fs::remove_file(&idx);
}

#[test]
fn loc_dqp_head_probe_consensus() {
    // Full-text goal: head carries the sharp lexical signal ("auth login"),
    // tail carries extra prose; the head-probe consensus must keep the
    // head-match file on top (full-text dilution alone would blur it).
    let tmp = std::env::temp_dir().join("zincos_dqp_test");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::create_dir_all(tmp.join("other")).unwrap();
    fs::write(
        tmp.join("src/auth.py"),
        "class AuthMgr:\n    def login(user, pw):\n        return True\n",
    )
    .unwrap();
    fs::write(
        tmp.join("other/misc.py"),
        "def misc(a, b):\n    return a + b\n",
    )
    .unwrap();

    let g = scan::scan_dir_with_inv(&tmp, Some(&tmp.join("dqp.idx.inv")));
    let idx = tmp.join("dqp.idx");
    g.save(&idx).unwrap();

    let head = "auth login password session cookie middleware issue description ".repeat(12);
    let goal = format!("{head}plus long tail prose with unrelated words about deployment and performance and many more words here to fill space beyond the head region of the issue text");
    assert!(goal.len() > 600);

    // head_probe: first 24 word tokens, >=3 chars, capped at head-600.
    let probe = tools::head_probe(&goal);
    let probe_toks: Vec<&str> = probe.split(' ').collect();
    assert_eq!(probe_toks.len(), 24);
    assert!(probe_toks[0] == "auth");

    let out = tools::cmd_loc(&goal, &idx, 5, true, &tools::LocOpts::default()).unwrap();
    let lines: Vec<&str> = out
        .lines()
        .filter(|l| !l.is_empty() && *l != "0hit")
        .collect();
    assert!(
        lines.first().is_some_and(|l| l.contains("src/auth.py")),
        "head-probe failed to keep sharp top-1: {out}"
    );

    // Short-goal behavior unchanged: "auth login" finds auth.py first.
    let out_short =
        tools::cmd_loc("auth login", &idx, 5, true, &tools::LocOpts::default()).unwrap();
    assert!(
        out_short.lines().take(3).any(|l| l.contains("src/auth.py")),
        "short-goal regression: {out_short}"
    );

    // Cascade mechanism (dedicated fixture: 1 sharp match + 7 generic files).
    let tmp2 = std::env::temp_dir().join("zincos_casc_test");
    let _ = fs::remove_dir_all(&tmp2);
    fs::create_dir_all(tmp2.join("src")).unwrap();
    fs::write(
        tmp2.join("src/auth.py"),
        "class AuthMgr:\n    def login(user, pw):\n        return True\n",
    )
    .unwrap();
    for i in 0..7 {
        fs::write(
            tmp2.join(format!("gen{i}.py")),
            format!("def generic_fn_{i}(a, b):\n    return a + b\n"),
        )
        .unwrap();
    }
    let g2 = scan::scan_dir_with_inv(&tmp2, Some(&tmp2.join("casc.idx.inv")));
    let idx2 = tmp2.join("casc.idx");
    g2.save(&idx2).unwrap();

    // Read the intrinsic confidence of a vague query, then verify the
    // --cascade K2 decision is exactly what the confidence dictates.
    let opts_conf = tools::LocOpts {
        conf: true,
        ..Default::default()
    };
    let out_conf =
        tools::cmd_loc("generic function returns sum", &idx2, 3, true, &opts_conf).unwrap();
    let conf_line = out_conf.lines().next().unwrap();
    assert!(
        conf_line.starts_with("zconf="),
        "missing zconf header: {out_conf}"
    );
    let top: f32 = conf_line["zconf=".len()..]
        .split(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let opts_casc = tools::LocOpts {
        cascade: Some(50),
        ..Default::default()
    };
    let out_casc =
        tools::cmd_loc("generic function returns sum", &idx2, 3, true, &opts_casc).unwrap();
    let got = out_casc
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with("zconf="))
        .count();
    if top < 0.97 {
        assert!(
            got > 3,
            "cascade should expand past limit (top={top}): {out_casc}"
        );
    } else {
        assert!(
            got <= 3,
            "cascade must respect limit when confident (top={top}): {out_casc}"
        );
    }

    // Without --cascade the behavior is unchanged: never more than `limit`.
    let out_plain = tools::cmd_loc(
        "generic function returns sum",
        &idx2,
        3,
        true,
        &tools::LocOpts::default(),
    )
    .unwrap();
    assert!(
        out_plain
            .lines()
            .filter(|l| !l.is_empty() && !l.starts_with("zconf="))
            .count()
            <= 3
    );
    let _ = fs::remove_dir_all(&tmp2);
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn grep_cli_ux_contract() {
    let tmp = std::env::temp_dir().join("zincos_g_ux_test");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(tmp.join("src")).unwrap();
    fs::create_dir_all(tmp.join("target")).unwrap();
    fs::create_dir_all(tmp.join("gen")).unwrap();
    let long = format!("fn alpha() {{ let x = \"{}\"; }}\n", "z".repeat(140));
    fs::write(tmp.join("src/a.rs"), format!("{long}fn beta() {{}}\n")).unwrap();
    fs::write(tmp.join("target/t.rs"), "fn alpha() {}\n").unwrap();
    fs::write(tmp.join("gen/g.rs"), "fn alpha() {}\n").unwrap();
    fs::write(tmp.join(".gitignore"), "/gen\n").unwrap();

    // hit: footer present, snippet cut marked, target/ and .gitignore'd gen/ excluded
    let r = tools::cmd_grep("alpha", &tmp).unwrap();
    assert_eq!(r.hits, 1);
    assert!(r.out.contains("src/a.rs") && !r.out.contains("target/") && !r.out.contains("gen/"));
    assert!(
        r.out.contains('…')
            && r.out.contains("-- 1 hits in 1 / 1 files")
            && r.out.contains("cut at 120")
    );

    // alternation `alpha|beta` now matches both lines
    let r = tools::cmd_grep("alpha|beta", &tmp).unwrap();
    assert_eq!(r.hits, 2);
    assert!(r.out.contains("-- 2 hits in 1 / 1 files"));

    // true miss: rc=1 path (hits==0) with explicit footer
    let r = tools::cmd_grep("no_such_symbol_xyz", &tmp).unwrap();
    assert_eq!(r.hits, 0);
    assert!(r.out.contains("-- 0 hits / 1 files"));

    // -l, -c, -w, -C 1, --glob
    let r_l = tools::cmd_grep_opts(
        "alpha",
        &tmp,
        &tools::GrepOpts {
            files_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r_l.out.starts_with("src/a.rs\n-- 1 hits"));
    let r_c = tools::cmd_grep_opts(
        "alpha|beta",
        &tmp,
        &tools::GrepOpts {
            count_only: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r_c.out.contains("src/a.rs: 2"));
    let r_w = tools::cmd_grep_opts(
        "bet",
        &tmp,
        &tools::GrepOpts {
            word: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r_w.hits, 0);
    let r_ctx = tools::cmd_grep_opts(
        "beta",
        &tmp,
        &tools::GrepOpts {
            context: 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(r_ctx.out.contains("1-") && r_ctx.out.contains("2:"));

    // single file as 2nd arg (extension-agnostic: explicit file is always read)
    let r = tools::cmd_grep("beta", &tmp.join("src/a.rs")).unwrap();
    assert_eq!(r.hits, 1);
    assert!(r.out.starts_with("a.rs\n") && r.out.contains("-- 1 hits in 1 / 1 files"));

    // missing path -> error (rc=2 in main)
    assert!(tools::cmd_grep("x", Path::new("/nao/existe"))
        .unwrap_err()
        .contains("path not found"));

    // per-file hit cap is signalled, and --glob excludes it
    let many: String = (0..9).map(|i| format!("needle {i}\n")).collect();
    fs::write(tmp.join("src/m.rs"), many).unwrap();
    let r = tools::cmd_grep("needle", &tmp).unwrap();
    assert!(r.out.contains("+3h") && r.out.contains("capped at 6"));
    // -a/--all or single-file target lifts the per-file hit cap
    let r_all = tools::cmd_grep_opts(
        "needle",
        &tmp,
        &tools::GrepOpts {
            all_hits: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!r_all.out.contains("+3h") && r_all.out.contains("9:needle 8"));
    let r_single_many = tools::cmd_grep("needle", &tmp.join("src/m.rs")).unwrap();
    assert!(!r_single_many.out.contains("+3h") && r_single_many.out.contains("9:needle 8"));
    let r_g = tools::cmd_grep_opts(
        "needle",
        &tmp,
        &tools::GrepOpts {
            globs: vec!["!*m.rs".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(r_g.hits, 0);

    // argv: unknown flag / extra args rejected, `--` allows dash-patterns, flags parsed
    let v = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert!(super::parse_grep_args(&v(&["foo", "-i", "idx"])).is_err());
    assert!(super::parse_grep_args(&v(&["-l", "-c", "foo"])).is_err());
    assert_eq!(
        super::parse_grep_args(&v(&["a", "b", "c"])).unwrap().1,
        vec![std::path::PathBuf::from("b"), std::path::PathBuf::from("c")]
    );
    assert!(super::parse_grep_args(&v(&[])).is_err());
    let (p, _, o) =
        super::parse_grep_args(&v(&["-w", "-l", "-C", "2", "--glob", "!*test*", "foo"])).unwrap();
    assert_eq!(p, "foo");
    assert!(o.word && o.files_only && o.context == 2 && o.globs == vec!["!*test*"]);
    assert_eq!(
        super::parse_grep_args(&v(&["--", "-x", "d"])).unwrap().0,
        "-x"
    );
    // rg/grep compatibility no-ops (-n, -rn, --line-number) work without error
    let (pn, dn, _) = super::parse_grep_args(&v(&["-n", "needle", "src"])).unwrap();
    assert_eq!(pn.as_str(), "needle");
    assert_eq!(dn, vec![std::path::PathBuf::from("src")]);
    assert!(
        super::parse_grep_args(&v(&["-E", "def .*\\("]))
            .unwrap()
            .2
            .regex
    );
    assert!(
        super::parse_grep_args(&v(&["--no-trunc", "needle"]))
            .unwrap()
            .2
            .no_trunc
    );
    assert_eq!(
        super::parse_grep_args(&v(&["-rn", "--line-number", "needle"]))
            .unwrap()
            .0,
        "needle"
    );
    assert!(
        super::parse_grep_args(&v(&["-a", "needle"]))
            .unwrap()
            .2
            .all_hits
    );
    assert!(
        super::parse_grep_args(&v(&["--all", "needle"]))
            .unwrap()
            .2
            .all_hits
    );
    // multi-spec zincos x accepts multiple targets + flags in any order, plus explicit --file/--sym
    let (xs, _, xl, xd, _, xsl, xh) = super::parse_extract_args(&v(&[
        "--lean", "a.py:1-5", "b.py:foo", "--deps", "--slice", "x", "--hint", "auth",
    ]))
    .unwrap();
    assert_eq!(xs, vec!["a.py:1-5", "b.py:foo"]);
    assert!(xl && xd && xsl.as_deref() == Some("x") && xh.as_deref() == Some("auth"));
    let (xf, _, _, _, _, _, _) =
        super::parse_extract_args(&v(&["--file", "ns:v1/mod:part.rs", "--sym", "Boxed::run"]))
            .unwrap();
    assert_eq!(xf, vec!["ns\\:v1/mod\\:part.rs:Boxed::run"]);
    assert!(super::parse_extract_args(&v(&["--file", "a.rs"])).is_err());
    assert!(super::parse_extract_args(&v(&["--lean"])).is_err());

    // default_build_idx uses .git/zincos/idx inside git repos and .zincos/idx otherwise
    assert_eq!(super::default_build_idx(&tmp), tmp.join(".zincos/idx"));
    fs::create_dir_all(tmp.join(".git")).unwrap();
    assert_eq!(super::default_build_idx(&tmp), tmp.join(".git/zincos/idx"));
    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn json_and_eval_helpers_work() {
    assert_eq!(super::json_esc("a\"b\\c\n"), "a\\\"b\\\\c\\n");
    let line = r#"{"q":"find \"auth\"","gold":["src/a.rs","src/b.rs"]}"#;
    assert_eq!(
        super::extract_json_str(line, "q").as_deref(),
        Some("find \"auth\"")
    );
    assert_eq!(
        super::extract_json_arr(line, "gold"),
        vec!["src/a.rs", "src/b.rs"]
    );
    let snip = super::cmd_init("claude", true).unwrap();
    assert!(snip.contains("<!-- zincos -->") && snip.contains("zincos loc"));
    assert!(super::cmd_init("unknown", true).is_err());
    // Every agent reads a different file, and the pointer must reach the one it reads.
    assert_eq!(crate::eval::init_file_for("claude").unwrap(), "CLAUDE.md");
    assert_eq!(crate::eval::init_file_for("vibe").unwrap(), "AGENTS.md");
    assert_eq!(crate::eval::init_file_for("codex").unwrap(), "AGENTS.md");
    assert_eq!(
        crate::eval::init_file_for("copilot").unwrap(),
        ".github/copilot-instructions.md"
    );
    assert!(crate::eval::init_file_for("").is_err());
}

#[test]
fn cf_and_temporal_cli_helpers_work() {
    let v = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(super::parse_positional_arg(&v(&[]), &["-d", "-i"]), None);
    assert_eq!(
        super::parse_positional_arg(&v(&["-d", "3"]), &["-d", "-i"]),
        None
    );
    assert_eq!(
        super::parse_positional_arg(&v(&["-i"]), &["-d", "-i"]),
        None
    );
    assert_eq!(
        super::parse_positional_arg(&v(&["src/a.rs", "-d", "3", "-i", "x.idx"]), &["-d", "-i"]),
        Some("src/a.rs")
    );
    assert_eq!(
        super::parse_positional_arg(&v(&["-n", "5", "src/b.rs"]), &["-n", "-i"]),
        Some("src/b.rs")
    );

    assert_eq!(
        super::infer_repo_root(Path::new(".git/zincos/idx")),
        Path::new(".")
    );
    assert_eq!(
        super::infer_repo_root(Path::new("/repo/.git/zincos/idx")),
        Path::new("/repo")
    );
    assert_eq!(
        super::infer_repo_root(Path::new(".zincos/idx")),
        Path::new(".")
    );
    assert_eq!(
        super::infer_repo_root(Path::new("/repo/.zincos/idx")),
        Path::new("/repo")
    );
    assert_eq!(
        super::infer_repo_root(Path::new("/tmp/custom.idx")),
        Path::new(".")
    );
}

#[test]
fn parse_build_args_supports_force_and_rejects_unknown_flags() {
    let v = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let (r, _, force) = super::parse_build_args(&v(&[".", "--force"])).unwrap();
    assert_eq!(r, std::path::PathBuf::from("."));
    assert!(force);
    let (r2, out2, force2) =
        super::parse_build_args(&v(&["-f", "sub", "-o", "/tmp/x.idx"])).unwrap();
    assert_eq!(r2, std::path::PathBuf::from("sub"));
    assert_eq!(out2, std::path::PathBuf::from("/tmp/x.idx"));
    assert!(force2);
    assert!(super::parse_build_args(&v(&["--bogus"])).is_err());
    assert!(super::parse_build_args(&v(&["-o"])).is_err());
}

#[test]
fn b06_subcommand_help_covers_all_cli_commands() {
    for cmd in [
        "b",
        "build",
        "q",
        "query",
        "m",
        "map",
        "x",
        "extract",
        "ctx",
        "sim",
        "trace",
        "log",
        "sig",
        "loc",
        "impact",
        "f",
        "find",
        "g",
        "grep",
        "d",
        "diff",
        "anchor",
        "mem",
        "check",
        "s",
        "stats",
        "init",
        "serve",
        "brief",
        "mcp",
        "eval",
        "cf",
        "temporal",
        "gain",
        "relations",
        "explain",
        "sem-impact",
    ] {
        let help = super::subcommand_help(cmd).unwrap_or_else(|| panic!("missing help for {cmd}"));
        assert!(
            help.starts_with("usage: zincos "),
            "bad help header for {cmd}: {help}"
        );
    }
    assert!(super::subcommand_help("nonexistent_cmd").is_none());
}

/// `--budget` is the name the MCP schemas publish and `-b` the CLI shorthand. The long
/// form used to be dropped on the floor, so a caller that asked for 200 tokens got the
/// default and no signal that its flag had been ignored.
#[test]
fn budget_answers_to_both_spellings() {
    let v = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(
        crate::cli::find_budget(&v(&["ctx", "-b", "200"])),
        Some(200)
    );
    assert_eq!(
        crate::cli::find_budget(&v(&["ctx", "--budget", "200"])),
        Some(200)
    );
    assert_eq!(crate::cli::find_budget(&v(&["ctx"])), None);
    // A non-numeric value is no value; the caller gets the default, not a silent 0.
    assert_eq!(crate::cli::find_budget(&v(&["ctx", "-b", "abc"])), None);
}

/// A flag that parses and does nothing is worse than one that fails: the answer that
/// comes back looks like compliance. `brief` and `ctx` ignored every unknown flag while
/// `loc` had always answered with its usage line.
#[test]
fn an_unknown_flag_is_refused_not_ignored() {
    let v = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let usage = "usage: test";
    assert!(crate::cli::reject_unknown_flags(
        &v(&["-n", "3", "query", "-b", "300"]),
        &["-n", "-b"],
        &[],
        usage
    )
    .is_ok());
    assert!(crate::cli::reject_unknown_flags(
        &v(&["--from-stdin", "-i", "idx"]),
        &["-i"],
        &["--from-stdin"],
        usage
    )
    .is_ok());
    let err = crate::cli::reject_unknown_flags(&v(&["query", "--nonsense"]), &[], &[], usage)
        .expect_err("an unknown flag must fail");
    assert!(err.contains("--nonsense") && err.contains(usage), "{err}");
    // A query that happens to start with a dash is still rejected rather than eaten, which
    // is the same choice the positional parser makes.
    assert!(crate::cli::reject_unknown_flags(&v(&["-x"]), &[], &[], usage).is_err());
}

/// An improved snippet has to reach the projects that already ran `init`; answering
/// `already initialized` for any file holding the marker froze the prompt in place.
#[test]
fn init_replaces_the_block_in_place_and_keeps_the_rest() {
    let existing = "project notes\n\n<!-- zincos -->\nold prompt\n<!-- /zincos -->\n\ntrailing\n";
    let merged =
        super::eval::merge_snippet(existing, "<!-- zincos -->\nnew prompt\n<!-- /zincos -->")
            .expect("a marked block must be replaced");
    assert!(
        merged.starts_with("project notes\n\n<!-- zincos -->\nnew prompt\n<!-- /zincos -->"),
        "got:\n{merged}"
    );
    assert!(merged.ends_with("trailing\n"), "got:\n{merged}");
    assert!(!merged.contains("old prompt"), "got:\n{merged}");
    assert_eq!(
        super::eval::merge_snippet("no markers at all\n", "body"),
        None,
        "an unmarked file is appended to, not rewritten"
    );
}
