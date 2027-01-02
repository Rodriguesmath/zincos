use crate::dsl::split_ident_tokens;
use crate::graph::Graph;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

pub(super) fn is_hist_stop(t: &str) -> bool {
    matches!(
        t,
        "this"
            | "that"
            | "with"
            | "from"
            | "into"
            | "when"
            | "then"
            | "than"
            | "have"
            | "been"
            | "more"
            | "only"
            | "also"
            | "some"
            | "what"
            | "feat"
            | "chore"
            | "docs"
            | "test"
            | "tests"
            | "merge"
            | "pull"
            | "request"
            | "commit"
            | "branch"
            | "update"
            | "updates"
            | "refactor"
            | "cleanup"
            | "clean"
            | "bump"
            | "version"
            | "minor"
            | "major"
            | "fix"
            | "fixes"
            | "fixed"
            | "add"
            | "adds"
            | "added"
            | "remove"
            | "make"
            | "use"
            | "using"
            | "used"
            | "support"
            | "change"
            | "changes"
    )
}

/// Build lightweight git history sidecar (`idx.hist`):
/// - `CO a\tb\tw`: co-change pairs weighted by `1/sqrt(commit_files)` (H073+H083)
/// - `MSG file\ttok1 tok2...`: commit-message tokens per file (H076)
///
/// Single `git log -n 500` call; silently skipped if not a git repo or `git` unavailable.
pub fn build_hist_index(root: &Path, hist_path: &Path) {
    use crate::graph::FxHashMap;
    if !root.join(".git").exists() {
        return;
    }
    let out = match std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["log", "-n", "500", "--name-only", "--pretty=format:__Z__%s"])
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        _ => return,
    };
    let text = String::from_utf8_lossy(&out);
    let mut co: FxHashMap<(String, String), f32> = FxHashMap::default();
    let mut msg_toks: FxHashMap<String, FxHashMap<String, f32>> = FxHashMap::default();

    let flush_commit =
        |commit_idx: usize,
         subj: &str,
         files: &[String],
         co: &mut FxHashMap<(String, String), f32>,
         msg_toks: &mut FxHashMap<String, FxHashMap<String, f32>>| {
            if files.is_empty() || files.len() > 20 {
                return;
            }
            // H166 (Repo Memory, ICLR 2026): exponential recency decay + bug-fix churn multiplier.
            let recency = (-(commit_idx as f32) / 250.0).exp();
            let subj_low = subj.to_ascii_lowercase();
            let is_fix = subj_low.contains("fix")
                || subj_low.contains("bug")
                || subj_low.contains("regression")
                || subj_low.contains("crash")
                || subj_low.contains("error")
                || subj_low.contains("broken")
                || subj_low.contains("panic")
                || subj_low.contains("hotfix");
            let fix_mult = if is_fix { 1.6f32 } else { 1.0f32 };
            let cw = recency * fix_mult;
            let w = cw / (files.len() as f32).sqrt();
            for i in 0..files.len() {
                for j in (i + 1)..files.len() {
                    let (a, b) = if files[i] <= files[j] {
                        (files[i].as_str(), files[j].as_str())
                    } else {
                        (files[j].as_str(), files[i].as_str())
                    };
                    *co.entry((a.to_string(), b.to_string())).or_insert(0.0) += w;
                }
            }
            // H165: camelCase/snake_case aware semantic memory tokens from commit subjects (skip pure nums/hex hashes).
            let mut toks: Vec<String> = split_ident_tokens(subj)
                .into_iter()
                .filter(|t| {
                    t.len() >= 4
                        && !is_hist_stop(t)
                        && t.bytes().any(|b| b.is_ascii_alphabetic())
                        && !(t.len() >= 6 && t.bytes().all(|b| b.is_ascii_hexdigit()))
                })
                .collect();
            toks.sort();
            toks.dedup();
            if !toks.is_empty() {
                for f in files {
                    let entry = msg_toks.entry(f.clone()).or_default();
                    for t in &toks {
                        *entry.entry(t.clone()).or_insert(0.0) += cw;
                    }
                }
            }
        };

    let mut cur_subj = String::new();
    let mut cur_files: Vec<String> = Vec::new();
    let mut commit_idx = 0usize;
    for line in text.lines() {
        if let Some(s) = line.strip_prefix("__Z__") {
            flush_commit(commit_idx, &cur_subj, &cur_files, &mut co, &mut msg_toks);
            if !cur_subj.is_empty() {
                commit_idx += 1;
            }
            cur_subj = s.to_string();
            cur_files.clear();
        } else {
            let f = line.trim();
            if !f.is_empty() && !Graph::is_noise_path(f) && cur_files.len() <= 21 {
                cur_files.push(f.to_string());
            }
        }
    }
    flush_commit(commit_idx, &cur_subj, &cur_files, &mut co, &mut msg_toks);

    let mut co_vec: Vec<((String, String), f32)> =
        co.into_iter().filter(|(_, w)| *w >= 0.4).collect();
    co_vec.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    co_vec.truncate(200);

    let mut buf = String::new();
    for ((a, b), w) in co_vec {
        buf.push_str(&format!("CO\t{a}\t{b}\t{w:.3}\n"));
    }
    let mut files_sorted: Vec<(String, FxHashMap<String, f32>)> = msg_toks.into_iter().collect();
    files_sorted.sort_by(|a, b| a.0.cmp(&b.0));
    for (f, tm) in files_sorted {
        let mut tv: Vec<(String, f32)> = tm.into_iter().collect();
        tv.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        tv.truncate(15);
        if !tv.is_empty() {
            let joined: Vec<&str> = tv.iter().map(|(t, _)| t.as_str()).collect();
            buf.push_str(&format!("MSG\t{f}\t{}\n", joined.join(" ")));
        }
    }
    let _ = fs::write(hist_path, buf);
}

/// Query `idx.hist` for conservative co-change and commit-message boosts.
#[allow(dead_code)]
pub fn query_hist_boost(hist_path: &Path, query: &str, seeds: &[&str]) -> Vec<(String, f32)> {
    let Ok(raw) = fs::read_to_string(hist_path) else {
        return Vec::new();
    };
    query_hist_boost_str(&raw, query, seeds)
}

/// Zero-IO variant of `query_hist_boost` operating on an already-loaded `idx.hist` buffer.
pub fn query_hist_boost_str(raw: &str, query: &str, seeds: &[&str]) -> Vec<(String, f32)> {
    use crate::graph::FxHashMap;
    let q_toks: HashSet<String> = crate::dsl::split_ident_tokens(query)
        .into_iter()
        .filter(|t| t.len() >= 4 && !is_hist_stop(t))
        .collect();
    let mut boosts: FxHashMap<String, f32> = FxHashMap::default();
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("CO\t") {
            let mut p = rest.split('\t');
            let (Some(a), Some(b), Some(ws)) = (p.next(), p.next(), p.next()) else {
                continue;
            };
            let Ok(w) = ws.parse::<f32>() else { continue };
            let add = 0.03 * w.min(2.0);
            if seeds.contains(&a) {
                *boosts.entry(b.to_string()).or_insert(0.0) += add;
            }
            if seeds.contains(&b) {
                *boosts.entry(a.to_string()).or_insert(0.0) += add;
            }
        } else if let Some(rest) = line.strip_prefix("MSG\t") {
            if q_toks.is_empty() {
                continue;
            }
            let mut p = rest.split('\t');
            let (Some(f), Some(toks_s)) = (p.next(), p.next()) else {
                continue;
            };
            let hits = toks_s.split(' ').filter(|t| q_toks.contains(*t)).count();
            if hits > 0 {
                let add = (0.015 * hits as f32).min(0.06);
                *boosts.entry(f.to_string()).or_insert(0.0) += add;
            }
        }
    }
    boosts.into_iter().map(|(k, v)| (k, v.min(0.08))).collect()
}
