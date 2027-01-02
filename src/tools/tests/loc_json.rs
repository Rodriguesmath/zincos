use super::*;
use crate::tools::loc::{confidence_estimate, ZERO_HIT_HINT};

/// The estimate existed only inside the `-- low conf` line, and `--json` drops every
/// `-- ` line: the surface that a program reads got a boolean where a person got a
/// probability. These pin the number to the same fit the text path uses.
#[test]
fn the_json_answer_carries_the_estimate_the_text_path_prints() {
    let out =
        "a.rs\t1.2050\nb.rs\t0.7215\n-- low conf (top=0.90 p=0.24); ranks 2-10 hold the edit\n";
    let json = loc_json("where", out);
    let p = confidence_from_answer(out).expect("an answer with scores has an estimate");
    // Same value the marker prints, computed once and compared rather than copied.
    assert!(
        json.contains(&format!("\"p\":{p:.4}")),
        "p missing from {json}"
    );
    assert!(json.contains("\"low_conf\":true"), "{json}");
    assert!(json.contains("\"a.rs\""), "{json}");
    // The marker line must not leak into the result list: it is not a path.
    assert!(!json.contains("low conf"), "{json}");
}

#[test]
fn a_hit_with_no_scores_reports_no_estimate_instead_of_a_default() {
    let json = loc_json("where", "0hit\n");
    assert!(json.contains("\"p\":null"), "{json}");
    assert!(json.contains("\"low_conf\":false"), "{json}");
    assert_eq!(confidence_from_answer("0hit\n"), None);
    // The text answer tells the caller what to do next; JSON said `[]` and stopped.
    assert!(json.contains("\"hint\":"), "{json}");
    // Escaped in JSON, so compare the stable head rather than the quoted tail.
    assert!(json.contains("no term matched the index"), "{json}");
    assert!(ZERO_HIT_HINT.contains("zincos g"), "{ZERO_HIT_HINT}");
    let hit = loc_json("q", "a.rs\t1.0\n");
    assert!(
        !hit.contains("hint"),
        "a real answer carries no hint: {hit}"
    );
}

/// One candidate is a saturated margin, not a missing one: `loc -n 1` still has an answer,
/// and `anchor_confidence` is defined for it. Zero-scored neighbours are the case that is
/// genuinely uncalibrated, and they take the same saturated path the fit uses.
#[test]
fn a_single_candidate_uses_the_saturated_margin() {
    let p = confidence_from_answer("a.rs\t1.5000\n").expect("one score is still an answer");
    assert!((p - confidence_estimate(1.5, 999.0)).abs() < 1e-6);
    let q = confidence_from_answer("a.rs\t1.5000\nb.rs\t0.0000\n").expect("zero is not a margin");
    assert!((q - p).abs() < 1e-6);
}
