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
    let (root, scratch, _idx) = fixture("ranges");
    // `sig` reads files, not an index: passing `-i` here used to be swallowed as a file name
    // and answered `E:-i: path not found`, which this test never looked at.
    let (_code, stdout, stderr) = run(&root, &["sig", "src/grep/regex/compiler.rs"]);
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
    for field in [r#""results""#, r#""symbols""#] {
        assert!(call.contains(field), "{field} missing from {call}");
    }
    // The MCP surface renders no scores, so it can carry no estimate either. What it must
    // not do is claim one: `"p":null` next to `"low_conf":false` reads as a measured,
    // confident answer to the one reader that parses fields.
    assert!(
        !call.contains(r#""p":null"#) && !call.contains(r#""scores":[null"#),
        "an unusable field was filled with nulls: {call}"
    );
    assert!(
        call.contains("src/grep/regex/compiler.rs"),
        "the structured answer names no path: {call}"
    );
    let _ = std::fs::remove_dir_all(&scratch);
}

/// The stateful path has to be drivable by a client that only reads the answers. Delta
/// needs the caller to echo `sequence` in `ack_seq`; without that the server answers full
/// forever, and it used to say so nowhere -- four full envelopes in a row look exactly
/// like a server that ignores the feature. One long-lived server: a session lives in the
/// process that opened it.
#[test]
fn the_envelope_engages_delta_when_acked_and_says_why_when_not() {
    use std::io::{BufRead, BufReader, Write};
    let (root, scratch, idx) = fixture("envelope");
    let idx_s = idx.to_string_lossy().to_string();
    let mut child = Command::new(bin())
        .args(["mcp", "-i", idx_s.as_str()])
        .current_dir(&root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn zincos mcp");
    let mut stdin = child.stdin.take().expect("stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));
    let mut line = String::new();
    let mut call = |req: &str| -> String {
        stdin.write_all(req.as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
        line.clear();
        stdout.read_line(&mut line).unwrap();
        // The envelope now appears twice: once inside `content[].text` (escaped) and once
        // as `structuredContent` (raw). Unescaping makes both readable to the assertions.
        line.replace(r#"\""#, "\"")
    };

    call(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{}}}"#,
    );
    let opened = call(
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
    );
    let sid: u32 = opened
        .split("sid=")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .and_then(|s| s.parse().ok())
        .expect("a sid in the session answer");

    let first = call(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"regex escape","n":2,"envelope":true,"sid":{sid}}}}}}}"#
    ));
    assert!(first.contains(r#""mode":"full""#), "{first}");
    assert!(
        first.contains(r#""full_reason":"forced""#)
            || first.contains(r#""full_reason":"ack_required""#),
        "a full envelope must say why: {first}"
    );
    let seq: u64 = first
        .split(r#""sequence":"#)
        .nth(1)
        .and_then(|s| s.split([',', '}']).next())
        .and_then(|s| s.parse().ok())
        .expect("a sequence in the envelope");

    let second = call(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"regex escape","n":2,"envelope":true,"sid":{sid},"ack_seq":{seq}}}}}}}"#
    ));
    assert!(
        second.contains(r#""mode":"delta""#),
        "an acked turn must be delivered as a delta: {second}"
    );
    assert!(second.contains(r#""full_reason":null"#), "{second}");

    let unacked = call(&format!(
        r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"regex escape","n":2,"envelope":true,"sid":{sid}}}}}}}"#
    ));
    assert!(
        unacked.contains(r#""full_reason":"ack_required""#),
        "an unacked turn must name the missing ack: {unacked}"
    );
    drop(stdin);
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&scratch);
}

/// A docstring is prose, and prose shares the goal's words by construction. The hint
/// filter kept every docstring line that matched a token and elided the code, so a
/// 900-token `brief` for `sympy.solvers.solvers.solve` arrived as 60 lines of doctest
/// examples and not one line of the body. Prose is now collapsed first: one summary line
/// and a marker that accounts for every line it hides.
#[test]
fn a_long_docstring_does_not_eat_the_slice() {
    let scratch = std::env::temp_dir().join(format!("zincos_aix_doc_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(scratch.join("pkg")).unwrap();
    let mut src =
        String::from("def process(rows):\n    \"\"\"\n    Turn the rows into a table.\n\n");
    for i in 0..40 {
        src.push_str(&format!(
            "    Prose line {i}: process the rows into a table, zebra.\n"
        ));
    }
    src.push_str(
        "    \"\"\"\n    out = []\n    for row in rows:\n        out.append(row.strip())\n    return out\n",
    );
    std::fs::write(scratch.join("pkg/flow.py"), &src).unwrap();
    let idx = scratch.join("idx");
    let build = Command::new(bin())
        .args(["b", ".", "-o", idx.to_str().unwrap()])
        .current_dir(&scratch)
        .output()
        .expect("spawn zincos b");
    assert!(
        build.status.success(),
        "index build failed: {}",
        String::from_utf8_lossy(&build.stderr)
    );

    let (code, stdout, stderr) = run(
        &scratch,
        &[
            "x",
            "pkg/flow.py:process",
            "-i",
            idx.to_str().unwrap(),
            "--lean",
            "--hint",
            "process the rows into a table",
        ],
    );
    assert_eq!(code, 0, "stdout={stdout} stderr={stderr}");
    assert!(
        stdout.contains("for row in rows:"),
        "the body was elided for prose: {stdout}"
    );
    assert!(
        !stdout.contains("zebra"),
        "docstring prose survived the collapse: {stdout}"
    );
    assert!(
        stdout.contains("\"\"\"Turn the rows into a table.\"\"\""),
        "the one-line contract is gone: {stdout}"
    );

    // Between two numbered lines the markers must account for exactly the gap: a caller
    // that reads `...[+43L doc]` and then a jump to the displayed line learns the file
    // lied about where it is. The invariant is per gap, not per range: a line that survives
    // the hint filter sits between two markers and the numbers still have to add up.
    let mut prev_line: Option<usize> = None;
    let mut gap_sum = 0usize;
    let mut gaps = 0usize;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("...[+") {
            let n: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>();
            gap_sum += n.parse::<usize>().unwrap_or(0);
            continue;
        }
        let Some((num, _)) = line.split_once('|') else {
            continue;
        };
        let Ok(ln) = num.trim().parse::<usize>() else {
            continue;
        };
        if let Some(prev) = prev_line {
            assert_eq!(
                gap_sum,
                ln - prev - 1,
                "the marker between L{prev} and L{ln} must account for the hidden lines:\n{stdout}"
            );
            gaps += 1;
        }
        prev_line = Some(ln);
        gap_sum = 0;
    }
    assert!(gaps > 1, "the fixture must hide more than one run of lines");
    let _ = std::fs::remove_dir_all(&scratch);
}
