mod cli;
mod dsl;
mod graph;
mod grep;
mod intel;
mod json;
mod planner;
mod predict;
#[cfg(test)]
mod robustness;
mod scan;
mod security;
mod semantic;
mod serve;
mod session;
mod tools;

use cli::*;
use graph::Graph;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

const DEFAULT_IDX: &str = ".zincos/idx";
const GIT_IDX: &str = ".git/zincos/idx";
pub(crate) const INDEX_SCHEMA_VER: &str = concat!("v", env!("CARGO_PKG_VERSION"));

#[cfg(unix)]
fn restore_sigpipe() {
    extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }
    // SIGPIPE = 13, SIG_DFL = 0: exit silently instead of panicking on BrokenPipe (`| head`).
    unsafe {
        signal(13, 0);
    }
}

pub(crate) fn default_build_idx(root: &Path) -> PathBuf {
    if root.join(".git").is_dir() {
        root.join(GIT_IDX)
    } else {
        root.join(DEFAULT_IDX)
    }
}

/// Build the default index on first use when the tree is a git repository.
///
/// The MCP server already does this (`ensure_mcp_idx`), so a model that talks to the tool
/// through MCP never sees `no index`, while the same model on the CLI spends two turns on
/// `E:load: no index ... run zincos b .` before it can ask its question. The build is
/// incremental and measured in hundreds of milliseconds, and it only happens for the default
/// path: an explicit `-i /tmp/x.idx` that does not exist is the caller's business.
fn autobuild_default_idx(idx: &Path) {
    if idx.exists() || idx != default_read_idx() {
        return;
    }
    let root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    if !root.join(".git").exists() {
        return;
    }
    if let Some(parent) = idx.parent() {
        if fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    let inv = PathBuf::from(format!("{}.inv", idx.display()));
    let t0 = std::time::Instant::now();
    let g = crate::scan::scan_dir_with_inv(&root, Some(&inv));
    if g.save(idx).is_ok() {
        eprintln!(
            "# built {} ({} files, {}ms)",
            idx.display(),
            g.files,
            t0.elapsed().as_millis()
        );
    }
}

pub(crate) fn default_read_idx() -> PathBuf {
    let git_idx = Path::new(GIT_IDX);
    if git_idx.is_file() {
        git_idx.to_path_buf()
    } else {
        PathBuf::from(DEFAULT_IDX)
    }
}

fn main() -> ExitCode {
    #[cfg(unix)]
    restore_sigpipe();
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        print_help();
        return ExitCode::SUCCESS;
    }

    let before_dashdash = match args[1..].iter().position(|a| a == "--") {
        Some(pos) => &args[1..1 + pos],
        None => &args[1..],
    };
    if before_dashdash.iter().any(|a| a == "-h" || a == "--help") {
        if let Some(help) = subcommand_help(&args[0]) {
            println!("{help}");
            return ExitCode::SUCCESS;
        }
    }

    match args[0].as_str() {
        "b" | "build" => {
            let (root, out_path, force) = match parse_build_args(&args[1..]) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("ERR: {e}");
                    return ExitCode::from(2);
                }
            };
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            if let Err(e) = security::validate_cli_path(&cwd, &root) {
                eprintln!("ERR: {e}");
                return ExitCode::from(2);
            }
            let t0 = Instant::now();
            let mt_path = PathBuf::from(format!("{}.mtimes", out_path.display()));
            let inv_path = PathBuf::from(format!("{}.inv", out_path.display()));
            let bnd_path = serve::bundle_path_for(&out_path);
            let cur_manifest = format!(
                "{}{}",
                security::format_mtimes_header(&root, INDEX_SCHEMA_VER),
                intel::compute_manifest(&root)
            );
            if !force
                && out_path.is_file()
                && mt_path.is_file()
                && inv_path.is_file()
                && bnd_path.is_file()
            {
                if let Ok(prev) = fs::read_to_string(&mt_path) {
                    if prev == cur_manifest {
                        if let Ok(g) = Graph::load(&out_path) {
                            let bytes = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
                            println!(
                                "UP2DATE N{} E{} F{} {}B {}ms",
                                g.nodes.len(),
                                g.edges.len(),
                                g.files,
                                bytes,
                                t0.elapsed().as_millis()
                            );
                            return ExitCode::SUCCESS;
                        }
                    }
                }
            }
            let g = scan::scan_dir_with_inv(&root, Some(&inv_path));
            // A tree with nothing in it is not a small index, it is the wrong tree: a bare
            // clone, an un-checked-out worktree, or a path that is not a checkout at all.
            // Writing an empty index made every later answer `0hit` with exit 0, and the
            // bundle written beside it loaded as `corrupt index`.
            if g.files == 0 {
                eprintln!(
                    "ERR: scanned {}: no source files found (0 files); nothing written. \
                     A bare clone or an un-checked-out directory looks like this.",
                    root.display()
                );
                let _ = fs::remove_file(&inv_path);
                return ExitCode::FAILURE;
            }
            if let Err(e) = g.save(&out_path) {
                eprintln!("E:save:{e}");
                return ExitCode::FAILURE;
            }
            let hist_path = PathBuf::from(format!("{}.hist", out_path.display()));
            intel::build_hist_index(&root, &hist_path);
            if let Err(e) = serve::write_bundle(&out_path) {
                let _ = fs::remove_file(serve::bundle_path_for(&out_path));
                eprintln!("W:bundle:{e}");
            }
            let _ = fs::write(&mt_path, cur_manifest);
            let bytes = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            println!(
                "N{} E{} F{} {}B {}ms",
                g.nodes.len(),
                g.edges.len(),
                g.files,
                bytes,
                t0.elapsed().as_millis()
            );
            ExitCode::SUCCESS
        }
        "q" | "query" => {
            if args.len() < 2 {
                eprintln!("E:missing query");
                return ExitCode::FAILURE;
            }
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            let expr = &args[1];
            let g = match Graph::load(&idx) {
                Ok(g) => g,
                Err(e) => {
                    eprintln!("E:{}", crate::tools::index_load_error(&idx, &e));
                    return ExitCode::FAILURE;
                }
            };
            match dsl::eval(&g, expr) {
                Ok(out) => {
                    print!("{out}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "m" | "map" => {
            let target = args
                .get(1)
                .filter(|s| !s.starts_with('-'))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            let limit = args
                .get(2)
                .filter(|s| !s.starts_with('-'))
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(60);
            let budget = find_budget(&args[1..]);
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            if let Err(e) = security::validate_cli_path(&cwd, &target) {
                eprintln!("E:{e}");
                return ExitCode::FAILURE;
            }
            match tools::cmd_map(&target, limit, budget) {
                Ok(out) => {
                    print!("{out}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "x" | "extract" => {
            let (specs, idx, lean, want_deps, use_seen, slice_var, hint) =
                match parse_extract_args(&args[1..]) {
                    Ok(v) => v,
                    Err(e) => {
                        eprintln!("E:{e}");
                        return ExitCode::FAILURE;
                    }
                };
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let mut failed = false;
            for (k, spec) in specs.iter().enumerate() {
                if let Ok(parsed) = tools::parse_target_spec(spec, Some(&cwd)) {
                    if let Err(e) = security::validate_cli_path(&cwd, Path::new(&parsed.path)) {
                        // A path that does not exist is not a containment failure: it may be
                        // a suffix of an indexed file (`cse_main.py`), which `cmd_extract`
                        // resolves and re-validates against the same boundary.
                        if !e.starts_with("path not found") {
                            eprintln!("E:{spec}: {e}");
                            failed = true;
                            continue;
                        }
                    }
                }
                match tools::cmd_extract(spec, &idx, lean, slice_var.as_deref(), hint.as_deref()) {
                    Ok(mut out) => {
                        if want_deps {
                            let parsed_file = tools::parse_target_spec(spec, None).ok();
                            let file_part = parsed_file
                                .as_ref()
                                .map(|p| p.path.as_str())
                                .unwrap_or(spec);
                            if let Some(d) = intel::deps_for_snippet(
                                Path::new(file_part),
                                Some(&out),
                                &idx,
                                8,
                                use_seen,
                            ) {
                                out.push_str(&d);
                            }
                        }
                        if k > 0 && !out.is_empty() {
                            println!();
                        }
                        print!("{out}");
                    }
                    Err(e) => {
                        eprintln!("E:{spec}: {e}");
                        failed = true;
                    }
                }
            }
            if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        "ctx" => {
            let from_stdin = args[1..].iter().any(|a| a == "--from-stdin");
            let task = if from_stdin {
                match intel::draft_query_from_stdin() {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!("E:{e}");
                        return ExitCode::FAILURE;
                    }
                }
            } else if args.len() >= 2 && !args[1].starts_with('-') {
                args[1].clone()
            } else {
                eprintln!("E:usage: zincos ctx \"<task>\" | --from-stdin [-i idx] [-b tokens]");
                return ExitCode::FAILURE;
            };
            if let Err(e) = reject_unknown_flags(
                &args[1..],
                &["-i", "-b", "--budget", "--depth", "--seen"],
                &["--from-stdin", "--json"],
                "usage: zincos ctx \"<task>\" | --from-stdin [-i idx] [-b tokens] [--depth n] [--seen file]",
            ) {
                eprintln!("E:{e}");
                return ExitCode::from(2);
            }
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            let budget = find_budget(&args[1..]).unwrap_or(400);
            // H138: progressive disclosure depth (1=paths, 2=signatures, 3=slices/default).
            let depth = find_flag(&args[1..], "--depth")
                .and_then(|s| s.parse::<u8>().ok())
                .unwrap_or(3);
            let seen_path = find_flag(&args[1..], "--seen").map(PathBuf::from);
            if depth == 1 {
                let opts = tools::LocOpts {
                    seen_path,
                    ..Default::default()
                };
                match tools::cmd_loc(&task, &idx, 10, true, &opts) {
                    Ok(out) => {
                        print!("{out}");
                        return ExitCode::SUCCESS;
                    }
                    Err(e) => {
                        eprintln!("E:{e}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            let eff_budget = if depth == 2 { budget.min(250) } else { budget };
            match intel::cmd_ctx(&task, &idx, eff_budget) {
                Ok(out) => {
                    let out = tools::with_zero_hit_hint(out, &task);
                    if let Some(ref sp) = seen_path {
                        let existing = fs::read_to_string(sp).unwrap_or_default();
                        let seen: std::collections::HashSet<&str> = existing
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty())
                            .collect();
                        for l in out.lines() {
                            let head = l.split(':').next().unwrap_or("").trim();
                            if !head.is_empty() && seen.contains(head) {
                                continue;
                            }
                            println!("{l}");
                        }
                    } else {
                        print!("{out}");
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "sim" => {
            if args.len() < 2 {
                eprintln!("E:usage: zincos sim <symbol_or_term> [-i idx] [-n limit]");
                return ExitCode::FAILURE;
            }
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            autobuild_default_idx(&idx);
            let limit = find_flag(&args[1..], "-n")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(8);
            match intel::cmd_sim(&args[1], &idx, limit) {
                Ok(out) => {
                    print!("{out}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "trace" => {
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            let input_file = args[1..]
                .iter()
                .find(|a| !a.starts_with('-') && Some(a.as_str()) != find_flag(&args[1..], "-i"))
                .map(String::as_str);
            match intel::cmd_trace(input_file, &idx) {
                Ok(out) => {
                    print!("{out}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "log" => {
            let max_lines = find_flag(&args[1..], "-n")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(80);
            let input_file = args[1..]
                .iter()
                .find(|a| !a.starts_with('-') && Some(a.as_str()) != find_flag(&args[1..], "-n"))
                .map(String::as_str);
            match intel::cmd_log(input_file, max_lines) {
                Ok(out) => {
                    print!("{out}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "sig" => {
            let budget_tok = find_budget(&args[1..]);
            let compact = args[1..].iter().any(|a| a == "--compact");
            let mut files: Vec<&str> = Vec::new();
            let mut i = 1;
            while i < args.len() {
                if args[i] == "-b" {
                    i += 2;
                    continue;
                }
                if args[i] == "--compact" {
                    i += 1;
                    continue;
                }
                if args[i].starts_with('-') && args[i].len() > 1 {
                    // `-i` is the reflex every other command rewards, and treating it as a
                    // file name answered `E:-i: path not found: -i`.
                    eprintln!(
                        "E:unknown flag '{}'; usage: zincos sig <file...> [-b tokens] [--compact] (-i belongs to loc, brief, ctx and x)",
                        args[i]
                    );
                    return ExitCode::FAILURE;
                }
                files.push(&args[i]);
                i += 1;
            }
            if files.is_empty() {
                eprintln!("E:usage: zincos sig <file...> [-b tokens] [--compact]");
                return ExitCode::FAILURE;
            }
            let budget_bytes = budget_tok.map(|t| t.saturating_mul(4));
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let mut used = 0usize;
            let mut skipped = 0usize;
            let mut failed = false;
            for f in files {
                if let Err(e) = security::validate_cli_path(&cwd, Path::new(f)) {
                    eprintln!("E:{f}: {e}");
                    failed = true;
                    continue;
                }
                match tools::cmd_sig_opts(Path::new(f), compact) {
                    Ok(out) => {
                        if let Some(max_b) = budget_bytes {
                            if used > 0 && used + out.len() > max_b {
                                skipped += 1;
                                continue;
                            }
                            if used == 0 && out.len() > max_b {
                                let cut: String = out.chars().take(max_b).collect();
                                print!("{cut}\n...[budget cut]\n");
                                used = max_b;
                                continue;
                            }
                        }
                        print!("{out}");
                        used += out.len();
                    }
                    Err(e) => {
                        eprintln!("E:{f}: {e}");
                        failed = true;
                    }
                }
            }
            if skipped > 0 {
                println!("...[+{skipped}f over -b budget]");
            }
            if failed {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        "loc" => {
            if args.len() < 2 {
                eprintln!("E:usage: zincos loc \"<goal>\" [-i idx] [-n limit] [--coarse]");
                return ExitCode::FAILURE;
            }
            // Reject unknown flags instead of silently ignoring them: a typo (`--cascad 50`) used to
            // degrade the query with no signal at all.
            const LOC_VALUE_FLAGS: &[&str] = &["-i", "-n", "--cascade", "--casc-thresh", "--seen"];
            const LOC_BOOL_FLAGS: &[&str] =
                &["--coarse", "--json", "--conf", "--exact", "--scores"];
            const LOC_USAGE: &str = "usage: zincos loc \"<goal>\" [-i idx] [-n limit] [--cascade n] [--casc-thresh f] [--seen p] [--coarse] [--conf] [--exact] [--scores] [--json]";
            let mut j = 2usize;
            while j < args.len() {
                let a = args[j].as_str();
                if LOC_VALUE_FLAGS.contains(&a) {
                    if args.get(j + 1).is_none() {
                        eprintln!("E:missing value for {a}; {LOC_USAGE}");
                        return ExitCode::FAILURE;
                    }
                    j += 2;
                } else if LOC_BOOL_FLAGS.contains(&a) {
                    j += 1;
                } else if a.starts_with('-') && a.len() > 1 {
                    eprintln!("E:unknown flag '{a}'; {LOC_USAGE}");
                    return ExitCode::FAILURE;
                } else {
                    // Extra positional args stay tolerated (pre-existing behaviour).
                    j += 1;
                }
            }
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            autobuild_default_idx(&idx);
            let limit = find_flag(&args[1..], "-n")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(8);
            let coarse = args[1..].iter().any(|a| a == "--coarse");
            let json = args[1..].iter().any(|a| a == "--json");
            let loc_opts = tools::LocOpts {
                conf: args[1..].iter().any(|a| a == "--conf"),
                cascade: find_flag(&args[1..], "--cascade").and_then(|s| s.parse::<usize>().ok()),
                casc_thresh: find_flag(&args[1..], "--casc-thresh")
                    .and_then(|s| s.parse::<f32>().ok()),
                seen_path: find_flag(&args[1..], "--seen").map(PathBuf::from),
                exact: args[1..].iter().any(|a| a == "--exact"),
                scores: args[1..].iter().any(|a| a == "--scores") || json,
            };
            match tools::cmd_loc(&args[1], &idx, limit, coarse, &loc_opts) {
                Ok(out) => {
                    if json {
                        println!("{}", tools::loc_json(&args[1], &out));
                    } else {
                        print!("{}", tools::with_zero_hit_hint(out, &args[1]));
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "impact" => {
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            let topo = args[1..].iter().any(|a| a == "--topo");
            let mut git_args = Vec::new();
            let mut i = 1;
            while i < args.len() {
                if args[i] == "-i" {
                    i += 2;
                    continue;
                }
                if args[i] == "--topo" {
                    i += 1;
                    continue;
                }
                git_args.push(args[i].clone());
                i += 1;
            }
            match tools::cmd_impact(&idx, &git_args, topo) {
                Ok(out) => {
                    print!("{out}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "f" | "find" => {
            let mut json = false;
            let mut opts = tools::FindOpts::default();
            let mut pos: Vec<&String> = Vec::new();
            let mut k = 1usize;
            while k < args.len() {
                let a = args[k].as_str();
                match a {
                    "--json" => json = true,
                    "--hidden" => opts.hidden = true,
                    "-a" | "--all" => opts.all = true,
                    "--glob" => {
                        k += 1;
                        let Some(pat) = args.get(k) else {
                            eprintln!("ERR: --glob requires a pattern argument");
                            return ExitCode::from(2);
                        };
                        opts.globs.push(pat.clone());
                    }
                    _ if a.starts_with("--glob=") => {
                        opts.globs.push(a["--glob=".len()..].to_string());
                    }
                    _ if a.starts_with('-') => {
                        eprintln!("ERR: unknown flag '{a}'. usage: zincos f [--json] [--hidden] [-a|--all] [--glob pat] [<pat>] [dir ...]");
                        return ExitCode::from(2);
                    }
                    _ => pos.push(&args[k]),
                }
                k += 1;
            }
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let (pat, targets): (&str, Vec<PathBuf>) = if pos.is_empty() {
                if opts.globs.is_empty() {
                    eprintln!("ERR: usage: zincos f [--json] [--hidden] [-a|--all] [--glob pat] [<pat>] [dir ...]  (case-insensitive, supports a|b)");
                    return ExitCode::from(2);
                }
                ("", vec![PathBuf::from(".")])
            } else if pos.len() == 1 && !opts.globs.is_empty() && cwd.join(pos[0]).is_dir() {
                ("", vec![PathBuf::from(pos[0])])
            } else if pos.len() > 1 {
                (
                    pos[0].as_str(),
                    pos[1..].iter().map(|p| PathBuf::from(*p)).collect(),
                )
            } else {
                (pos[0].as_str(), vec![PathBuf::from(".")])
            };
            let repo_root = match tools::resolve_search_repo_root(None, &cwd, &targets) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("ERR: {e}");
                    return ExitCode::from(2);
                }
            };
            match tools::cmd_find_in_repo_with_opts(&repo_root, &cwd, pat, &targets, &opts) {
                Ok(r) => {
                    if json {
                        let files: Vec<String> = r
                            .matches
                            .iter()
                            .map(|m| format!("\"{}\"", json_esc(&m.path)))
                            .collect();
                        println!("{{\"hits\":{},\"files\":[{}]}}", r.hits, files.join(","));
                    } else {
                        print!("{}", r.out);
                    }
                    if r.hits > 0 {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(1)
                    }
                }
                Err(e) => {
                    eprintln!("ERR: {e}");
                    ExitCode::from(2)
                }
            }
        }
        "g" | "grep" => {
            // rc: 0 = hits, 1 = no hits, 2 = error (bad usage / flag / path).
            let json = args[1..].iter().any(|a| a == "--json");
            let filtered: Vec<String> = args[1..]
                .iter()
                .filter(|a| *a != "--json")
                .cloned()
                .collect();
            match parse_grep_args(&filtered) {
                Err(e) => {
                    eprintln!("ERR: {e}");
                    ExitCode::from(2)
                }
                Ok((pat, roots, mut opts)) => {
                    opts.collect_matches = json;
                    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                    let repo_root = match tools::resolve_search_repo_root(None, &cwd, &roots) {
                        Ok(r) => r,
                        Err(e) => {
                            eprintln!("ERR: {e}");
                            return ExitCode::from(2);
                        }
                    };
                    match tools::cmd_grep_in_repo(&repo_root, &cwd, &pat, &roots, &opts) {
                        Ok(r) => {
                            if json {
                                let matches_json: Vec<String> = r
                                    .matches
                                    .iter()
                                    .map(|m| {
                                        format!(
                                            "{{\"path\":\"{}\",\"line\":{},\"column\":{}}}",
                                            json_esc(&m.path),
                                            m.line,
                                            m.column
                                        )
                                    })
                                    .collect();
                                println!(
                                    "{{\"hits\":{},\"matches\":[{}],\"output\":\"{}\"}}",
                                    r.hits,
                                    matches_json.join(","),
                                    json_esc(&r.out)
                                );
                            } else {
                                print!("{}", r.out);
                            }
                            if r.hits > 0 {
                                ExitCode::SUCCESS
                            } else {
                                ExitCode::from(1)
                            }
                        }
                        Err(e) => {
                            eprintln!("ERR: {e}");
                            ExitCode::from(2)
                        }
                    }
                }
            }
        }
        "d" | "diff" => match tools::cmd_diff(&args[1..]) {
            Ok(out) => {
                print!("{out}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("E:{e}");
                ExitCode::FAILURE
            }
        },
        "anchor" => {
            if args.len() < 2 {
                eprintln!("E:usage: zincos anchor <file:line|file:sym>");
                return ExitCode::FAILURE;
            }
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            if let Ok(parsed) = tools::parse_target_spec(&args[1], Some(&cwd)) {
                if let Err(e) = security::validate_cli_path(&cwd, Path::new(&parsed.path)) {
                    eprintln!("E:{e}");
                    return ExitCode::FAILURE;
                }
            }
            // `idx_path_arg` reads the first positional as an index, which is right for
            // `mcp`/`serve` and wrong here: the positional is the spec, so `anchor cmd_map`
            // looked for an index named `cmd_map` and a bare symbol could never resolve.
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            autobuild_default_idx(&idx);
            match intel::cmd_anchor_resolved(&args[1], &idx) {
                Ok(out) => {
                    print!("{out}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "mem" => {
            let mem_path = find_flag(&args[1..], "-f")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(".zincos/mem.tsv"));
            let mut rest = Vec::new();
            let mut i = 1;
            while i < args.len() {
                if args[i] == "-f" {
                    i += 2;
                    continue;
                }
                rest.push(args[i].clone());
                i += 1;
            }
            match intel::cmd_mem(&rest, &mem_path) {
                Ok(out) => {
                    print!("{out}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "check" => {
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            let cmd_pos = args.iter().position(|a| a == "--");
            let argv: &[String] = match cmd_pos {
                Some(p) => &args[p + 1..],
                None => &args[1..],
            };
            match intel::cmd_check(&idx, argv) {
                Ok((ok, out)) => {
                    print!("{out}");
                    if ok {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::FAILURE
                    }
                }
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "s" | "stats" => {
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            match Graph::load(&idx) {
                Ok(g) => {
                    let bytes = fs::metadata(&idx).map(|m| m.len()).unwrap_or(0);
                    let hist = PathBuf::from(format!("{}.hist", idx.display())).is_file();
                    if args[1..].iter().any(|a| a == "--json") {
                        println!(
                            "{{\"nodes\":{},\"edges\":{},\"files\":{},\"bytes\":{bytes},\"hist\":{hist}}}",
                            g.nodes.len(),
                            g.edges.len(),
                            g.files
                        );
                    } else {
                        println!(
                            "N{} E{} F{} {}B (nodes,edges,files,bytes)",
                            g.nodes.len(),
                            g.edges.len(),
                            g.files,
                            bytes
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("E:{}", crate::tools::index_load_error(&idx, &e));
                    ExitCode::FAILURE
                }
            }
        }
        "init" => {
            let target = args.get(1).map(String::as_str).unwrap_or("");
            let print_only = args[1..].iter().any(|a| a == "--print");
            match cmd_init(target, print_only) {
                Ok(msg) => {
                    print!("{msg}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("ERR: {e}");
                    ExitCode::from(2)
                }
            }
        }
        "serve" => {
            let idx = idx_path_arg(&args[1..]);
            autobuild_default_idx(&idx);
            let stdio = args[1..].iter().any(|a| a == "--stdio");
            let batch_file = find_flag(&args[1..], "--batch").map(PathBuf::from);
            let threads = find_flag(&args[1..], "--threads")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(6);
            let res = if let Some(bf) = batch_file {
                serve::serve_batch_file(&idx, &bf, threads)
            } else if stdio {
                serve::serve_stdio(&idx)
            } else {
                #[cfg(unix)]
                {
                    let sock = find_flag(&args[1..], "--sock")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| serve::sock_path_for(&idx));
                    let idle = find_flag(&args[1..], "--idle-sec")
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(600);
                    serve::serve_unix(&idx, &sock, idle)
                }
                #[cfg(not(unix))]
                {
                    Err("unix socket not supported on this platform; use --stdio".to_string())
                }
            };
            match res {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "brief" => {
            if args.len() < 2 {
                eprintln!("ERR: usage: zincos brief \"<goal>\" [-i idx] [-n limit] [-b tokens]");
                return ExitCode::from(2);
            }
            if let Err(e) = reject_unknown_flags(
                &args[2..],
                &["-i", "-n", "-b", "--budget"],
                &[],
                "usage: zincos brief \"<goal>\" [-i idx] [-n limit] [-b tokens] [--budget tokens]",
            ) {
                eprintln!("ERR: {e}");
                return ExitCode::from(2);
            }
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            autobuild_default_idx(&idx);
            let limit = find_flag(&args[1..], "-n")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(3);
            let budget = find_budget(&args[1..]).unwrap_or(1500);
            let repo_root = security::infer_repo_root_or_cwd(&idx);
            match tools::cmd_brief(&args[1], &idx, &repo_root, limit, budget) {
                Ok(out) => {
                    print!("{}", tools::with_zero_hit_hint(out, &args[1]));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "mcp" => {
            let idx = idx_path_arg(&args[1..]);
            autobuild_default_idx(&idx);
            match serve::serve_mcp(&idx) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "eval" => {
            if args.len() < 2 {
                eprintln!("ERR: usage: zincos eval <cases.jsonl> [-i idx]");
                return ExitCode::from(2);
            }
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            match cmd_eval(Path::new(&args[1]), &idx) {
                Ok(out) => {
                    print!("{out}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("ERR: {e}");
                    ExitCode::from(2)
                }
            }
        }
        "cf" => {
            let Some(target) = parse_positional_arg(&args[1..], &["-d", "-i"]) else {
                eprintln!("ERR: usage: zincos cf <target> [-d depth] [-i idx]");
                return ExitCode::from(2);
            };
            let depth = find_flag(&args[1..], "-d")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(2)
                .clamp(1, 4);
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            let bytes = match fs::read(&idx) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("E:{e}");
                    return ExitCode::FAILURE;
                }
            };
            let Some(fg) = graph::OwnedFastLoc::from_bytes(&bytes) else {
                eprintln!("E:invalid index: {}", idx.display());
                return ExitCode::FAILURE;
            };
            let repo_root = security::infer_repo_root_or_cwd(&idx);
            let hist = read_hist(&idx);
            let report = predict::simulate_counterfactual_in_repo(
                &fg,
                hist.as_deref(),
                Some(&repo_root),
                target,
                depth,
            );
            let has_sem = semantic::query::sem_path_for(&idx).is_file();
            println!("{}", report.format_report_with_hint(has_sem));
            ExitCode::SUCCESS
        }
        "temporal" => {
            let Some(target_path) = parse_positional_arg(&args[1..], &["-n", "-i"]) else {
                eprintln!("ERR: usage: zincos temporal <path> [-n limit] [-i idx]");
                return ExitCode::from(2);
            };
            let limit = find_flag(&args[1..], "-n")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(10)
                .clamp(1, 20);
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            let repo_root = security::infer_repo_root_or_cwd(&idx);
            let tp_obj = Path::new(target_path);
            let tp_fname = tp_obj.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if tp_obj.is_absolute()
                || tp_obj
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
                || security::is_sensitive_secret_file(tp_fname)
                || security::path_touches_git_internal(target_path)
            {
                eprintln!("E:access to sensitive or external path is excluded: {target_path}");
                return ExitCode::FAILURE;
            }
            if repo_root.join(tp_obj).symlink_metadata().is_ok() {
                if let Ok(canon_root) = security::canonicalize_clean(&repo_root) {
                    if let Err(e) =
                        security::resolve_contained_target(&canon_root, &canon_root, tp_obj)
                    {
                        eprintln!("E:{e}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            let hist = read_hist(&idx);
            // A path that neither exists nor appears in `.hist` yields an all-empty
            // profile, which reads like a real answer. Fail instead.
            if repo_root.join(tp_obj).symlink_metadata().is_err()
                && !predict::path_seen_in_history(hist.as_deref(), target_path)
            {
                eprintln!("E:path not found: {target_path}");
                return ExitCode::FAILURE;
            }
            let profile =
                predict::temporal_profile(&repo_root, hist.as_deref(), target_path, limit);
            println!("{}", profile.format_profile());
            ExitCode::SUCCESS
        }
        "relations" | "explain" | "sem-impact" => {
            use semantic::query;
            let cmd = args[0].as_str();
            let mut incoming = false;
            let mut rebuild = false;
            let mut format = "text";
            let mut kind: Option<&str> = None;
            let mut target: Option<&str> = None;
            let mut repo_arg: Option<&str> = None;
            let mut idx_arg: Option<&str> = None;
            let mut depth = query::DEFAULT_QUERY_DEPTH;
            let mut limit = query::DEFAULT_QUERY_LIMIT;
            let mut symbol: Option<&str> = None;

            let mut i = 1usize;
            let mut parse_err: Option<String> = None;
            while i < args.len() {
                match args[i].as_str() {
                    "--incoming" if cmd == "relations" => incoming = true,
                    "--rebuild" => rebuild = true,
                    "--format" => {
                        i += 1;
                        match args.get(i).map(String::as_str) {
                            Some("text") => format = "text",
                            Some("json") => format = "json",
                            Some(other) => {
                                parse_err = Some(format!("ERR:invalid_input:unknown format '{other}' (expected text|json)"));
                                break;
                            }
                            None => {
                                parse_err = Some(
                                    "ERR:invalid_input:--format requires text|json".to_string(),
                                );
                                break;
                            }
                        }
                    }
                    "--kind" if cmd != "sem-impact" => {
                        i += 1;
                        match args.get(i).map(String::as_str) {
                            Some(v) => kind = Some(v),
                            None => {
                                parse_err =
                                    Some("ERR:invalid_input:--kind requires a value".to_string());
                                break;
                            }
                        }
                    }
                    "--target" if cmd == "explain" => {
                        i += 1;
                        match args.get(i).map(String::as_str) {
                            Some(v) => target = Some(v),
                            None => {
                                parse_err =
                                    Some("ERR:invalid_input:--target requires a value".to_string());
                                break;
                            }
                        }
                    }
                    "--depth" if cmd == "sem-impact" => {
                        i += 1;
                        match args.get(i).and_then(|s| s.parse::<usize>().ok()) {
                            Some(v) => depth = v,
                            None => {
                                parse_err = Some(
                                    "ERR:invalid_input:--depth requires a positive integer"
                                        .to_string(),
                                );
                                break;
                            }
                        }
                    }
                    "--limit" => {
                        i += 1;
                        match args.get(i).and_then(|s| s.parse::<usize>().ok()) {
                            Some(v) => limit = v,
                            None => {
                                parse_err = Some(
                                    "ERR:invalid_input:--limit requires a positive integer"
                                        .to_string(),
                                );
                                break;
                            }
                        }
                    }
                    "--repo" => {
                        i += 1;
                        match args.get(i).map(String::as_str) {
                            Some(v) => repo_arg = Some(v),
                            None => {
                                parse_err = Some(
                                    "ERR:invalid_input:--repo requires a directory".to_string(),
                                );
                                break;
                            }
                        }
                    }
                    "-i" => {
                        i += 1;
                        match args.get(i).map(String::as_str) {
                            Some(v) => idx_arg = Some(v),
                            None => {
                                parse_err =
                                    Some("ERR:invalid_input:-i requires an index path".to_string());
                                break;
                            }
                        }
                    }
                    a if a.starts_with('-') => {
                        parse_err = Some(format!("ERR:invalid_input:unknown flag '{a}'"));
                        break;
                    }
                    pos => {
                        if symbol.is_none() {
                            symbol = Some(pos);
                        } else {
                            parse_err =
                                Some(format!("ERR:invalid_input:unexpected argument '{pos}'"));
                            break;
                        }
                    }
                }
                i += 1;
            }

            let emit_err = |fmt: &str, err: &query::QueryError| {
                if fmt == "json" {
                    println!("{}", err.format_json());
                } else {
                    eprint!("{}", err.format_text());
                }
                ExitCode::from(err.exit_code())
            };

            if let Some(message) = parse_err {
                return emit_err(format, &query::QueryError::InvalidInput { message });
            }
            let Some(sym) = symbol else {
                return emit_err(
                    format,
                    &query::QueryError::InvalidInput {
                        message: format!(
                            "ERR:invalid_input:missing required <symbol> for zincos {cmd}"
                        ),
                    },
                );
            };

            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let repo_root = if let Some(r) = repo_arg {
                match security::validate_cli_path(&cwd, Path::new(r)) {
                    Ok(p) => p,
                    Err(e) => {
                        return emit_err(
                            format,
                            &query::QueryError::InvalidInput {
                                message: format!("ERR:invalid_input:{e}"),
                            },
                        );
                    }
                }
            } else if let Some(idx_s) = idx_arg {
                security::infer_repo_root_or_cwd(Path::new(idx_s))
            } else {
                cwd.clone()
            };

            let idx_path = if let Some(idx_s) = idx_arg {
                let p = Path::new(idx_s);
                if p.components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    return emit_err(
                        format,
                        &query::QueryError::InvalidInput {
                            message: format!(
                                "ERR:invalid_input:path traversal rejected in -i '{idx_s}'"
                            ),
                        },
                    );
                }
                if p.exists() {
                    // The index is a data file the caller names, not a source path: every
                    // other command accepts `-i /anywhere/idx`, and requiring it to live
                    // under the working directory made the semantic surfaces unusable in
                    // the layouts that are normal elsewhere (a bench or CI that keeps the
                    // index outside the tree). Containment is anchored on the file itself,
                    // so the secret/.git/system checks still apply.
                    let anchor = p
                        .parent()
                        .filter(|d| !d.as_os_str().is_empty())
                        .unwrap_or(p);
                    if let Err(e) = security::validate_cli_path(anchor, p) {
                        return emit_err(
                            format,
                            &query::QueryError::InvalidInput {
                                message: format!("ERR:invalid_input:{e}"),
                            },
                        );
                    }
                } else {
                    let mut anc = p.parent();
                    while let Some(dir) = anc.filter(|pp| !pp.as_os_str().is_empty()) {
                        if dir.exists() {
                            if let Err(e) = security::validate_cli_path(dir, dir) {
                                return emit_err(
                                    format,
                                    &query::QueryError::InvalidInput {
                                        message: format!("ERR:invalid_input:{e}"),
                                    },
                                );
                            }
                            break;
                        }
                        anc = dir.parent();
                    }
                }
                p.to_path_buf()
            } else if repo_arg.is_some() {
                default_build_idx(&repo_root)
            } else {
                default_read_idx()
            };

            let repo_key = query::repo_key_for(&repo_root);
            let graph =
                match query::load_or_build_sem_graph(&repo_root, &idx_path, &repo_key, rebuild) {
                    Ok(g) => g,
                    Err(e) => return emit_err(format, &e),
                };
            let qres = match cmd {
                "relations" => query::query_relations(
                    &graph,
                    sym,
                    &query::RelationsOpts {
                        incoming,
                        kind,
                        limit,
                    },
                ),
                "explain" => query::query_explain(
                    &graph,
                    sym,
                    &query::ExplainOpts {
                        target,
                        kind,
                        limit,
                    },
                ),
                _ => query::query_sem_impact(&graph, sym, &query::SemImpactOpts { depth, limit }),
            };
            match qres {
                Ok(r) => {
                    if format == "json" {
                        println!("{}", query::format_json(&r));
                    } else {
                        print!("{}", query::format_text(&r));
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => emit_err(format, &e),
            }
        }
        "gain" => {
            print!("{}", tools::show_gain());
            ExitCode::SUCCESS
        }
        "-V" | "--version" => {
            // `--json` is for a caller that records what answered: an agent writing its
            // prompt, a CI step, a bug report. The index schema is part of the version
            // because an index built by another schema answers plausibly and wrongly.
            if args[1..].iter().any(|a| a == "--json") {
                println!(
                    "{{\"name\":\"zincos\",\"version\":\"{}\",\"index_schema\":\"{}\",\"mcp_tools\":{},\"protocol\":\"2025-06-18\"}}",
                    env!("CARGO_PKG_VERSION"),
                    INDEX_SCHEMA_VER,
                    serve::mcp_tool_count()
                );
            } else {
                println!("zincos {}", env!("CARGO_PKG_VERSION"));
            }
            ExitCode::SUCCESS
        }
        "h" | "help" | "-h" | "--help" => {
            // `zincos help loc` is the reflex of every other CLI; it used to answer
            // `E:cmd:help`, which is a refusal in the one place a caller is asking for help.
            if let Some(help) = args.get(1).and_then(|c| subcommand_help(c)) {
                println!("{help}");
            } else {
                print_help();
            }
            ExitCode::SUCCESS
        }
        "watch" => {
            if let Err(e) = reject_unknown_flags(
                &args[1..],
                &["-o", "--interval"],
                &["--once"],
                "usage: zincos watch [dir] [-o idx] [--interval ms] [--once]",
            ) {
                eprintln!("E:{e}");
                return ExitCode::from(2);
            }
            let root = args
                .get(1)
                .filter(|a| !a.starts_with('-'))
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            let idx = find_flag(&args[1..], "-o")
                .map(PathBuf::from)
                .unwrap_or_else(|| default_build_idx(&root));
            let interval = find_flag(&args[1..], "--interval")
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(1000)
                .clamp(50, 60_000);
            let once = args[1..].iter().any(|a| a == "--once");
            match cmd_watch(
                &root,
                &idx,
                once,
                std::time::Duration::from_millis(interval),
            ) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("E:{e}");
                    ExitCode::FAILURE
                }
            }
        }
        "doctor" => {
            if let Err(e) = reject_unknown_flags(
                &args[1..],
                &["-i"],
                &["--json"],
                "usage: zincos doctor [-i idx] [--json]",
            ) {
                eprintln!("E:{e}");
                return ExitCode::from(2);
            }
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            let (report, ok) = cmd_doctor(&idx, args[1..].iter().any(|a| a == "--json"));
            if ok {
                println!("{report}");
                ExitCode::SUCCESS
            } else {
                // The report goes to stdout so `doctor | head` still reads it; the exit code
                // is what a script branches on.
                println!("{report}");
                ExitCode::FAILURE
            }
        }
        other => {
            eprintln!("E:cmd:{other} (unknown command; `zincos --help` lists them)");
            ExitCode::FAILURE
        }
    }
}
