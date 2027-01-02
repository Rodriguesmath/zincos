use crate::tools;
use crate::{default_build_idx, default_read_idx};
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) fn parse_build_args(rest: &[String]) -> Result<(PathBuf, PathBuf, bool), String> {
    const USAGE: &str = "usage: zincos b [dir] [-o idx] [-f|--force]";
    let mut root = PathBuf::from(".");
    let mut explicit_out: Option<PathBuf> = None;
    let mut force = false;
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if a == "-o" {
            let val = rest
                .get(i + 1)
                .ok_or_else(|| format!("missing value for -o; {USAGE}"))?;
            explicit_out = Some(PathBuf::from(val));
            i += 2;
        } else if a == "-f" || a == "--force" {
            force = true;
            i += 1;
        } else if a.starts_with('-') && a.len() > 1 {
            return Err(format!("unknown flag '{a}'; {USAGE}"));
        } else {
            root = PathBuf::from(a);
            i += 1;
        }
    }
    let out = explicit_out.unwrap_or_else(|| default_build_idx(&root));
    Ok((root, out, force))
}

/// `zincos g` argv: `[-l|-c|-w|-s|-E|--no-trunc] [-C n] [--glob p] <pat> [dir|file ...]`. Unknown flags are rejected.
pub(crate) fn parse_grep_args(
    rest: &[String],
) -> Result<(String, Vec<PathBuf>, tools::GrepOpts), String> {
    const USAGE: &str = "usage: zincos g [-l|-c|-w|-s|-E|--no-trunc] [-C n] [--glob pat] <pat> [dir|file ...]  (see `zincos g --help`)";
    let mut opts = tools::GrepOpts::default();
    let mut pos: Vec<&String> = Vec::new();
    let mut flags_done = false;
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if !flags_done && a == "--" {
            flags_done = true;
        } else if !flags_done && a == "-l" {
            opts.files_only = true;
        } else if !flags_done && a == "-c" {
            opts.count_only = true;
        } else if !flags_done && a == "-w" {
            opts.word = true;
        } else if !flags_done && a == "-s" {
            opts.case_sensitive = true;
        } else if !flags_done && (a == "-a" || a == "--all") {
            opts.all_hits = true;
        } else if !flags_done && a == "--no-trunc" {
            opts.no_trunc = true;
        } else if !flags_done && (a == "-E" || a == "--regex") {
            opts.regex = true;
        } else if !flags_done && a == "-i" {
            return Err(format!("unknown flag '-i' (case-insensitive is already default; grep does not use -i <idx>); {USAGE}"));
        } else if !flags_done
            && matches!(
                a.as_str(),
                "--ignore-case"
                    | "-n"
                    | "--line-number"
                    | "-r"
                    | "-R"
                    | "--recursive"
                    | "-rn"
                    | "-nr"
                    | "-H"
                    | "--with-filename"
            )
        {
            // No-op compatibility with rg/grep muscle memory (line numbers & recursion are always on).
        } else if !flags_done && a == "--code" {
            opts.code_only = true;
        } else if !flags_done && a == "--hidden" {
            opts.hidden = true;
        } else if !flags_done && a == "--rank" {
            opts.rank = true;
        } else if !flags_done && (a == "-m" || a == "--per-file") {
            let n = rest
                .get(i + 1)
                .ok_or_else(|| format!("missing value for {a}; {USAGE}"))?;
            let val: usize = n
                .parse()
                .map_err(|_| format!("invalid {a} value '{n}'; {USAGE}"))?;
            opts.per_file = val.min(100);
            i += 1;
        } else if !flags_done && a == "-C" {
            let n = rest
                .get(i + 1)
                .ok_or_else(|| format!("missing value for -C; {USAGE}"))?;
            let val: usize = n
                .parse()
                .map_err(|_| format!("invalid -C value '{n}'; {USAGE}"))?;
            opts.context = val.min(5);
            i += 1;
        } else if !flags_done && a == "--glob" {
            let pat = rest
                .get(i + 1)
                .ok_or_else(|| format!("missing value for --glob; {USAGE}"))?;
            opts.globs.push(pat.clone());
            i += 1;
        } else if !flags_done && a.starts_with('-') && a.len() > 1 {
            return Err(format!("unknown flag '{a}'; {USAGE}"));
        } else {
            pos.push(a);
        }
        i += 1;
    }
    if opts.files_only && opts.count_only {
        return Err(format!(
            "mutually exclusive flags '-l' and '-c' cannot be combined; {USAGE}"
        ));
    }
    match pos.as_slice() {
        [] => Err(USAGE.to_string()),
        [p] => Ok(((*p).clone(), vec![PathBuf::from(".")], opts)),
        [p, rest_paths @ ..] => {
            let roots = rest_paths
                .iter()
                .map(|d| PathBuf::from(d.as_str()))
                .collect();
            Ok(((*p).clone(), roots, opts))
        }
    }
}

#[allow(clippy::type_complexity)]
pub(crate) fn parse_extract_args(
    rest: &[String],
) -> Result<
    (
        Vec<String>,
        PathBuf,
        bool,
        bool,
        bool,
        Option<String>,
        Option<String>,
    ),
    String,
> {
    const USAGE: &str = "usage: zincos x <id|file:a-b|file:sym> [spec2 ...] [--file <path> --sym <sel>] [--lean] [--slice <var>] [--hint <goal>] [--deps]";
    let mut specs: Vec<String> = Vec::new();
    let mut idx: Option<PathBuf> = None;
    let mut lean = false;
    let mut want_deps = false;
    let mut use_seen = false;
    let mut slice_var: Option<String> = None;
    let mut hint: Option<String> = None;
    let mut explicit_file: Option<String> = None;
    let mut explicit_sym: Option<String> = None;
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        match a.as_str() {
            "--lean" | "-l" => lean = true,
            "--deps" => want_deps = true,
            "--seen" => use_seen = true,
            "-i" => {
                let v = rest
                    .get(i + 1)
                    .ok_or_else(|| format!("missing value for -i; {USAGE}"))?;
                idx = Some(PathBuf::from(v));
                i += 1;
            }
            "--slice" => {
                let v = rest
                    .get(i + 1)
                    .ok_or_else(|| format!("missing value for --slice; {USAGE}"))?;
                slice_var = Some(v.clone());
                i += 1;
            }
            "--hint" => {
                let v = rest
                    .get(i + 1)
                    .ok_or_else(|| format!("missing value for --hint; {USAGE}"))?;
                hint = Some(v.clone());
                i += 1;
            }
            "--file" => {
                let v = rest
                    .get(i + 1)
                    .ok_or_else(|| format!("missing value for --file; {USAGE}"))?;
                explicit_file = Some(v.clone());
                i += 1;
            }
            "--sym" | "--line" => {
                let v = rest
                    .get(i + 1)
                    .ok_or_else(|| format!("missing value for {a}; {USAGE}"))?;
                explicit_sym = Some(v.clone());
                i += 1;
            }
            _ => specs.push(a.clone()),
        }
        i += 1;
    }
    match (explicit_file, explicit_sym) {
        (Some(f), Some(s)) => specs.push(tools::escape_target_spec(&f, &s)),
        (Some(_), None) | (None, Some(_)) => {
            return Err(format!("--file requires --sym (or --line); {USAGE}"));
        }
        (None, None) => {}
    }
    if specs.is_empty() {
        return Err(USAGE.to_string());
    }
    Ok((
        specs,
        idx.unwrap_or_else(default_read_idx),
        lean,
        want_deps,
        use_seen,
        slice_var,
        hint,
    ))
}

pub(crate) fn find_flag<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].as_str())
}

/// Reject a flag the command does not read.
///
/// `brief` and `ctx` ignored every unknown flag -- `--budget` was the one that cost a
/// caller its budget, but `--n 3` and `--concise` were just as silent -- while `loc` had
/// always answered a typo with its usage line. A flag that parses and does nothing is
/// worse than one that fails, because the answer that comes back looks like compliance.
pub(crate) fn reject_unknown_flags(
    args: &[String],
    valued: &[&str],
    bare: &[&str],
    usage: &str,
) -> Result<(), String> {
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if valued.contains(&a) {
            i += 2;
            continue;
        }
        if bare.contains(&a) || !a.starts_with('-') || a.len() < 2 {
            i += 1;
            continue;
        }
        return Err(format!("unknown flag '{a}'; {usage}"));
    }
    Ok(())
}

/// `-i <idx>`, else a leading positional path, else the default location.
///
/// `zincos mcp /tmp/x.idx` and `zincos serve /tmp/x.idx` started on the default index
/// without a word, which is the worst kind of wrong: the server runs, answers, and every
/// answer describes a tree the caller did not name. `-i` still wins, and the positional is
/// read only as the *first* argument after the subcommand, so a value belonging to a later
/// flag (`serve --batch cases.jsonl`) can never be mistaken for an index.
pub(crate) fn idx_path_arg(rest: &[String]) -> PathBuf {
    if let Some(p) = find_flag(rest, "-i") {
        return PathBuf::from(p);
    }
    match rest.first() {
        Some(a) if !a.starts_with('-') => PathBuf::from(a),
        _ => default_read_idx(),
    }
}

/// `-b` is the shorthand; `budget` is the name the MCP schemas publish, so a caller that
/// learned the tool through MCP types `--budget` and used to get the default in silence.
pub(crate) fn find_budget(args: &[String]) -> Option<usize> {
    find_flag(args, "-b")
        .or_else(|| find_flag(args, "--budget"))
        .and_then(|s| s.parse::<usize>().ok())
}

pub(crate) fn parse_positional_arg<'a>(
    rest: &'a [String],
    value_flags: &[&str],
) -> Option<&'a str> {
    let mut i = 0;
    while i < rest.len() {
        let a = rest[i].as_str();
        if value_flags.contains(&a) {
            i += 2;
        } else if a.starts_with('-') && a.len() > 1 {
            i += 1;
        } else {
            return Some(a);
        }
    }
    None
}

#[cfg(test)]
pub(crate) fn infer_repo_root(idx_path: &Path) -> PathBuf {
    crate::security::infer_repo_root_or_cwd(idx_path)
}

pub(crate) fn read_hist(idx: &Path) -> Option<String> {
    fs::read_to_string(format!("{}.hist", idx.display()))
        .ok()
        .filter(|s| !s.is_empty())
}

pub(crate) fn json_esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}
