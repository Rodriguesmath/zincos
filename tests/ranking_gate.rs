//! Ranking regression gate.
//!
//! Runs the `zincos eval` harness over `tests/fixtures/golden_queries.jsonl`
//! against a fresh index of this repository and fails when localization quality
//! drops below the measured baseline. Thresholds are deliberately a couple of
//! cases looser than the baseline so incidental noise does not flake the gate;
//! tighten them only together with a measured improvement.
//!
//! Baseline (v1.7.0): n=35 Any@1=65.7% Any@5=88.6% Any@10=91.4% MRR=0.7583

use std::path::PathBuf;
use std::process::Command;

const MIN_ANY1: f64 = 57.0;
const MIN_ANY5: f64 = 82.0;
const EXPECTED_CASES: usize = 35;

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
    let bin = env!("CARGO_BIN_EXE_zincos");
    let scratch = std::env::temp_dir().join(format!("zincos_rank_gate_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    std::fs::create_dir_all(&scratch).unwrap();
    let idx = scratch.join("idx");

    let build = Command::new(bin)
        .arg("b")
        .arg(&root)
        .arg("-o")
        .arg(&idx)
        .current_dir(&root)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "index build failed: {}",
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
