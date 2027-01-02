use super::{normalize_rel, parse_hist_cochanges, path_matches_suffix, TemporalProfile};
use crate::graph::FxHashSet;
use crate::planner::{plan_retrieval, QueryStrategy, RetrievalPlan};
use std::path::Path;
use std::process::Command;

/// Builds a temporal structural profile combining `.hist` co-changes/tokens and bounded `git log`.
pub fn temporal_profile(
    repo_root: &Path,
    hist: Option<&str>,
    path: &str,
    commit_limit: usize,
) -> TemporalProfile {
    let mut cochange_peers = Vec::new();
    let mut hist_tokens = Vec::new();
    let mut seen_toks = FxHashSet::default();

    if let Some(h) = hist {
        cochange_peers = parse_hist_cochanges(h, &[path]);
        for line in h.lines() {
            let Some(rest) = line.strip_prefix("MSG\t") else {
                continue;
            };
            let mut parts = rest.split('\t');
            let (Some(file), Some(toks_s)) = (parts.next(), parts.next()) else {
                continue;
            };
            if path_matches_suffix(file, path) {
                for tok in toks_s.split_whitespace() {
                    if seen_toks.insert(tok.to_string()) {
                        hist_tokens.push(tok.to_string());
                    }
                }
            }
        }
    }

    let mut recent_commits = Vec::new();
    let clean_path = normalize_rel(path);
    if !clean_path.is_empty() && repo_root.join(".git").exists() {
        let limit_s = commit_limit.clamp(1, 20).to_string();
        if let Ok(out) = Command::new("git")
            .arg("-C")
            .arg(repo_root)
            .args([
                "log",
                "-n",
                &limit_s,
                "--oneline",
                "--follow",
                "--",
                clean_path,
            ])
            .output()
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                recent_commits = text
                    .lines()
                    .map(str::trim_end)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect();
            }
        }
    }

    TemporalProfile {
        path: path.to_string(),
        cochange_peers,
        hist_tokens,
        recent_commits,
    }
}

impl TemporalProfile {
    /// Formats a compact, deterministic multi-line summary of the temporal profile.
    pub fn format_profile(&self) -> String {
        let co_str = if self.cochange_peers.is_empty() {
            "none".to_string()
        } else {
            self.cochange_peers
                .iter()
                .map(|(p, w)| format!("{p}:{w:.2}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let tok_str = if self.hist_tokens.is_empty() {
            "none".to_string()
        } else {
            self.hist_tokens.join(" ")
        };
        let commit_str = if self.recent_commits.is_empty() {
            "none".to_string()
        } else {
            self.recent_commits.join(" | ")
        };

        format!(
            "TEMPORAL: {}\nCOCHANGE ({}): {}\nHIST_TOKENS ({}): {}\nRECENT_COMMITS ({}): {}\n-- COCHANGE = files that change with this one (weight); HIST_TOKENS = terms from its commit messages; RECENT_COMMITS = those subjects",
            self.path,
            self.cochange_peers.len(),
            co_str,
            self.hist_tokens.len(),
            tok_str,
            self.recent_commits.len(),
            commit_str
        )
    }
}

/// Adapts a retrieval plan based on consecutive low-confidence streaks and prefetch hints.
pub fn adapt_plan(
    query: &str,
    ledger_entries: usize,
    low_conf_streak: u32,
    top_prefetch: Option<&str>,
) -> RetrievalPlan {
    let mut plan = plan_retrieval(query, ledger_entries, low_conf_streak > 0);
    if low_conf_streak >= 2 {
        plan.strategy = QueryStrategy::FallbackGrep;
        plan.recommended_tool = "zincos_grep";
        plan.use_delta = false;
        plan.reason = "adaptive: repeated low_conf -> fallback grep";
        return plan;
    }
    if top_prefetch.is_some()
        && plan.strategy == QueryStrategy::BroadConceptual
        && ledger_entries > 0
    {
        plan.use_delta = true;
        plan.reason = "adaptive: broad query with ledger + prefetch hint";
    }
    plan
}
