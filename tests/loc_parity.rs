//! CLI <-> daemon parity for `loc`.
//!
//! `src/tools/loc/disk.rs` (861 lines) and `src/tools/loc/ram.rs` (506 lines) are two
//! implementations of the same ranker with no shared core. Nothing stopped them from
//! drifting, and a drift is invisible to anyone testing by hand: `serve`, `mcp` and the
//! MCP envelope all answer from the RAM copy, so only an agent would ever see the
//! difference. This test replays one corpus through both surfaces and compares the
//! daemon's `out` field against the CLI's stdout byte for byte.
//!
//! It has already paid for itself: the daemon answered a bare `0hit` where the CLI named
//! the next step (`-- no term matched the index; try zincos g "<pattern>"`).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// Same escaping as `src/json.rs::escape_str`, which is what the daemon applies to `out`.
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Builds an index over the versioned corpus so both surfaces see identical bytes.
fn build_index(tag: &str) -> (PathBuf, PathBuf) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let corpus = root.join("tests/fixtures/rank_corpus");
    let scratch =
        std::env::temp_dir().join(format!("zincos_loc_parity_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = scratch.join("idx");
    let build = Command::new(env!("CARGO_BIN_EXE_zincos"))
        .arg("b")
        .arg(&corpus)
        .arg("-o")
        .arg(&idx)
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "corpus index build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    (root, idx)
}

fn cli_loc(idx: &Path, q: &str, n: usize, coarse: bool, conf: bool, scores: bool) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zincos"));
    cmd.arg("loc")
        .arg(q)
        .arg("-i")
        .arg(idx)
        .arg("-n")
        .arg(n.to_string());
    if coarse {
        cmd.arg("--coarse");
    }
    if conf {
        cmd.arg("--conf");
    }
    if scores {
        cmd.arg("--scores");
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "`loc` failed for {q:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

struct Daemon {
    child: Child,
    reader: BufReader<std::process::ChildStdout>,
}

impl Daemon {
    fn start(idx: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_zincos"))
            .arg("serve")
            .arg("-i")
            .arg(idx)
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn `zincos serve --stdio`");
        let reader = BufReader::new(child.stdout.take().unwrap());
        let mut d = Daemon { child, reader };
        assert!(d.ask(r#"{"cmd":"ping"}"#).contains("\"pong\":true"));
        d
    }

    fn ask(&mut self, request: &str) -> String {
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{request}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        assert!(
            self.reader.read_line(&mut line).unwrap() > 0,
            "daemon closed the stream answering {request}"
        );
        line
    }

    fn loc(&mut self, q: &str, n: usize, coarse: bool, conf: bool, scores: bool) -> String {
        let req = format!(
            r#"{{"cmd":"loc","q":"{}","n":{n},"coarse":{coarse},"conf":{conf},"scores":{scores}}}"#,
            escape(q)
        );
        self.ask(&req)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.ask(r#"{"cmd":"quit"}"#);
        let _ = self.child.wait();
    }
}

/// Queries chosen to touch every language in the corpus, plus the shapes that used to
/// diverge: nothing matched, only stopwords, and a single token.
const QUERIES: &[&str] = &[
    "post a double entry movement keeping the running balance",
    "sales tax rounding per jurisdiction with exempt categories",
    "verify a signed session cookie and expire it",
    "hash a password with salt and iteration count",
    "paginated table with column sorting and row selection",
    "controlled form collecting per field validation errors",
    "retry a failed pipeline stage with exponential backoff",
    "lexer tokenizes identifiers and numbers",
    "bmp280 temperature reading over i2c",
    "ledger",
    "the of and",
    "zzzznonexistenttermxxx",
];

/// (n, coarse, conf, scores) — the daemon defaults `coarse`, `conf` and `scores` to
/// false, the CLI to `--coarse`/`--conf`/`--scores` on the command line, so both
/// spellings of each are covered.
const MODES: &[(usize, bool, bool, bool)] = &[
    (10, true, false, false),
    (10, false, false, false),
    (5, false, false, false),
    (1, true, false, false),
    (20, true, false, false),
    (10, true, true, false),
    (3, true, false, false),
    // The two backends compute the score independently, so the value on each line is
    // part of the contract, not decoration.
    (10, true, false, true),
    (10, true, true, true),
    (5, false, false, true),
];

#[test]
fn daemon_and_cli_answer_loc_identically() {
    let (_root, idx) = build_index("all");
    let mut daemon = Daemon::start(&idx);
    let mut checked = 0usize;
    for q in QUERIES {
        for &(n, coarse, conf, scores) in MODES {
            let cli = cli_loc(&idx, q, n, coarse, conf, scores);
            let resp = daemon.loc(q, n, coarse, conf, scores);
            assert!(
                resp.contains("\"ok\":true"),
                "daemon rejected q={q:?} n={n} coarse={coarse} conf={conf} scores={scores}: {resp}"
            );
            let expected = format!("\"out\":\"{}\"", escape(&cli));
            assert!(
                resp.contains(&expected),
                "RAM and disk disagree for q={q:?} n={n} coarse={coarse} conf={conf} scores={scores}\n\
                 cli  -> {cli:?}\n\
                 daemon-> {resp}"
            );
            checked += 1;
        }
    }
    assert_eq!(checked, QUERIES.len() * MODES.len());
}

#[test]
fn a_query_that_matches_nothing_gets_the_same_guidance() {
    let (_root, idx) = build_index("zero");
    let mut daemon = Daemon::start(&idx);
    let cli = cli_loc(&idx, "zzzznonexistenttermxxx", 10, true, false, false);
    assert!(
        cli.contains("-- no term matched the index"),
        "the CLI must keep naming the next step, got {cli:?}"
    );
    let resp = daemon.loc("zzzznonexistenttermxxx", 10, true, false, false);
    assert!(
        resp.contains("no term matched the index"),
        "the daemon answers only a bare `0hit`, which an agent reads as `the code does \
         not exist`; got {resp}"
    );
}
