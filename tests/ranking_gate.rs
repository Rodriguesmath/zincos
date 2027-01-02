//! Ranking regression gate.
//!
//! Builds an index over the versioned mini-corpus in `tests/fixtures/rank_corpus`
//! and runs `zincos eval` against `tests/fixtures/golden_queries.jsonl`. Measuring a
//! fixed corpus (instead of this repository) keeps the baseline stable: adding source
//! files changes IDF weights and would otherwise move ranks for reasons unrelated to
//! the ranking code.
//!
//! Baseline (v1.7.0): n=24 Any@1=100.0% Any@5=100.0% Any@10=100.0% MRR=1.0000
//!
//! The baseline is saturated, so thresholds sit one case below it: a single regressed
//! query fails the gate. Loosen only with a measured reason.

use std::path::PathBuf;
use std::process::Command;

const MIN_ANY1: f64 = 95.0;
const MIN_ANY5: f64 = 95.0;
const EXPECTED_CASES: usize = 24;

fn parse_metric(out: &str, key: &str) -> f64 {
    let tok = out
        .split_whitespace()
        .find(|t| t.starts_with(key))
        .unwrap_or_else(|| panic!("missing {key} in eval output: {out}"));
    tok.trim_start_matches(key)
        .trim_end_matches('%')
        .parse()
        .unwrap_or_else(|_| panic!("malformed {key} value: {tok}"))
}

#[test]
fn golden_queries_do_not_regress_ranking() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let corpus = root.join("tests/fixtures/rank_corpus");
    let bin = env!("CARGO_BIN_EXE_zincos");

    let scratch = std::env::temp_dir().join(format!("zincos_rank_gate_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = scratch.join("idx");

    let build = Command::new(bin)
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

    let cases = root.join("tests/fixtures/golden_queries.jsonl");
    let eval = Command::new(bin)
        .arg("eval")
        .arg(&cases)
        .arg("-i")
        .arg(&idx)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&eval.stdout).to_string();
    assert!(
        eval.status.success(),
        "eval failed: {stdout} {}",
        String::from_utf8_lossy(&eval.stderr)
    );
    let _ = std::fs::remove_dir_all(&scratch);

    let n = parse_metric(&stdout, "n=") as usize;
    assert_eq!(
        n, EXPECTED_CASES,
        "golden fixture changed size ({n} cases), re-measure and update thresholds: {stdout}"
    );

    let any1 = parse_metric(&stdout, "Any@1=");
    let any5 = parse_metric(&stdout, "Any@5=");
    assert!(
        any1 >= MIN_ANY1,
        "Any@1 regressed: {any1:.1}% < {MIN_ANY1:.1}%\n{stdout}"
    );
    assert!(
        any5 >= MIN_ANY5,
        "Any@5 regressed: {any5:.1}% < {MIN_ANY5:.1}%\n{stdout}"
    );
}
