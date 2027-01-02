//! Properties that make an answer usable by a caller, held against this repository.
//!
//! Every assertion here is a defect that shipped and was fixed on 2027-01-02 by running the
//! tool and reading the output as a caller would. They are collected in one file because
//! they share a fixture (one index of this repo) and because they are the same question
//! asked of different surfaces: can the next command be built from this answer without
//! editing it?

use std::path::{Path, PathBuf};
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_zincos")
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

/// One index per test. Tests share a process, so a shared scratch directory is deleted by
/// whichever test finishes first and the rest fail on a missing index.
fn fixture(label: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let scratch = std::env::temp_dir().join(format!("zincos_aix_{}_{label}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = scratch.join("idx");
    let out = Command::new(bin())
        .args(["b", root.to_str().unwrap(), "-o", idx.to_str().unwrap()])
        .output()
        .expect("spawn zincos b");
    assert!(out.status.success(), "index build failed");
    (root, scratch, idx)
}

/// Every banner that names a file must spell it the way the caller can type it back: the
/// answer used to carry the absolute path the engine was handed, next to a relative `LOC:`
/// line for the same file.
#[test]
fn no_answer_carries_an_absolute_path_for_a_file_under_the_cwd() {
    let (root, scratch, idx) = fixture("paths");
    let idx_s = idx.to_string_lossy().to_string();
    let root_s = root.to_string_lossy().to_string();

    let (code, stdout, stderr) = run(
        &root,
        &[
            "brief",
            "regex escape unsupported metacharacter",
            "-i",
            idx_s.as_str(),
            "-b",
            "600",
        ],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(
        !stdout.contains(&root_s),
        "the workspace prefix leaked into the answer:\n{stdout}"
    );
    assert!(stdout.contains("SLICE ("), "no slice to check:\n{stdout}");
    let _ = std::fs::remove_dir_all(&scratch);
}

/// A definition's range is what tells a reader how much code sits behind a name, so it may
/// never exceed the file or collapse to a single line: indentation alone reported a struct
/// whose methods live in the following `impl` as running to the end of the file.
#[test]
fn every_signature_range_is_inside_the_file_and_never_one_line() {
    let (root, scratch, idx) = fixture("ranges");
    let idx_s = idx.to_string_lossy().to_string();
    let (_code, stdout, stderr) = run(
        &root,
        &["sig", "src/grep/regex/compiler.rs", "-i", idx_s.as_str()],
    );
    assert!(!stdout.is_empty(), "stderr={stderr}");
    let total: usize = stdout
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.strip_suffix('L'))
        .and_then(|s| s.parse().ok())
        .expect("a `path NNNL [sig]` banner");
    let mut seen = 0;
    for line in stdout.lines().filter(|l| l.starts_with('L')) {
        let range = line.split(':').next().unwrap_or("");
        let (a, b) = range
            .trim_start_matches('L')
            .split_once('-')
            .expect("a `La-b:` range");
        let (a, b): (usize, usize) = (a.parse().unwrap(), b.parse().unwrap());
        assert!(a >= 1 && b >= a, "{line}");
        assert!(b <= total, "{line} exceeds the file's {total} lines");
        assert!(b > a, "{line} is a one-line range for a block definition");
        seen += 1;
    }
    assert!(seen > 5, "the fixture should have several definitions");
    let _ = std::fs::remove_dir_all(&scratch);
}

/// The address a `q` answer prints must be the address the next tool accepts. The leading
/// base36 id works; the `pN/` alias in the same line does not, so the legend says so.
#[test]
fn the_address_in_a_q_answer_round_trips_into_x() {
    let (root, scratch, idx) = fixture("q_round_trip");
    let idx_s = idx.to_string_lossy().to_string();
    let (code, stdout, stderr) = run(&root, &["q", "?parse_escape", "-i", idx_s.as_str()]);
    assert_eq!(code, 0, "stderr={stderr}");
    assert!(
        stdout.contains("`x <id>`"),
        "the legend must name the addressable handle:\n{stdout}"
    );
    let id = stdout
        .lines()
        .find(|l| !l.starts_with("p") && !l.starts_with("--") && l.contains(":f:"))
        .and_then(|l| l.split(':').next())
        .expect("a node line");
    let (code, body, stderr) = run(&root, &["x", id, "-i", idx_s.as_str()]);
    assert_eq!(code, 0, "`x {id}` failed: {stderr}");
    assert!(
        body.contains("parse_escape"),
        "`x {id}` did not open the symbol it names:\n{body}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// A line address opens with the definition that owns the line, and a miss names what the
/// file does define -- both replace a follow-up call the caller would otherwise have to make.
#[test]
fn a_line_address_names_its_owner_and_a_miss_names_the_alternatives() {
    let (root, scratch, idx) = fixture("line_owner");
    let idx_s = idx.to_string_lossy().to_string();

    let (code, stdout, _stderr) = run(
        &root,
        &["x", "src/grep/regex/compiler.rs:305", "-i", idx_s.as_str()],
    );
    assert_eq!(code, 0);
    assert!(
        stdout.starts_with("# inside f:parse_escape L301-341"),
        "expected the owner on the first line:\n{stdout}"
    );

    let (code, _stdout, stderr) = run(
        &root,
        &[
            "x",
            "src/grep/regex/compiler.rs:parse_esc",
            "-i",
            idx_s.as_str(),
        ],
    );
    assert_ne!(code, 0);
    assert!(
        stderr.contains("closest: parse_escape"),
        "a near miss must name the name it nearly was:\n{stderr}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// The budget is a contract, not a hint: `ctx --budget 200` used to return the 400-token
/// default because only `-b` was read, and the parser test alone would not have caught it --
/// the flag parsed, nothing consumed it. This asks the surface that spends the tokens.
#[test]
fn a_token_budget_is_actually_spent() {
    let (root, scratch, idx) = fixture("budget");
    let idx_s = idx.to_string_lossy().to_string();
    let ask = |b: &str| {
        let (code, stdout, stderr) = run(
            &root,
            &[
                "ctx",
                "regex escape unsupported metacharacter",
                "-i",
                idx_s.as_str(),
                "--budget",
                b,
            ],
        );
        assert_eq!(code, 0, "stderr={stderr}");
        stdout
    };
    let small = ask("150");
    let large = ask("900");
    assert!(
        small.len() < large.len(),
        "a smaller budget must not answer more: 150 -> {} chars, 900 -> {} chars",
        small.len(),
        large.len()
    );
    assert!(
        small.len() < 150 * 4 + 200,
        "150 tokens of budget produced {} chars, which is not 150 tokens",
        small.len()
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// The machine answer must carry the fields the text answer shows. `zincos_loc` returned
/// prose in `content` and nothing else, so a client had to re-parse `path -> f:sym@line`
/// out of it; the server also answered `2024-11-05` to every handshake, which is the
/// protocol version *before* `structuredContent` existed.
#[test]
fn the_machine_answer_carries_the_fields_the_text_answer_shows() {
    use std::io::Write;
    let (root, scratch, idx) = fixture("mcp_structured");
    let idx_s = idx.to_string_lossy().to_string();
    let mut child = Command::new(bin())
        .args(["mcp", "-i", idx_s.as_str()])
        .current_dir(&root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn zincos mcp");
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"initialize","params":{{"protocolVersion":"2025-06-18","capabilities":{{}}}}}}"#
        )
        .unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"regex escape unsupported metacharacter","n":2}}}}}}"#
        )
        .unwrap();
    }
    let out = child.wait_with_output().expect("wait");
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let init = lines.next().expect("initialize response");
    assert!(
        init.contains(r#""protocolVersion":"2025-06-18""#),
        "the handshake must answer in the version it was asked in: {init}"
    );
    let call = lines.next().expect("tools/call response");
    assert!(
        call.contains(r#""structuredContent""#),
        "the loc answer carries no fields: {call}"
    );
    for field in [r#""results""#, r#""symbols""#, r#""p""#, r#""low_conf""#] {
        assert!(call.contains(field), "{field} missing from {call}");
    }
    assert!(
        call.contains("src/grep/regex/compiler.rs"),
        "the structured answer names no path: {call}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}
