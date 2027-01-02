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
    assert!(!json.contains("top=0.90"), "{json}");
    // Low confidence is a flag with a consequence, so the advice rides along as a hint.
    assert!(json.contains("\"hint\":\"low confidence"), "{json}");
}

#[test]
fn a_hit_with_no_scores_reports_no_estimate_instead_of_a_default() {
    let json = loc_json("where", "0hit\n");
    // A field a client cannot use is omitted, not filled with `null` and `false`: a
    // reader that sees `low_conf: false` cannot tell "measured, confident" from
    // "not measured", and the MCP surface renders no scores at all.
    assert!(!json.contains("\"p\":"), "{json}");
    assert!(!json.contains("low_conf"), "{json}");
    assert!(!json.contains("scores"), "{json}");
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

/// One score has no margin to calibrate against, and the fit's margin term saturates:
/// reporting from it would turn `loc -n 1` into a claim of certainty about a list the
/// caller truncated. No estimate is the honest answer; so is a zero-scored neighbour.
#[test]
fn one_candidate_is_no_margin_and_so_no_estimate() {
    assert_eq!(confidence_from_answer("a.rs\t1.5000\n"), None);
    assert_eq!(confidence_from_answer("a.rs\t1.5000\nb.rs\t0.0000\n"), None);
    let two = confidence_from_answer("a.rs\t1.5000\nb.rs\t0.7500\n").expect("a real margin");
    assert!((two - confidence_estimate(1.5, 2.0)).abs() < 1e-6, "{two}");
}

/// `--json` asks the coarse backend, which never prints the marker, so reading
/// `low_conf` off the marker text made it a field that could only be false. It now
/// applies the same threshold the text path prints, on the same number.
#[test]
fn the_json_flag_agrees_with_the_marker_it_cannot_read() {
    let below = loc_json("q", "a.rs\t0.9000\nb.rs\t0.7500\n");
    assert!(below.contains("\"low_conf\":true"), "{below}");
    let above = loc_json("q", "a.rs\t1.0627\nb.rs\t0.9937\n");
    assert!(above.contains("\"low_conf\":false"), "{above}");
    // The marker's own wording wins when it is there: it also fires on a zero-term
    // match, which no score threshold can see.
    let zero_term = loc_json(
        "q",
        "a.rs\t2.5000\n-- low conf (0 term match); try zincos g\n",
    );
    assert!(zero_term.contains("\"low_conf\":true"), "{zero_term}");
    assert!(!zero_term.contains("low conf"), "{zero_term}");
}

/// `--json` used to answer from the coarse backend, so the one thing a caller acts on --
/// the symbols each file defines -- was missing from the machine surface while the text
/// surface had it. Both are the same parse now, and a coarse answer says `null` rather
/// than `[]`, which would read as "this file defines nothing".
#[test]
fn the_json_answer_carries_the_symbols_the_text_answer_shows() {
    let fine = "src/a.rs -> f:alpha@10, C:Beta@30\t1.2050\nsrc/b.rs -> f:gamma@7\t0.7215\n";
    let json = loc_json("q", fine);
    assert!(
        json.contains("\"symbols\":[[\"f:alpha@10\",\"C:Beta@30\"],[\"f:gamma@7\"]]"),
        "{json}"
    );
    assert!(
        json.contains("\"results\":[\"src/a.rs\",\"src/b.rs\"]"),
        "{json}"
    );
    assert!(json.contains("\"scores\":[1.2050,0.7215]"), "{json}");
    // The estimate is computed from the same line, so the tab must not have eaten it.
    assert!(json.contains("\"p\":0."), "{json}");

    // Coarse mode delivers no symbols, and the answer is a list of empty lists: `null`
    // here made a client that declared an array special-case a type it already knew.
    let coarse = "src/a.rs\t1.2050\nsrc/b.rs\t0.7215\n";
    let json = loc_json("q", coarse);
    assert!(json.contains("\"symbols\":[[],[]]"), "{json}");
    assert!(
        json.contains("\"results\":[\"src/a.rs\",\"src/b.rs\"]"),
        "{json}"
    );

    // A file with no definitions still gets an empty list, not `null`: that is a fact
    // about the file, not about the backend.
    let mixed = "src/a.rs\t1.0\nsrc/b.rs -> f:gamma@7\t0.5\n";
    assert!(
        loc_json("q", mixed).contains("\"symbols\":[[],[\"f:gamma@7\"]]"),
        "{}",
        loc_json("q", mixed)
    );
}

/// One answer, one spelling. `LOC:` is repo-relative, and the `SLICE`/`SIG` banners under
/// it used the absolute path they were handed -- so a model had to strip a workspace
/// prefix before it could ask for the symbol it had just been shown.
#[test]
fn a_path_is_spelled_the_way_the_caller_can_paste_it_back() {
    let cwd = std::env::current_dir().expect("cwd");
    assert_eq!(display_path(&cwd.join("src/main.rs")), "src/main.rs");
    // Relative input is already a paste-backable spelling; do not re-root it.
    assert_eq!(display_path(Path::new("src/main.rs")), "src/main.rs");
    // Outside the working directory there is no shorter correct spelling.
    let outside = Path::new("/zz-not-under-cwd/f.rs");
    assert_eq!(display_path(outside), "/zz-not-under-cwd/f.rs");
}

/// The one thing a marker without a number still tells the caller: this answer is a low
/// confidence one. Dropping `low_conf` because the score was absent would have thrown
/// that away with the nulls.
#[test]
fn a_low_confidence_marker_without_scores_still_reports_low_confidence() {
    let json = loc_json("where", "a.rs\n-- low conf (top=0.58 below 0.96)\n");
    assert!(json.contains("\"low_conf\":true"), "{json}");
    assert!(!json.contains("\"p\":"), "{json}");
    assert!(!json.contains("scores"), "{json}");
}

/// `0hit` is the one answer that must not dead-end: the words of the question are the best
/// pattern the tool has, and printing `try zincos g "<pattern>"` made the caller invent it.
#[test]
fn a_zero_hit_hands_over_the_pattern_from_the_question() {
    let out =
        crate::tools::with_zero_hit_hint("0hit\n".to_string(), "why does build refuse the tree");
    assert!(out.contains("zincos g \"refuse|build|tree\""), "{out}");
    assert!(!out.contains("<pattern>"), "{out}");

    // `brief` and `ctx` wrap the marker in their own sections.
    let wrapped = crate::tools::with_zero_hit_hint("LOC:\n0hit\n".to_string(), "parse argv flags");
    assert!(wrapped.starts_with("LOC:\n0hit\n-- "), "{wrapped}");
    assert!(
        wrapped.contains("zincos g \"parse|flags|argv\""),
        "{wrapped}"
    );

    // A question with nothing specific enough falls back to the generic hint.
    let vague = crate::tools::with_zero_hit_hint("0hit\n".to_string(), "why is it so");
    assert!(vague.contains(ZERO_HIT_HINT), "{vague}");
}
