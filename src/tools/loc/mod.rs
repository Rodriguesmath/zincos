mod disk;
mod policy;
mod ram;

use disk::cmd_loc_inner;
pub use disk::cmd_loc_mem;
pub use ram::cmd_loc_ram;

use std::fs;
use std::path::Path;

/// Extract traceback file paths (Python `File "...", line N` & JS/TS `at fn (path:line:col)`)
/// with geometric decay favoring innermost repository frames.
pub(super) fn extract_traceback_frames(goal: &str) -> Vec<(String, f32)> {
    let mut frames: Vec<String> = Vec::new();
    for line in goal.lines() {
        let t = line.trim();
        // Python: File "path/to/file.py", line 123, in func
        if let Some(rest) = t.strip_prefix("File \"") {
            if let Some((path, _)) = rest.split_once('"') {
                let p = path.replace('\\', "/");
                if p.ends_with(".py")
                    && !p.contains("site-packages/")
                    && !p.contains("dist-packages/")
                    && !p.contains("/lib/python")
                    && !p.starts_with("<")
                {
                    frames.push(p);
                }
            }
        } else if t.starts_with("at ") && t.contains(':') {
            // JS/TS: at func (src/foo.ts:12:34) or at src/foo.ts:12:34
            // Rust backtrace: at ./src/foo.rs:45:9
            let inner = if let Some((_, rhs)) = t.rsplit_once('(') {
                rhs.trim_end_matches(')')
            } else {
                t.trim_start_matches("at ").trim()
            };
            if let Some((path, _)) = inner.split_once(':') {
                let p = path.trim_start_matches("./").replace('\\', "/");
                if ((p.ends_with(".ts")
                    || p.ends_with(".tsx")
                    || p.ends_with(".js")
                    || p.ends_with(".jsx"))
                    && !p.contains("node_modules/"))
                    || (p.ends_with(".rs")
                        && !p.contains("/rustc/")
                        && !p.contains(".cargo/registry/"))
                {
                    frames.push(p);
                }
            }
        } else if t.contains(".go:") || t.contains(".rs:") {
            // Go stack trace: `/path/file.go:123 +0x1a` or Rust panic: `panicked at src/foo.rs:45:9:`
            for tok in t.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '\'' | '"')) {
                if let Some((path, rest)) = tok.split_once(':') {
                    let has_line = rest.bytes().next().is_some_and(|b| b.is_ascii_digit());
                    if !has_line {
                        continue;
                    }
                    let p = path.trim_start_matches("./").replace('\\', "/");
                    let is_go_frame =
                        p.ends_with(".go") && !p.contains("/go/src/") && !p.contains("/pkg/mod/");
                    let is_rs_frame = p.ends_with(".rs")
                        && !p.contains("/rustc/")
                        && !p.contains(".cargo/registry/");
                    if is_go_frame || is_rs_frame {
                        frames.push(p);
                    }
                }
            }
        }
    }
    // Innermost frames (end of traceback) get highest weight (geometric decay 0.72)
    let mut out = Vec::new();
    for (idx, p) in frames.into_iter().rev().enumerate() {
        let w = 0.030 * 0.72f32.powi(idx.min(6) as i32);
        out.push((p.to_lowercase(), w));
    }
    out
}

/// Measure fraction of code-like tokens (snake_case, CamelCase, paths, CLI flags) in query.
pub(super) fn code_token_density(goal: &str) -> f32 {
    let mut total = 0usize;
    let mut codey = 0usize;
    for raw in goal.split(|c: char| c.is_whitespace() || "`'\"(),;:[]{}<>".contains(c)) {
        if raw.len() < 3 {
            continue;
        }
        total += 1;
        let has_upper_mid = raw.chars().skip(1).any(|c| c.is_ascii_uppercase());
        if raw.contains('_')
            || raw.contains('/')
            || raw.starts_with("--")
            || has_upper_mid
            || raw.contains('.')
        {
            codey += 1;
        }
    }
    if total == 0 {
        0.5
    } else {
        codey as f32 / total as f32
    }
}

/// Extract lowercase literal filename/path hints from a goal/issue text.
pub(super) fn literal_hints(goal: &str) -> Vec<String> {
    let mut hints = Vec::new();
    for raw in goal.split(|c: char| c.is_whitespace() || "`'\"(),;:[]{}<>".contains(c)) {
        let tok = raw.trim_matches(|c: char| c == '.' || c == '#');
        if tok.len() < 4 {
            continue;
        }
        let low = tok.to_lowercase();
        if low.contains('/')
            || low.ends_with(".py")
            || low.ends_with(".rs")
            || low.ends_with(".ts")
            || low.ends_with(".tsx")
            || low.ends_with(".js")
            || low.ends_with(".jsx")
            || low.ends_with(".go")
            || low.ends_with(".java")
            || low.contains('_')
        {
            hints.push(low);
        } else if low.contains('-') && low.len() >= 6 && !low.starts_with('-') {
            // Map CLI flags / event names `ignore-paths` -> `ignore_paths`
            let sn = low.replace('-', "_");
            hints.push(sn);
        } else if tok.chars().all(|c| c.is_ascii_alphanumeric()) && tok.len() >= 5 {
            hints.push(low);
        }
    }
    hints.sort();
    hints.dedup();
    hints
}

/// Compact head probe (DQP consensus): first 24 word tokens (>=3 chars, ASCII)
/// of the goal's head (600 chars) — mirrors the curated short-query protocol.
pub fn head_probe(goal: &str) -> String {
    let head_end = {
        let mut c = goal.len().min(600);
        while c > 0 && !goal.is_char_boundary(c) {
            c -= 1;
        }
        c
    };
    let head = &goal[..head_end];
    let b = head.as_bytes();
    let mut out = String::new();
    let mut i = 0;
    let mut count = 0;
    while i < b.len() && count < 24 {
        // token start: [A-Za-z_]
        if b[i].is_ascii_alphabetic() || b[i] == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            if i - start >= 3 {
                if count > 0 {
                    out.push(' ');
                }
                out.push_str(&head[start..i]);
                count += 1;
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Fast-path BM25 over `FastLocGraph` SoA byte slices (zero-String-alloc on 40k+ nodes).
pub(super) fn bm25_fast_loc(fg: &crate::graph::FastLocGraph<'_>, goal: &str) -> Vec<f32> {
    let q_toks: Vec<String> = crate::dsl::split_ident_tokens(goal)
        .into_iter()
        .filter(|t| t.len() >= 2 && !crate::dsl::is_q_stop(t.as_str()))
        .collect();
    let n = fg.n_nodes();
    let mut scores = vec![0.0f32; n];
    if q_toks.is_empty() || n == 0 {
        return scores;
    }
    let q_set: std::collections::HashSet<&str> = q_toks.iter().map(String::as_str).collect();
    let q_bytes: Vec<(&[u8], u8, u8)> = q_set
        .iter()
        .map(|s| {
            let b = s.as_bytes();
            (b, b[0].to_ascii_lowercase(), b[0].to_ascii_uppercase())
        })
        .collect();
    #[inline]
    fn contains_ci_b(hay: &[u8], needle: &[u8], lo: u8, up: u8) -> bool {
        let nl = needle.len();
        if nl > hay.len() {
            return false;
        }
        let end = hay.len() - nl + 1;
        let rest = &needle[1..];
        for i in 0..end {
            let c = hay[i];
            if (c == lo || c == up) && hay[i + 1..i + nl].eq_ignore_ascii_case(rest) {
                return true;
            }
        }
        false
    }

    let mut matching: Vec<(usize, Vec<String>)> = Vec::with_capacity(64);
    let mut total_len = 0usize;
    let mut df: crate::graph::FxHashMap<String, usize> = crate::graph::FxHashMap::default();
    for i in 0..n {
        let is_file = fg.kinds[i] == b'F';
        let nb = fg.names[i];
        let pid = fg.path_ids[i] as usize;
        let pb = fg.paths[pid].as_bytes();
        let maybe_hit = q_bytes.iter().any(|&(qb, lo, up)| {
            contains_ci_b(nb, qb, lo, up) || (is_file && contains_ci_b(pb, qb, lo, up))
        });
        if !maybe_hit {
            total_len +=
                (nb.len() / 6).max(1) * 2 + if is_file { (pb.len() / 6).max(1) } else { 0 };
            continue;
        }
        let n_str = std::str::from_utf8(nb).unwrap_or("");
        let mut toks = crate::dsl::split_ident_tokens(n_str);
        if is_file
            && (n_str.eq_ignore_ascii_case("__init__")
                || n_str.eq_ignore_ascii_case("index")
                || n_str.eq_ignore_ascii_case("mod"))
        {
            let p_str = fg.paths[pid];
            if let Some((parent, _)) = p_str.rsplit_once('/') {
                let dir_name = parent.rsplit('/').next().unwrap_or(parent);
                toks.extend(crate::dsl::split_ident_tokens(dir_name));
            }
        }
        toks.extend(toks.clone());
        if is_file {
            toks.extend(crate::dsl::split_ident_tokens(fg.paths[pid]));
        }
        total_len += toks.len();
        let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for t in &toks {
            if q_set.contains(t.as_str()) && seen.insert(t.as_str()) {
                *df.entry(t.clone()).or_insert(0) += 1;
            }
        }
        matching.push((i, toks));
    }
    let avgdl = (total_len as f32 / n as f32).max(1.0);
    let k1 = 1.2f32;
    let b = 0.75f32;
    for (idx, toks) in &matching {
        let dl = toks.len() as f32;
        let mut s = 0.0f32;
        for qt in &q_toks {
            let tf = toks.iter().filter(|t| *t == qt).count() as f32;
            if tf == 0.0 {
                continue;
            }
            let df_t = *df.get(qt).unwrap_or(&0) as f32;
            let idf = ((n as f32 - df_t + 0.5) / (df_t + 0.5) + 1.0).ln();
            s += idf * (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / avgdl));
        }
        scores[*idx] = s;
    }
    scores
}

/// `zincos loc "<goal>" [-i idx] [-n limit] [--coarse]` — Agentless + LocAgent + SWE-Fixer + SubgraphRAG + RRF(BM25F).
/// Options for `cmd_loc` (cascade experiment).
#[derive(Default, Clone)]
pub struct LocOpts {
    /// Print intrinsic confidence signals (`zconf=<top>:<peak>:<share>:<near>`).
    pub conf: bool,
    /// Cascade: expand list to this K2 when confidence is below `cascade_thresh`.
    pub cascade: Option<usize>,
    /// Optional override for cascade confidence threshold (default 0.96).
    pub casc_thresh: Option<f32>,
    /// H128: optional session state file of already-seen paths to omit from output.
    pub seen_path: Option<std::path::PathBuf>,
    /// Exact symbol name match mode: boost matching symbol definitions (even in noise/test paths) and relax cutoff.
    pub exact: bool,
    /// Append `\t<score>` to each path in coarse mode. Off by default: the score is
    /// an internal unit, and only its margin between neighbours is meaningful.
    pub scores: bool,
}

/// The calibrated hit rate of a candidate list, for machine callers.
///
/// `-- low conf (top=.. p=..)` is the only place the text answer carries the estimate,
/// and that line is precisely what `--json` drops: a JSON reader got `low_conf: booleano`
/// where the text reader got a probability. Same function, same fit, one caller.
pub fn confidence_estimate(top_score: f32, peak_ratio: f32) -> f32 {
    policy::anchor_confidence(top_score, peak_ratio)
}

/// The calibrated hit rate of an answer that already carries `\t<score>` per line.
///
/// The daemon answers with the raw text, so both surfaces read the estimate from the same
/// place instead of one of them leaving it to the caller.
pub fn confidence_from_answer(out: &str) -> Option<f32> {
    let mut numbers = out.lines().map(str::trim).filter_map(|l| {
        if l.is_empty() || l.starts_with("zconf=") || l.starts_with("-- ") {
            return None;
        }
        l.split_once('\t')
            .and_then(|(_, s)| s.trim().parse::<f32>().ok())
    });
    let top = numbers.next()?;
    // A single score has no margin, and the fit's margin term saturates: `-n 1` would
    // report `p=1.0000` off a list the caller deliberately truncated. No margin is "no
    // estimate", which is the one answer worse to get wrong than to omit.
    let second = numbers.next()?;
    (second > 0.0).then(|| confidence_estimate(top, top / second))
}

/// The machine-readable `loc` answer: ranked paths, the symbols each one defines, their
/// scores, the calibrated hit rate, and whether the low-confidence marker fired.
///
/// Both backends write `<path> -> <symbols>\t<score>` when scores are asked for, so this
/// parses one shape and not two. `symbols` is `null` when the answer came from the coarse
/// backend, which never computes them: a caller that receives `null` knows the surface it
/// used, where `[]` would have looked like "this file defines nothing".
pub fn loc_json(query: &str, out: &str) -> String {
    let mut items: Vec<String> = Vec::new();
    let mut syms_out: Vec<String> = Vec::new();
    let mut scored: Vec<String> = Vec::new();
    for line in out.lines().map(str::trim).filter(|l| {
        !l.is_empty() && *l != "0hit" && !l.starts_with("zconf=") && !l.starts_with("-- ")
    }) {
        let (head, score) = line.split_once('\t').unwrap_or((line, ""));
        let (path, syms) = match head.split_once(" -> ") {
            Some((p, s)) => (p, s),
            None => (head, ""),
        };
        items.push(format!("\"{}\"", crate::cli::args::json_esc(path)));
        if syms.is_empty() {
            syms_out.push("[]".to_string());
        } else {
            let quoted: Vec<String> = syms
                .split(',')
                .filter(|s| !s.trim().is_empty())
                .map(|s| format!("\"{}\"", crate::cli::args::json_esc(s.trim())))
                .collect();
            syms_out.push(format!("[{}]", quoted.join(",")));
        }
        scored.push(match score.trim().parse::<f32>() {
            Ok(_) => score.trim().to_string(),
            Err(_) => "null".to_string(),
        });
    }
    // `null` for an empty list makes a strict client special-case a type it declared as an
    // array; `[]` says the same thing without breaking iteration.
    let symbols = if items.is_empty() {
        "[]".to_string()
    } else {
        format!("[{}]", syms_out.join(","))
    };
    let top_score = out
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("zconf=") && !l.starts_with("-- "))
        .find_map(|l| {
            l.split_once('\t')
                .and_then(|(_, s)| s.trim().parse::<f32>().ok())
        });
    let p = match confidence_from_answer(out) {
        Some(p) => format!("{p:.4}"),
        None => "null".to_string(),
    };
    // `--json` now answers from the same backend a person reads, so the marker is usually
    // present; the score rule stays for the answers that carry no marker.
    let low = out.contains("-- low conf") || top_score.is_some_and(|t| t < policy::CASCADE_THRESH);
    // An empty result is where a caller most needs advice and where the text answer's
    // `-- ` line used to be the only route to it.
    // The advice is the difference between a flag and a next step. A JSON caller that gets
    // `low_conf: true` and nothing else has to know what low confidence implies; the text
    // answer already says it in words.
    let hint = if items.is_empty() {
        format!(
            ",\"hint\":\"{}\"",
            crate::cli::args::json_esc(ZERO_HIT_HINT)
        )
    } else if low && !out.contains("0 term match") {
        format!(
            ",\"hint\":\"{}\"",
            crate::cli::args::json_esc(LOW_CONF_HINT)
        )
    } else {
        String::new()
    };
    // A field a caller cannot use is worse than a field that is not there: `scores` used
    // to arrive as ten nulls and `p: null` next to `low_conf: false`, which reads as a
    // measured answer with no confidence rather than as an answer with no measurement.
    // The MCP surface renders no scores at all, so it was always that case.
    let scores_part = if scored.iter().any(|s| s != "null") {
        format!(",\"scores\":[{}]", scored.join(","))
    } else {
        String::new()
    };
    let has_marker = out.contains("-- low conf");
    let conf_part = if p == "null" {
        // No number, but the marker itself is evidence of a low-confidence answer.
        if has_marker {
            ",\"low_conf\":true".to_string()
        } else {
            String::new()
        }
    } else {
        format!(",\"p\":{p},\"low_conf\":{low}")
    };
    format!(
        "{{\"query\":\"{}\",\"results\":[{}],\"symbols\":{symbols}{scores_part}{conf_part}{hint}}}",
        crate::cli::args::json_esc(query),
        items.join(",")
    )
}

/// Guidance appended to a bare `0hit` answer, defined once so the CLI, the
/// daemon and MCP cannot drift on it. A bare `0hit` reads as "the code does not
/// exist"; the hint names the next step instead.
pub fn with_zero_hit_hint(out: String, goal: &str) -> String {
    // `brief` and `ctx` wrap the loc answer in their own sections, so the marker is the last
    // line of a longer text rather than the whole answer.
    let last_is_hit = out
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .is_some_and(|l| l.trim() == "0hit");
    if !last_is_hit {
        return out;
    }
    match grep_pattern(goal) {
        Some(pat) => format!("{out}-- {pat}\n"),
        None => format!("{out}-- {ZERO_HIT_HINT}\n"),
    }
}

/// The next command, built from the words of the question that were specific enough to try.
///
/// `0hit` is the one answer that must not dead-end: the caller asked about behaviour and the
/// index holds names, so the words it used are the best pattern it has.
fn grep_pattern(goal: &str) -> Option<String> {
    let words = crate::dsl::split_ident_tokens(goal);
    let mut toks: Vec<&str> = words
        .iter()
        .map(String::as_str)
        .filter(|t| t.len() >= 4 && !crate::dsl::is_q_stop(t))
        .collect();
    toks.sort_by_key(|t| std::cmp::Reverse(t.len()));
    toks.dedup();
    if toks.is_empty() {
        return None;
    }
    toks.truncate(3);
    Some(format!(
        "no term matched the index; text: zincos g \"{}\"",
        toks.join("|")
    ))
}

/// The spelling of a path that a caller can paste back into the next command.
///
/// `LOC:` addresses files repo-relative (`sympy/simplify/cse_main.py`), so the `SLICE` and
/// `SIG` banners must use that same spelling. They printed the absolute path they were
/// handed, which meant one answer carried two names for one file and the usable one was
/// the shorter: a model had to strip a workspace prefix before it could ask for the symbol
/// it had just been shown. Relative to the current directory when the file is under it,
/// absolute otherwise, so nothing is lost when the index sits outside the tree.
pub fn display_path(p: &Path) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|d| p.strip_prefix(&d).ok().map(|r| r.display().to_string()))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| p.display().to_string())
}

/// What to do when nothing matched, named once so the text answer, the JSON answer and the
/// daemon cannot drift on it. `--json` drops every `-- ` line, which left a JSON caller
/// with `"results": []` and no next step -- the same silence the hint exists to break.
pub const ZERO_HIT_HINT: &str = "no term matched the index; try `zincos g \"<pattern>\"`";

/// What a JSON caller is told when the answer is low confidence: the same advice the text
/// answer gives, so `low_conf: true` is not a flag without a consequence.
pub const LOW_CONF_HINT: &str =
    "low confidence: read the whole list before grep -- ranks 2-10 hold the edit 2.4x more often than rank 1";

pub fn cmd_loc(
    goal: &str,
    idx_path: &Path,
    limit: usize,
    coarse: bool,
    opts: &LocOpts,
) -> Result<String, String> {
    // Nível 2: if a live `zincos serve` Unix socket exists for standard queries, answer from RAM (~0.4ms).
    #[cfg(unix)]
    if opts.cascade.is_none()
        && opts.casc_thresh.is_none()
        && opts.seen_path.is_none()
        && !opts.exact
    {
        if let Some(hit) = crate::serve::try_query_daemon(idx_path, goal, limit, coarse, opts.conf)
        {
            return Ok(hit);
        }
    }
    // Nível 1 + Nível 3: single-open read-only `mmap` over `ZBND1` bundle when present.
    let bnd_path = crate::serve::bundle_path_for(idx_path);
    if bnd_path.is_file() {
        if let Ok(mb) = crate::serve::MappedBuf::open_ro(&bnd_path) {
            if let Some(sp) = crate::serve::parse_bundle_spans(mb.as_slice()) {
                let all = mb.as_slice();
                let raw_idx = &all[sp.idx.0..sp.idx.1];
                let inv = &all[sp.inv.0..sp.inv.1];
                let ninv = &all[sp.ninv.0..sp.ninv.1];
                let hist_s = std::str::from_utf8(&all[sp.hist.0..sp.hist.1]).unwrap_or("");
                return cmd_loc_inner(
                    goal,
                    idx_path,
                    raw_idx,
                    if inv.is_empty() { None } else { Some(inv) },
                    if ninv.is_empty() { None } else { Some(ninv) },
                    if hist_s.is_empty() {
                        None
                    } else {
                        Some(hist_s)
                    },
                    limit,
                    coarse,
                    opts,
                );
            }
        }
    }
    let raw_idx = fs::read(idx_path).map_err(|e| crate::tools::index_load_error(idx_path, &e))?;
    let inv_path = std::path::PathBuf::from(format!("{}.inv", idx_path.display()));
    let inv_data = fs::read(&inv_path).ok();
    let ninv_path = std::path::PathBuf::from(format!("{}.ninv", idx_path.display()));
    let ninv_data = fs::read(&ninv_path).ok();
    let hist_path = std::path::PathBuf::from(format!("{}.hist", idx_path.display()));
    let hist_data = fs::read_to_string(&hist_path).ok();
    cmd_loc_inner(
        goal,
        idx_path,
        &raw_idx,
        inv_data.as_deref(),
        ninv_data.as_deref(),
        hist_data.as_deref(),
        limit,
        coarse,
        opts,
    )
}

/// Zero-alloc RAM-resident query scratch arena used by `RamIndex` (`zincos serve`).
pub struct RamScratch {
    pub ppr: crate::graph::PprScratch,
    pub bm_scores: Vec<f32>,
    pub bm_touched: Vec<usize>,
    pub p_ppr: Vec<f32>,
    pub p_b1: Vec<f32>,
    pub p_b2: Vec<f32>,
    pub p_b3: Vec<f32>,
    pub p_bm25: Vec<f32>,
    pub low_buf: Vec<u8>,
}

impl RamScratch {
    pub fn new(n_nodes: usize, n_paths: usize, n_files: usize) -> Self {
        Self {
            ppr: crate::graph::PprScratch::new(n_nodes),
            bm_scores: vec![0.0f32; n_files],
            bm_touched: Vec::with_capacity(n_files.min(2048)),
            p_ppr: vec![0.0f32; n_paths],
            p_b1: vec![0.0f32; n_paths],
            p_b2: vec![0.0f32; n_paths],
            p_b3: vec![0.0f32; n_paths],
            p_bm25: vec![0.0f32; n_paths],
            low_buf: Vec::with_capacity(128),
        }
    }
}

pub(super) fn has_test_intent(goal: &str) -> bool {
    let low = goal.to_ascii_lowercase();
    if low.contains("_test") || low.contains("test_") {
        return true;
    }
    low.split(|c: char| !c.is_ascii_alphanumeric()).any(|tok| {
        matches!(
            tok,
            "test"
                | "tests"
                | "spec"
                | "specs"
                | "fixture"
                | "fixtures"
                | "conftest"
                | "mock"
                | "mocks"
                | "assert"
                | "pytest"
                | "unittest"
        )
    })
}
