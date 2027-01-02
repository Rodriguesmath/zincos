//! CLI contract tests for failure paths that used to report success.
//!
//! An agent that trusts exit codes must not read "0chg" / an empty profile as a
//! valid answer when the underlying query never ran or the path does not exist.

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_zincos")
}

fn build_index(root: &Path, scratch: &Path) -> PathBuf {
    let idx = scratch.join("idx");
    let out = Command::new(bin())
        .arg("b")
        .arg(root)
        .arg("-o")
        .arg(&idx)
        .current_dir(root)
        .output()
        .expect("spawn zincos b");
    assert!(
        out.status.success(),
        "index build failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    idx
}

fn run(root: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .args(args)
        .current_dir(root)
        .output()
        .expect("spawn zincos");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn unresolved_queries_exit_nonzero_instead_of_reporting_no_change() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_cli_contract_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = build_index(&root, &scratch);
    let idx_s = idx.to_string_lossy().to_string();

    // A pathspec git cannot resolve must surface git's failure, not `0chg`.
    let (code, stdout, stderr) = run(
        &root,
        &["impact", "zzz_no_such_rev_zzz", "-i", idx_s.as_str()],
    );
    assert_ne!(
        code, 0,
        "expected failure, got stdout={stdout} stderr={stderr}"
    );
    assert!(
        stderr.contains("git:"),
        "expected the git reason in stderr, got: {stderr}"
    );
    assert!(!stdout.contains("0chg"), "must not claim 0chg: {stdout}");

    // A temporal profile for a path that is neither on disk nor in `.hist` is empty
    // by accident, not by fact.
    let (code, stdout, stderr) = run(
        &root,
        &["temporal", "zzz_no_such_file.rs", "-i", idx_s.as_str()],
    );
    assert_ne!(
        code, 0,
        "expected failure, got stdout={stdout} stderr={stderr}"
    );
    assert!(
        stderr.contains("path not found"),
        "expected a path error, got: {stderr}"
    );

    // Controls: the happy paths still succeed and still answer.
    // `0chg` is the correct report for a clean tree; what matters is that git ran.
    let (code, stdout, stderr) = run(&root, &["impact", "-i", idx_s.as_str()]);
    assert_eq!(code, 0, "impact without pathspec must succeed: {stderr}");
    assert!(
        stdout.contains("CHG:") || stdout.contains("0chg"),
        "expected a change report: {stdout}"
    );

    let (code, stdout, stderr) = run(&root, &["temporal", "src/main.rs", "-i", idx_s.as_str()]);
    assert_eq!(code, 0, "temporal on a real file must succeed: {stderr}");
    assert!(
        stdout.contains("TEMPORAL: src/main.rs"),
        "expected a temporal profile: {stdout}"
    );

    let _ = std::fs::remove_dir_all(&scratch);
}

/// Tracebacks and pytest print a suffix, not a path. A model that pastes
/// `cse_main.py:cse` back must not need a `find` turn to learn the prefix -- and the
/// resolver must never guess between two files that share the suffix.
#[test]
fn a_bare_basename_resolves_through_the_index_not_the_cwd() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_suffix_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = build_index(&root, &scratch);
    let idx_s = idx.to_string_lossy().to_string();

    // `main.rs` lives at the repository root, so the suffix and the path coincide; the
    // interesting case is the one under `src/`.
    let (code, stdout, stderr) = run(&root, &["x", "brief.rs:cmd_brief", "-i", idx_s.as_str()]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.starts_with("src/tools/brief.rs#"),
        "expected the resolved path on the banner, got: {stdout}"
    );

    // A suffix shared by many files is a question, not a guess.
    let (code, _stdout, stderr) = run(&root, &["x", "mod.rs:nothing", "-i", idx_s.as_str()]);
    assert_ne!(code, 0);
    assert!(stderr.contains("ambiguous path"), "got: {stderr}");
    assert!(stderr.contains("add the prefix"), "got: {stderr}");
    let _ = std::fs::remove_dir_all(&scratch);
}

/// Every other command accepts an index that lives outside the working directory (`-i
/// /tmp/x.idx`); the semantic family demanded it live under the cwd, which made it
/// unusable in a bench or CI that keeps the index elsewhere. The file still has to pass
/// the secret/.git/system checks, anchored on itself.
#[test]
fn an_index_outside_the_cwd_is_still_an_index() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_idx_out_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = build_index(&root, &scratch);
    let idx_s = idx.to_string_lossy().to_string();
    assert!(
        !idx_s.starts_with(root.to_string_lossy().as_ref()),
        "the fixture must sit outside the repo: {idx_s}"
    );

    let (code, stdout, stderr) = run(&root, &["relations", "cmd_diff", "-i", idx_s.as_str()]);
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(!stdout.is_empty(), "relations answered nothing");

    // The boundary that matters is unchanged: a traversal in `-i` is still refused.
    let (code, _out, stderr) = run(&root, &["relations", "x", "-i", "../../etc/passwd"]);
    assert_ne!(code, 0);
    assert!(stderr.contains("traversal"), "got: {stderr}");
    let _ = std::fs::remove_dir_all(&scratch);
}

/// The path the caller named is the first thing a load failure has to repeat.
/// `E:load:No such file or directory (os error 2)` never said which of the paths in a
/// session was wrong, and the fix it hinted at (`run 'zincos b'`) did not say where.
#[test]
fn a_missing_index_names_the_path_it_looked_at() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let (code, _out, stderr) = run(&root, &["q", "?x", "-i", "/nonexistent/idx"]);
    assert_ne!(code, 0, "a missing index is a failure");
    assert!(
        stderr.contains("no index at /nonexistent/idx"),
        "expected the path in the error, got: {stderr}"
    );
    assert!(stderr.contains("zincos b"), "expected the fix: {stderr}");

    // The byte path read fine and failed to decode: it must not blame the filesystem.
    let scratch = std::env::temp_dir().join(format!("zincos_badbytes_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let bad = scratch.join("idx");
    std::fs::write(&bad, b"not an index").unwrap();
    let bad_s = bad.to_string_lossy().to_string();
    let (code, _out, stderr) = run(&root, &["ctx", "handle a line", "-i", bad_s.as_str()]);
    assert_ne!(code, 0);
    assert!(
        stderr.contains("not a readable index"),
        "expected a decode error, got: {stderr}"
    );
    assert!(
        !stderr.contains("No such file"),
        "a file that was just read cannot be missing: {stderr}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// `mcp` and `serve` read only `-i`, so `zincos mcp /tmp/x.idx` dropped the path in
/// silence: the server came up on the default index and every answer described a tree
/// the caller never named. Both now read a leading positional, and `-i` still wins.
#[test]
fn the_mcp_server_takes_the_index_positionally() {
    use std::io::Write;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_mcp_pos_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = build_index(&root, &scratch);
    let idx_s = idx.to_string_lossy().to_string();

    let ask = |args: &[&str]| -> String {
        let mut child = Command::new(bin())
            .arg("mcp")
            .args(args)
            .current_dir(&root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn zincos mcp");
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"zincos_loc\",\"arguments\":{\"query\":\"handle a line\"}}}\n",
            )
            .unwrap();
        drop(child.stdin.take());
        let out = child.wait_with_output().expect("wait");
        String::from_utf8_lossy(&out.stdout).to_string()
    };

    let positional = ask(&[idx_s.as_str()]);
    let flagged = ask(&["-i", idx_s.as_str()]);
    assert!(
        positional.contains("src/serve/mcp/mod.rs"),
        "the positional index was ignored: {positional}"
    );
    assert_eq!(
        positional, flagged,
        "a positional index must answer exactly like -i"
    );

    // A flag value must never be mistaken for the index: `--batch` takes a file, and
    // reading it as the index served the wrong tree with no warning.
    let out = Command::new(bin())
        .args(["serve", "--batch", "/nonexistent/cases.jsonl"])
        .current_dir(&scratch)
        .output()
        .expect("spawn zincos serve");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        !stderr.contains("cases.jsonl (run"),
        "the batch file was read as the index: {stderr}"
    );
    assert!(
        stderr.contains("no index at .zincos/idx"),
        "expected the default index to be named, got: {stderr}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// `zincos mem q "<term>"` is the documented recall form, and `q` was read as the needle:
/// the search looked for the letter `q` in every line, so recall answered `0hit` for a
/// store that held the answer. The term is what follows the verb, and every word of it
/// must appear -- a literal substring asked the caller to guess the spacing of a line
/// they wrote in another session.
#[test]
fn mem_recall_reads_the_term_not_the_verb() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_mem_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let mem = scratch.join("mem.tsv");
    let mem_s = mem.to_string_lossy().to_string();

    let (code, out, err) = run(
        &root,
        &[
            "mem",
            "-f",
            &mem_s,
            "add",
            "ImportError: cannot import name 'X'",
            "export it from __all__",
        ],
    );
    assert_eq!(code, 0, "{out}{err}");
    let (code, _out, err) = run(
        &root,
        &[
            "mem",
            "-f",
            &mem_s,
            "add",
            "E0432 unresolved import",
            "add the dep",
        ],
    );
    assert_eq!(code, 0, "{err}");

    // Two words that are not adjacent in the stored line still find it.
    let (code, out, err) = run(&root, &["mem", "-f", &mem_s, "q", "cannot export"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("ImportError"), "recall missed: {out}");
    assert!(!out.contains("E0432"), "recall over-matched: {out}");

    let (code, out, _err) = run(&root, &["mem", "-f", &mem_s, "q", "e0432"]);
    assert_eq!(code, 0);
    assert!(out.contains("E0432"), "{out}");

    // No match is a report, and listing everything is still reachable with no verb.
    let (code, out, _err) = run(&root, &["mem", "-f", &mem_s, "q", "zzz_nothing"]);
    assert_eq!(code, 0);
    assert_eq!(out.trim(), "mem:0hit", "{out}");
    let (code, out, _err) = run(&root, &["mem", "-f", &mem_s]);
    assert_eq!(code, 0);
    assert!(
        out.contains("ImportError") && out.contains("E0432"),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// The context pack ranked files with a BM25 over node *names* plus a random walk, and the
/// two together put `plotting/pygletplot/util.py` first for a question about inequalities
/// while `loc` put the solver first -- on five queries out of five, `ctx` and `loc` named
/// different files. The pack now takes its order from the scorer that wins.
#[test]
fn the_context_pack_starts_with_the_file_loc_names_first() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_ctx_seed_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = build_index(&root, &scratch);
    let idx_s = idx.to_string_lossy().to_string();

    for q in [
        "render a block of lines with a hint",
        "parse a command line flag",
        "resolve a path suffix from a traceback",
    ] {
        let (code, loc_out, err) = run(&root, &["loc", q, "-i", idx_s.as_str(), "-n", "1"]);
        assert_eq!(code, 0, "{err}");
        let first = loc_out
            .lines()
            .next()
            .and_then(|l| l.split(" -> ").next())
            .map(str::trim)
            .expect("a loc answer names a file")
            .to_string();
        let (code, ctx_out, err) = run(&root, &["ctx", q, "-i", idx_s.as_str(), "-b", "300"]);
        assert_eq!(code, 0, "{err}");
        let ctx_first = ctx_out
            .lines()
            .find_map(|l| l.strip_prefix("@ "))
            .expect("a ctx answer names a file")
            .trim()
            .to_string();
        assert_eq!(
            ctx_first, first,
            "ctx and loc disagree about where to start for {q:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&scratch);
}

/// A path with nothing under it is not context, and `AGG: 3f 29c 2t` asked the reader to
/// guess three abbreviations. The header also cut the task mid-word, which reads as a bug
/// in the answer rather than as a budget.
#[test]
fn a_context_pack_has_no_empty_file_blocks_and_names_its_counts() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_ctx_shape_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = build_index(&root, &scratch);
    let idx_s = idx.to_string_lossy().to_string();

    let (code, out, err) = run(
        &root,
        &[
            "ctx",
            "render a block of lines with a hint so long that the header has to cut it",
            "-i",
            idx_s.as_str(),
            "-b",
            "400",
        ],
    );
    assert_eq!(code, 0, "{err}");
    let lines: Vec<&str> = out.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("@ ") {
            let next = lines.get(i + 1).unwrap_or(&"");
            assert!(
                !next.starts_with("@ ") && !next.is_empty(),
                "empty block for {line}: {out}"
            );
        }
    }
    assert!(
        lines.last().is_some_and(|l| l.starts_with("AGG: ")
            && l.contains(" files, ")
            && l.contains(" callers, ")
            && l.contains(" tests")),
        "the aggregation line must name its counts: {out}"
    );
    // The header stops at a word boundary once it has to cut.
    let head = lines.first().copied().unwrap_or("");
    assert!(
        !head.starts_with("CTX:render a block of lines with a hint so lon "),
        "the header cut mid-word: {head}"
    );
    assert!(
        head.contains("..."),
        "a cut header must say it was cut: {head}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// A tree with nothing in it is not a small index, it is the wrong tree: a bare clone or an
/// un-checked-out worktree. `b` wrote an empty index anyway, so every later answer was
/// `0hit` with exit 0 and the bundle beside it loaded as `corrupt index` -- which is how a
/// bench harness rebuilt twelve indexes out of twelve empty clones and reported nothing.
#[test]
fn an_empty_tree_is_not_an_index() {
    let scratch = std::env::temp_dir().join(format!("zincos_empty_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = scratch.join("idx");
    let (code, out, err) = run(&scratch, &["b", ".", "-o", idx.to_str().unwrap()]);
    assert_ne!(code, 0, "an empty tree is a failure: {out}{err}");
    assert!(
        err.contains("no source files found"),
        "the reason must be named: {err}"
    );
    assert!(
        !idx.exists(),
        "nothing may be left behind for a later command to load: {out}{err}"
    );
    // The ordinary case still writes an index.
    std::fs::write(scratch.join("a.rs"), "pub fn f() {}\n").unwrap();
    let (code, out, err) = run(&scratch, &["b", ".", "-o", idx.to_str().unwrap(), "-f"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(idx.is_file(), "an index must exist: {out}{err}");
    let _ = std::fs::remove_dir_all(&scratch);
}

/// `q` is the power surface (bm25, pagerank, hubs, k-core, paths) and every error was a
/// dead end: `#hubs` -- the word for the thing -- answered `bad limit`, a bad terminal
/// answered `bad terminal id`, and anything else answered `unknown query` with no list of
/// the forms that would have worked.
#[test]
fn the_graph_dsl_names_its_forms_when_it_refuses() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_dsl_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = build_index(&root, &scratch);
    let idx_s = idx.to_string_lossy().to_string();

    // The natural spelling works, with and without a count.
    for q in ["#hubs", "#hubs 3", "#3"] {
        let (code, out, err) = run(&root, &["q", q, "-i", idx_s.as_str()]);
        assert_eq!(code, 0, "{q}: {err}");
        assert!(
            out.contains("the id `x <id>` accepts"),
            "{q} must carry the legend: {out}"
        );
    }

    let (code, _out, err) = run(&root, &["q", "no-such-form", "-i", idx_s.as_str()]);
    assert_ne!(code, 0);
    assert!(
        err.contains("forms:") && err.contains("?<terms>") && err.contains("#hubs"),
        "a refusal must list the forms: {err}"
    );

    let (code, _out, err) = run(&root, &["q", "zz~y!", "-i", idx_s.as_str()]);
    assert_ne!(code, 0);
    assert!(
        err.contains("base36 id"),
        "a bad terminal must say what a terminal is: {err}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// `anchor <sym>` is the form a caller has after `brief`, which hands back a symbol name
/// and nothing else. It answered with a usage line for a form it could already resolve --
/// and the verdict it did print, `[unique]`, was an unlabeled tag.
#[test]
fn anchor_resolves_a_bare_symbol_and_names_its_verdict() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_anchor_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = build_index(&root, &scratch);
    let idx_s = idx.to_string_lossy().to_string();

    let (code, out, err) = run(&root, &["anchor", "format_snippet", "-i", idx_s.as_str()]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.starts_with("src/grep/mod.rs#"), "{out}");
    assert!(
        out.contains("use it verbatim as the anchor"),
        "the verdict must say what to do with it: {out}"
    );

    // Two definitions in one file cannot be told apart by `path:name`; the refusal names
    // lines instead of repeating the same spec.
    let (code, _out, err) = run(&root, &["anchor", "from_u8", "-i", idx_s.as_str()]);
    assert_ne!(code, 0, "an ambiguous name is not a guess");
    assert!(err.contains("defined 5 times"), "{err}");
    assert!(
        err.contains("edges.rs:29"),
        "the candidates must be addressable: {err}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// A map is an orientation, so its order is the whole answer. Filesystem order put
/// `src/semantic/tests_rust_dispatch.rs` above every real module and `CHANGELOG.md:
/// Changelog,[Unreleased]` above both -- headings are not symbols, and a test file is not
/// the place to start reading.
#[test]
fn the_repo_map_starts_with_code_and_leaves_docs_out() {
    let scratch = std::env::temp_dir().join(format!("zincos_map_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(scratch.join("pkg")).unwrap();
    std::fs::write(
        scratch.join("pkg/core.rs"),
        "pub struct Core { n: usize }\npub fn run(c: &Core) -> usize { c.n }\n",
    )
    .unwrap();
    std::fs::write(
        scratch.join("pkg/tests_helper.rs"),
        "pub fn new() {}\npub fn setup() {}\npub fn a() {}\npub fn b() {}\n",
    )
    .unwrap();
    std::fs::write(scratch.join("pkg/tests.rs"), "pub fn t() {}\n").unwrap();
    std::fs::write(scratch.join("README.md"), "# Title\n## Heading\n").unwrap();

    let (code, out, err) = run(&scratch, &["m", ".", "-b", "400"]);
    assert_eq!(code, 0, "{out}{err}");
    let first = out.lines().next().unwrap_or("");
    assert!(
        first.starts_with("pkg/core.rs"),
        "the map must start with code: {out}"
    );
    assert!(
        !out.contains("README.md"),
        "a heading is not a symbol: {out}"
    );
    // Tests still appear; they are part of the repository, just not first.
    assert!(
        out.contains("pkg/tests.rs") || out.contains("pkg/tests_helper.rs"),
        "tests belong in the map, after the code: {out}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// A map is an orientation, so it has to say where the program starts and what the cut-off
/// left out. Before this, `main.rs` ranked below every module that had more definitions and
/// `+106` named nothing.
#[test]
fn the_repo_map_names_the_entry_point_and_where_the_cut_ends() {
    let scratch = std::env::temp_dir().join(format!("zincos_map_entry_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(scratch.join("src/deep")).unwrap();
    std::fs::write(
        scratch.join("src/main.rs"),
        "fn main() {\n    let _ = helper(1);\n}\n\nfn helper(x: u32) -> u32 {\n    x\n}\n",
    )
    .unwrap();
    std::fs::write(
        scratch.join("src/big.rs"),
        "pub fn parse_build_args() {}\npub fn parse_grep_args() {}\npub fn validate_sorted() {}\n\
         pub fn encode_table_body() {}\npub fn read_symbol_id_vec() {}\n",
    )
    .unwrap();
    std::fs::write(scratch.join("src/deep/mod_a.rs"), "pub fn a_one() {}\n").unwrap();
    std::fs::write(scratch.join("src/deep/mod_b.rs"), "pub fn b_one() {}\n").unwrap();

    let (code, out, err) = run(&scratch, &["m", ".", "2"]);
    assert_eq!(code, 0, "{out}{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert!(
        lines[0].starts_with("src/main.rs") && lines[0].ends_with("[entry]"),
        "the map must open at the entry point: {out}"
    );
    let last = lines.last().copied().unwrap_or("");
    assert!(
        last.starts_with('+') && last.contains("more in") && last.contains("src/deep 2"),
        "the cut-off must say where to continue: {out}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// Six names out of forty is a lie unless the row says so.
#[test]
fn a_map_row_counts_the_names_it_did_not_print() {
    let scratch = std::env::temp_dir().join(format!("zincos_map_rest_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(scratch.join("src")).unwrap();
    let body: String = (0..9)
        .map(|i| format!("pub fn parse_step_{i}() {{}}\n"))
        .collect();
    std::fs::write(scratch.join("src/steps.rs"), body).unwrap();

    let (code, out, err) = run(&scratch, &["m", ".", "10"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        out.contains("(+3)"),
        "nine definitions minus the six printed must be declared: {out}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// A rename is the case that made `impact` useless: the call sites are in the file that
/// changed, and the file-level BFS skips anything in the changed set on purpose. The removed
/// definition names the call sites that no longer compile.
#[test]
fn impact_names_the_symbol_a_rename_orphaned() {
    let dir = std::env::temp_dir().join(format!("zincos_impact_rename_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), INITIAL_LIB).unwrap();
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(&dir)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    assert!(git(&["init"]), "git init required");
    git(&["config", "user.email", "test@example.com"]);
    git(&["config", "user.name", "Test User"]);
    git(&["add", "."]);
    git(&["commit", "-m", "init"]);

    let idx = dir.join("idx");
    let (code, out, err) = run(&dir, &["b", ".", "-o", idx.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");

    std::fs::write(dir.join("src/lib.rs"), RENAMED_LIB).unwrap();
    let (code, out, err) = run(&dir, &["impact", "-i", idx.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        out.contains("SYM:src/lib.rs:1 helper_v2 <- src/lib.rs:6 (was helper)"),
        "the orphaned call site must be named: {out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

const INITIAL_LIB: &str =
    "pub fn helper(x: u32) -> u32 {\n    x + 1\n}\n\npub fn caller() -> u32 {\n    helper(1)\n}\n";
const RENAMED_LIB: &str = "pub fn helper_v2(x: u32) -> u32 {\n    x + 1\n}\n\npub fn caller() -> u32 {\n    helper(1)\n}\n";

/// A model that hits `E:load: no index ... run zincos b .` spends two turns before it can ask
/// its question, while the MCP server has always built the index on first use. The CLI now
/// does the same -- for the default path only, since an explicit `-i` that does not exist is
/// the caller's own file to fix.
#[test]
fn the_first_loc_in_a_git_repo_builds_the_index_instead_of_failing() {
    let dir = std::env::temp_dir().join(format!("zincos_autobuild_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src/main.rs"),
        "pub fn parse_args() -> u8 {\n    0\n}\n",
    )
    .unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init"])
            .current_dir(&dir)
            .output()
            .is_ok_and(|o| o.status.success()),
        "git init required"
    );

    let (code, out, err) = run(&dir, &["loc", "parse args"]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        out.contains("src/main.rs -> f:parse_args@1"),
        "the first call must answer, not fail: {out}{err}"
    );
    assert!(
        dir.join(".zincos/idx").is_file(),
        "the index must exist after the answer"
    );

    // An explicit path is not built: the caller named a file that is not there.
    let (code, out, err) = run(&dir, &["loc", "parse args", "-i", "nope.idx"]);
    assert_ne!(code, 0, "{out}{err}");
    assert!(err.contains("no index at nope.idx"), "{out}{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A directory is the most common wrong argument, and neither tool used to say what to run
/// instead: `x` answered a usage line and `sig` answered `not found`, which is false.
#[test]
fn a_directory_argument_names_the_tool_that_takes_one() {
    let scratch = std::env::temp_dir().join(format!("zincos_dir_arg_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(scratch.join("pkg")).unwrap();
    std::fs::write(scratch.join("pkg/a.rs"), "pub fn a() {}\n").unwrap();

    let (code, _out, err) = run(&scratch, &["x", "pkg"]);
    assert_ne!(code, 0);
    assert!(
        err.contains("is a directory, not a spec") && err.contains("zincos m pkg"),
        "{err}"
    );

    let (code, _out, err) = run(&scratch, &["sig", "pkg"]);
    assert_ne!(code, 0);
    assert!(
        err.contains("is a directory") && err.contains("zincos m pkg"),
        "{err}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// `anchor <sym>` resolves a bare name through the index, and the two ways it can fail are
/// different problems: no index at all, or no such name in the one there is. The usage line
/// it used to answer with named neither.
#[test]
fn a_bare_anchor_symbol_says_which_problem_it_has() {
    let dir = std::env::temp_dir().join(format!("zincos_anchor_bare_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(
        dir.join("src/a.rs"),
        "pub fn target_fn() -> u8 {\n    0\n}\n",
    )
    .unwrap();

    let (code, _out, err) = run(&dir, &["anchor", "target_fn"]);
    assert_ne!(code, 0);
    assert!(err.contains("no index to resolve a bare symbol"), "{err}");

    let idx = dir.join(".zincos/idx");
    std::fs::create_dir_all(idx.parent().unwrap()).unwrap();
    let (code, out, err) = run(&dir, &["b", ".", "-o", idx.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");

    let (code, out, err) = run(&dir, &["anchor", "target_fn", "-i", idx.to_str().unwrap()]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(out.contains("pub fn target_fn()"), "{out}");

    let (code, _out, err) = run(
        &dir,
        &["anchor", "nothing_here", "-i", idx.to_str().unwrap()],
    );
    assert_ne!(code, 0);
    assert!(err.contains("nothing with that name in the index"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}
