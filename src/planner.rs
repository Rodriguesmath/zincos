//! Query normalization, deterministic retrieval planning, and uncertainty assessment.

use std::cmp::Ordering;

/// Retrieval strategy selected deterministically from query shape and session state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryStrategy {
    ExactSymbol,
    BroadConceptual,
    FollowUpRefinement,
    FallbackGrep,
}

/// Deterministic retrieval plan produced prior to dispatching a search tool.
#[derive(Debug, Clone)]
pub struct RetrievalPlan {
    pub strategy: QueryStrategy,
    pub normalized_key: String,
    pub recommended_tool: &'static str,
    pub use_delta: bool,
    pub reason: &'static str,
}

/// Confidence tier derived from `zconf` signals and Zincos output markers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfidenceLevel {
    High,
    Medium,
    Low,
    Empty,
}

/// Uncertainty diagnostics and recommended next action for a retrieval response.
#[derive(Debug, Clone)]
pub struct UncertaintyReport {
    pub level: ConfidenceLevel,
    pub top_score: f32,
    pub peak_ratio: f32,
    pub near_ties: usize,
    pub gaps: Vec<&'static str>,
    pub recommended_action: &'static str,
}

/// Tokenizes `query` into lowercase ASCII/UTF-8 tokens (splitting on whitespace and
/// punctuation except `_`), returning a deduplicated, deterministically sorted list.
pub fn normalize_query_tokens(query: &str) -> Vec<String> {
    let mut tokens: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|tok| !tok.is_empty())
        .map(str::to_string)
        .collect();
    tokens.sort();
    tokens.dedup();
    tokens
}

/// Builds a deterministic cache key by joining normalized query tokens with `' '`.
pub fn normalized_cache_key(query: &str) -> String {
    normalize_query_tokens(query).join(" ")
}

/// Selects a deterministic retrieval strategy given a query, active repo ledger size,
/// and whether a prior retrieval attempt reported low confidence.
pub fn plan_retrieval(
    query: &str,
    ledger_entries_for_repo: usize,
    prior_low_conf: bool,
) -> RetrievalPlan {
    let tokens = normalize_query_tokens(query);
    let normalized_key = tokens.join(" ");

    if prior_low_conf {
        return RetrievalPlan {
            strategy: QueryStrategy::FallbackGrep,
            normalized_key,
            recommended_tool: "zincos_grep",
            use_delta: false,
            reason: "prior retrieval had low confidence; falling back to exact grep",
        };
    }

    if is_exact_symbol_query(query) {
        return RetrievalPlan {
            strategy: QueryStrategy::ExactSymbol,
            normalized_key,
            recommended_tool: "zincos_loc",
            use_delta: false,
            reason: "query contains path, module, or identifier symbol cues",
        };
    }

    if ledger_entries_for_repo > 0 && !tokens.is_empty() && tokens.len() <= 2 {
        return RetrievalPlan {
            strategy: QueryStrategy::FollowUpRefinement,
            normalized_key,
            recommended_tool: "zincos_extract",
            use_delta: true,
            reason: "short follow-up query with existing repo ledger entries",
        };
    }

    RetrievalPlan {
        strategy: QueryStrategy::BroadConceptual,
        normalized_key,
        recommended_tool: "zincos_brief",
        use_delta: false,
        reason: "broad conceptual query",
    }
}

fn is_exact_symbol_query(query: &str) -> bool {
    if query.contains("::") || query.contains('/') {
        return true;
    }

    if has_code_file_extension(query) {
        return true;
    }

    query
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|tok| !tok.is_empty())
        .any(|tok| is_snake_case_ident(tok) || is_camel_case_ident(tok))
}

fn has_code_file_extension(query: &str) -> bool {
    const EXTS: [&str; 4] = [".rs", ".go", ".ts", ".py"];
    for raw in query.split_whitespace() {
        let trimmed = raw.trim_matches(|c: char| {
            matches!(
                c,
                '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '"' | '\'' | '`'
            )
        });
        let path_part = trimmed.split(':').next().unwrap_or(trimmed);
        let lower = path_part.to_ascii_lowercase();
        if EXTS.iter().any(|ext| lower.ends_with(ext)) {
            return true;
        }
    }
    false
}

fn is_snake_case_ident(tok: &str) -> bool {
    tok.contains('_') && tok.chars().any(|c| c.is_alphanumeric())
}

fn is_camel_case_ident(tok: &str) -> bool {
    let mut has_lower = false;
    let mut seen_lower_before_upper = false;
    let mut upper_count = 0usize;

    for ch in tok.chars() {
        if ch.is_lowercase() {
            has_lower = true;
        } else if ch.is_uppercase() {
            upper_count += 1;
            if has_lower {
                seen_lower_before_upper = true;
            }
        }
    }

    has_lower && (seen_lower_before_upper || upper_count >= 2)
}

/// Evaluates retrieval confidence from tool output and an optional `zconf=...` header line.
pub fn assess_uncertainty(output: &str, zconf_line: Option<&str>) -> UncertaintyReport {
    let has_zero_hit = output.trim().is_empty() || output.lines().any(|line| line.trim() == "0hit");

    let parsed_zconf = zconf_line
        .and_then(parse_zconf_line)
        .or_else(|| output.lines().find_map(parse_zconf_line));

    let (mut top_score, peak_ratio, near_ties, has_zconf) = match parsed_zconf {
        Some((top, peak, near)) => (top, peak, near, true),
        None => (0.0, 0.0, 0, false),
    };

    if has_zero_hit {
        return UncertaintyReport {
            level: ConfidenceLevel::Empty,
            top_score: 0.0,
            peak_ratio: 0.0,
            near_ties: 0,
            gaps: vec!["no_hits"],
            recommended_action: "rebuild_index",
        };
    }

    let has_low_conf_marker = output
        .lines()
        .any(|line| line.trim_start().starts_with("-- low conf"));

    let has_zero_term_match = output.lines().any(|line| {
        let trimmed = line.trim_start();
        (trimmed.starts_with("-- ") || trimmed == "0 term match")
            && trimmed.contains("0 term match")
    });

    if !has_zconf && has_low_conf_marker {
        if let Some(parsed_top) = output.lines().find_map(parse_low_conf_top) {
            top_score = parsed_top;
        }
    }

    let mut gaps = Vec::new();
    if has_zero_term_match {
        gaps.push("no_exact_term_match");
    }

    let low_bm25 = (has_zconf && top_score < 0.96) || (has_low_conf_marker && !has_zero_term_match);
    if low_bm25 {
        gaps.push("low_bm25_score");
    }

    let high_ambiguity = has_zconf && (near_ties >= 4 || peak_ratio < 1.15);
    if high_ambiguity {
        gaps.push("high_ambiguity_near_ties");
    }

    let (level, recommended_action) = if has_zero_term_match || has_low_conf_marker || low_bm25 {
        (ConfidenceLevel::Low, "fallback_grep")
    } else if high_ambiguity {
        (ConfidenceLevel::Medium, "narrow_query")
    } else {
        (ConfidenceLevel::High, "proceed")
    };

    UncertaintyReport {
        level,
        top_score,
        peak_ratio,
        near_ties,
        gaps,
        recommended_action,
    }
}

impl UncertaintyReport {
    /// Formats a compact single-line confidence summary.
    pub fn format_line(&self) -> String {
        let level_str = match self.level {
            ConfidenceLevel::High => "HIGH",
            ConfidenceLevel::Medium => "MEDIUM",
            ConfidenceLevel::Low => "LOW",
            ConfidenceLevel::Empty => "EMPTY",
        };
        format!(
            "[conf={} score={:.2} peak={:.2} ties={} | next={}]",
            level_str, self.top_score, self.peak_ratio, self.near_ties, self.recommended_action
        )
    }
}

fn parse_zconf_line(line: &str) -> Option<(f32, f32, usize)> {
    let trimmed = line.trim();
    let payload = trimmed.strip_prefix("zconf=")?;
    let mut parts = payload.split(':');
    let top: f32 = parts.next()?.parse().ok()?;
    let peak: f32 = parts.next()?.parse().ok()?;
    let _share: f32 = parts.next()?.parse().ok()?;
    let near: usize = parts.next()?.parse().ok()?;
    if parts.next().is_some()
        || top.partial_cmp(&0.0) == Some(Ordering::Less)
        || !top.is_finite()
        || !peak.is_finite()
    {
        return None;
    }
    Some((top, peak, near))
}

fn parse_low_conf_top(line: &str) -> Option<f32> {
    let idx = line.find("top=")?;
    let rest = &line[idx + 4..];
    let num_end = rest
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(rest.len());
    if num_end == 0 {
        return None;
    }
    rest[..num_end]
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_tokens_splits_lowercases_dedups_and_sorts() {
        let tokens = normalize_query_tokens("Foo_Bar, baz::Baz! foo_bar (alpha-beta)");
        assert_eq!(tokens, vec!["alpha", "baz", "beta", "foo_bar"]);
    }

    #[test]
    fn normalize_tokens_handles_utf8_and_empty_inputs() {
        assert!(normalize_query_tokens("   :: , . ! ").is_empty());
        assert_eq!(
            normalize_query_tokens("Ação_Rápida ação"),
            vec!["ação", "ação_rápida"]
        );
    }

    #[test]
    fn cache_key_is_order_and_punctuation_invariant() {
        let k1 = normalized_cache_key("BM25 scoring, query_norm!");
        let k2 = normalized_cache_key("query_norm bm25 SCORING");
        assert_eq!(k1, "bm25 query_norm scoring");
        assert_eq!(k1, k2);
    }

    #[test]
    fn plan_retrieval_prior_low_conf_forces_fallback_grep() {
        let plan = plan_retrieval("src/planner.rs", 3, true);
        assert_eq!(plan.strategy, QueryStrategy::FallbackGrep);
        assert_eq!(plan.normalized_key, "planner rs src");
        assert_eq!(plan.recommended_tool, "zincos_grep");
        assert!(!plan.use_delta);
        assert!(!plan.reason.is_empty());
    }

    #[test]
    fn plan_retrieval_detects_exact_symbol_cues() {
        for query in [
            "planner::plan_retrieval",
            "src/tools.rs",
            "main.py:42",
            "server.go",
            "handler.ts",
            "QueryStrategy",
            "camelCaseName",
            "HTTPServer",
            "plan_retrieval",
            "__init__",
        ] {
            let plan = plan_retrieval(query, 2, false);
            assert_eq!(
                plan.strategy,
                QueryStrategy::ExactSymbol,
                "expected ExactSymbol for `{query}`"
            );
            assert_eq!(plan.recommended_tool, "zincos_loc");
            assert!(!plan.use_delta);
        }
    }

    #[test]
    fn plan_retrieval_follow_up_and_broad_conceptual() {
        let follow_up = plan_retrieval("bm25 score", 1, false);
        assert_eq!(follow_up.strategy, QueryStrategy::FollowUpRefinement);
        assert_eq!(follow_up.recommended_tool, "zincos_extract");
        assert!(follow_up.use_delta);

        let no_ledger = plan_retrieval("bm25 score", 0, false);
        assert_eq!(no_ledger.strategy, QueryStrategy::BroadConceptual);
        assert_eq!(no_ledger.recommended_tool, "zincos_brief");
        assert!(!no_ledger.use_delta);

        let broad_caps = plan_retrieval("How does Rust handle caching", 5, false);
        assert_eq!(broad_caps.strategy, QueryStrategy::BroadConceptual);
        assert_eq!(broad_caps.recommended_tool, "zincos_brief");
        assert!(!broad_caps.use_delta);
    }

    #[test]
    fn assess_uncertainty_empty_on_zero_hit_and_blank_output() {
        let r1 = assess_uncertainty("0hit\n", None);
        assert_eq!(r1.level, ConfidenceLevel::Empty);
        assert_eq!(r1.gaps, vec!["no_hits"]);
        assert_eq!(r1.recommended_action, "rebuild_index");
        assert_eq!(
            r1.format_line(),
            "[conf=EMPTY score=0.00 peak=0.00 ties=0 | next=rebuild_index]"
        );

        let r2 = assess_uncertainty("zconf=0.0000:0.0000:0.0000:0\n0hit\n", None);
        assert_eq!(r2.level, ConfidenceLevel::Empty);
        assert_eq!(r2.recommended_action, "rebuild_index");
    }

    #[test]
    fn assess_uncertainty_does_not_false_positive_on_code_containing_0hit() {
        let output = "zconf=2.4100:1.8500:0.4200:1\nsrc/serve.rs:851: if trimmed == \"0hit\" {\n";
        let report = assess_uncertainty(output, None);
        assert_eq!(report.level, ConfidenceLevel::High);
        assert!(report.gaps.is_empty());
        assert_eq!(report.recommended_action, "proceed");
        assert_eq!(
            report.format_line(),
            "[conf=HIGH score=2.41 peak=1.85 ties=1 | next=proceed]"
        );
    }

    #[test]
    fn assess_uncertainty_low_confidence_paths() {
        let r_term = assess_uncertainty(
            "src/a.rs:10: fn a()\n-- low conf (0 term match); try zincos g\n",
            Some("zconf=0.80:1.40:0.30:1"),
        );
        assert_eq!(r_term.level, ConfidenceLevel::Low);
        assert_eq!(r_term.gaps, vec!["no_exact_term_match", "low_bm25_score"]);
        assert_eq!(r_term.recommended_action, "fallback_grep");

        let r_score = assess_uncertainty("src/a.rs:10: fn a()\n", Some("zconf=0.95:1.50:0.50:0"));
        assert_eq!(r_score.level, ConfidenceLevel::Low);
        assert_eq!(r_score.gaps, vec!["low_bm25_score"]);
        assert_eq!(r_score.recommended_action, "fallback_grep");

        let r_marker = assess_uncertainty(
            "src/a.rs:10: fn a()\n-- low conf (top=0.61); try zincos g\n",
            None,
        );
        assert_eq!(r_marker.level, ConfidenceLevel::Low);
        assert!((r_marker.top_score - 0.61).abs() < 1e-4);
        assert_eq!(r_marker.gaps, vec!["low_bm25_score"]);
        assert_eq!(r_marker.recommended_action, "fallback_grep");
    }

    #[test]
    fn assess_uncertainty_medium_ambiguity_and_boundaries() {
        let r_ties = assess_uncertainty("src/a.rs:10: fn a()\n", Some("zconf=2.10:1.50:0.40:4"));
        assert_eq!(r_ties.level, ConfidenceLevel::Medium);
        assert_eq!(r_ties.gaps, vec!["high_ambiguity_near_ties"]);
        assert_eq!(r_ties.recommended_action, "narrow_query");

        let r_peak = assess_uncertainty("src/a.rs:10: fn a()\n", Some("zconf=2.10:1.14:0.40:1"));
        assert_eq!(r_peak.level, ConfidenceLevel::Medium);
        assert_eq!(r_peak.gaps, vec!["high_ambiguity_near_ties"]);
        assert_eq!(r_peak.recommended_action, "narrow_query");

        let r_boundary_high =
            assess_uncertainty("src/a.rs:10: fn a()\n", Some("zconf=0.96:1.15:0.40:3"));
        assert_eq!(r_boundary_high.level, ConfidenceLevel::High);
        assert!(r_boundary_high.gaps.is_empty());
        assert_eq!(r_boundary_high.recommended_action, "proceed");
    }
}
