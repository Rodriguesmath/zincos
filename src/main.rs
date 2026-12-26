mod cli;
mod dsl;
mod graph;
mod grep;
mod intel;
mod json;
mod planner;
mod predict;
mod scan;
mod security;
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

    match args[0].as_str() {
        "b" | "build" => {
            if args[1..].iter().any(|a| a == "-h" || a == "--help") {
                println!(
                    "usage: zincos b [dir] [-o idx] [-f|--force]\n\
                     \n\
                     Build or incrementally update the Z2C/ZINV3/ZBND1 index.\n\
                     Flags:\n\
                       -o <idx>    explicit output index path\n\
                       -f, --force force full rebuild even if mtimes match"
                );
                return ExitCode::SUCCESS;
            }
            let (root, out_path, force) = match parse_build_args(&args[1..]) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("ERR: {e}");
                    return ExitCode::from(2);
                }
            };
            let t0 = Instant::now();
            let mt_path = PathBuf::from(format!("{}.mtimes", out_path.display()));
            let inv_path = PathBuf::from(format!("{}.inv", out_path.display()));
            let bnd_path = serve::bundle_path_for(&out_path);
            let cur_manifest = format!(
                "{}{}",
                security::format_mtimes_header(&root, INDEX_SCHEMA_VER),
                intel::compute_manifest(&root)
            );
            if !force && out_path.is_file() && mt_path.is_file() && inv_path.is_file() && bnd_path.is_file() {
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
                    if e.kind() == std::io::ErrorKind::NotFound {
                        eprintln!("E:load:{e} (hint: run 'zincos b' to build the index)");
                    } else {
                        eprintln!("E:load:{e}");
                    }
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
            if matches!(args.get(1).map(String::as_str), Some("-h" | "--help")) {
                println!("usage: zincos m [file|dir] [limit] [-b tokens]\n\nSkeleton / knapsack repository map.");
                return ExitCode::SUCCESS;
            }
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
            let budget = find_flag(&args[1..], "-b").and_then(|s| s.parse::<usize>().ok());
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
            if matches!(args.get(1).map(String::as_str), Some("-h" | "--help")) {
                println!("usage: zincos x <file:sym|file:a-b|id> [--file p --sym s] [--lean] [--slice var] [--hint goal] [--deps] [-i idx]");
                return ExitCode::SUCCESS;
            }
            let (specs, idx, lean, want_deps, use_seen, slice_var, hint) = match parse_extract_args(&args[1..]) {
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
                        eprintln!("E:{spec}: {e}");
                        failed = true;
                        continue;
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
                            if let Some(d) = intel::deps_for_snippet(Path::new(file_part), Some(&out), &idx, 8, use_seen) {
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
            if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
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
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            let budget = find_flag(&args[1..], "-b")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(400);
            // H138: progressive disclosure depth (1=paths, 2=signatures, 3=slices/default).
            let depth = find_flag(&args[1..], "--depth")
                .and_then(|s| s.parse::<u8>().ok())
                .unwrap_or(3);
            let seen_path = find_flag(&args[1..], "--seen").map(PathBuf::from);
            if depth == 1 {
                let opts = tools::LocOpts { seen_path, ..Default::default() };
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
                    if let Some(ref sp) = seen_path {
                        let existing = fs::read_to_string(sp).unwrap_or_default();
                        let seen: std::collections::HashSet<&str> = existing.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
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
            let input_file = args[1..].iter().find(|a| !a.starts_with('-') && Some(a.as_str()) != find_flag(&args[1..], "-i")).map(String::as_str);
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
            let input_file = args[1..].iter().find(|a| !a.starts_with('-') && Some(a.as_str()) != find_flag(&args[1..], "-n")).map(String::as_str);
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
            if matches!(args.get(1).map(String::as_str), Some("-h" | "--help")) {
                println!("usage: zincos sig <file...> [-b tokens] [--compact]\n\nExtract file signatures and types without function bodies.");
                return ExitCode::SUCCESS;
            }
            let budget_tok = find_flag(&args[1..], "-b").and_then(|s| s.parse::<usize>().ok());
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
                    eprintln!("E:{f}:{e}");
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
                        eprintln!("E:{f}:{e}");
                        failed = true;
                    }
                }
            }
            if skipped > 0 {
                println!("...[+{skipped}f over -b budget]");
            }
            if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
        }
        "loc" => {
            if args.len() < 2 {
                eprintln!("E:usage: zincos loc \"<goal>\" [-i idx] [-n limit] [--coarse]");
                return ExitCode::FAILURE;
            }
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            let limit = find_flag(&args[1..], "-n")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(8);
            let coarse = args[1..].iter().any(|a| a == "--coarse");
            let json = args[1..].iter().any(|a| a == "--json");
            let loc_opts = tools::LocOpts {
                conf: args[1..].iter().any(|a| a == "--conf"),
                cascade: find_flag(&args[1..], "--cascade").and_then(|s| s.parse::<usize>().ok()),
                casc_thresh: find_flag(&args[1..], "--casc-thresh").and_then(|s| s.parse::<f32>().ok()),
                seen_path: find_flag(&args[1..], "--seen").map(PathBuf::from),
                exact: args[1..].iter().any(|a| a == "--exact"),
            };
            match tools::cmd_loc(&args[1], &idx, limit, coarse || json, &loc_opts) {
                Ok(out) => {
                    if json {
                        let items: Vec<String> = out
                            .lines()
                            .map(str::trim)
                            .filter(|l| !l.is_empty() && *l != "0hit" && !l.starts_with("zconf=") && !l.starts_with("-- "))
                            .map(|l| format!("\"{}\"", json_esc(l)))
                            .collect();
                        let low = out.contains("-- low conf");
                        println!("{{\"query\":\"{}\",\"results\":[{}],\"low_conf\":{low}}}", json_esc(&args[1]), items.join(","));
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
                    "-h" | "--help" => {
                        println!("usage: zincos f [--json] [--hidden] [-a|--all] [--glob pat] <pat> [dir ...]  (case-insensitive, supports a|b)");
                        return ExitCode::SUCCESS;
                    }
                    _ if a.starts_with('-') => {
                        eprintln!("ERR: unknown flag '{a}'. usage: zincos f [--json] [--hidden] [-a|--all] [--glob pat] <pat> [dir ...]");
                        return ExitCode::from(2);
                    }
                    _ => pos.push(&args[k]),
                }
                k += 1;
            }
            if pos.is_empty() {
                eprintln!("ERR: usage: zincos f [--json] [--hidden] [-a|--all] [--glob pat] <pat> [dir ...]  (case-insensitive, supports a|b)");
                return ExitCode::from(2);
            }
            let targets: Vec<PathBuf> = if pos.len() > 1 {
                pos[1..].iter().map(|p| PathBuf::from(*p)).collect()
            } else {
                vec![PathBuf::from(".")]
            };
            let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let repo_root = match tools::resolve_search_repo_root(None, &cwd, &targets) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("ERR: {e}");
                    return ExitCode::from(2);
                }
            };
            match tools::cmd_find_in_repo_with_opts(&repo_root, &cwd, pos[0], &targets, &opts) {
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
                    if r.hits > 0 { ExitCode::SUCCESS } else { ExitCode::from(1) }
                }
                Err(e) => {
                    eprintln!("ERR: {e}");
                    ExitCode::from(2)
                }
            }
        }
        "g" | "grep" => {
            if args.get(1).map(String::as_str) == Some("--help")
                || args.get(1).map(String::as_str) == Some("-h")
            {
                println!(
                    "usage: zincos g [-l|-c|-w|-s|-E|--no-trunc] [--code] [--json] [-C n] [--glob pat] <pat> [dir|file ...]\n\
                     \n\
                     Compact literal search (case-insensitive substring by default; supports a|b alternation).\n\
                     Flags:\n\
                       -l          file paths only\n\
                       -c          hit counts per file\n\
                       -w          whole-word match ([A-Za-z0-9_] boundaries)\n\
                       -s          case-sensitive match (case-insensitive is default)\n\
                       -a, --all   disable per-file 6-hit cap (auto-on for single file)\n\
                       --code      exclude docs, *.md, tests, benchmarks, fixtures\n\
                       --hidden    include hidden files/dirs (still excludes .git, .gitignore, and secrets)\n\
                       --json      emit JSON object {{hits, matches, output}}\n\
                       -C <n>      show n lines of context around each hit (max 5)\n\
                       --glob <p>  include glob (or !<p> to exclude), repeatable\n\
                       -E, --regex opt-in safe regex (., [], *, +, ?, ^, $, |, (...), (?:...), \\d/\\w/\\s)\n\
                       --no-trunc  do not truncate matching lines at 120 chars\n\
                       --          end flags\n\
                     Exit codes: 0 = hits, 1 = 0 hits, 2 = error."
                );
                return ExitCode::SUCCESS;
            }
            // rc: 0 = hits, 1 = no hits, 2 = error (bad usage / flag / path).
            let json = args[1..].iter().any(|a| a == "--json");
            let filtered: Vec<String> = args[1..].iter().filter(|a| *a != "--json").cloned().collect();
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
                            if r.hits > 0 { ExitCode::SUCCESS } else { ExitCode::from(1) }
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
            if matches!(args.get(1).map(String::as_str), Some("-h" | "--help")) {
                println!("usage: zincos anchor <file:line|file:sym>\n\nReturn minimal unique edit anchor for file:line or file:symbol.");
                return ExitCode::SUCCESS;
            }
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
            match intel::cmd_anchor(&args[1]) {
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
                    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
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
                        println!("N{} E{} F{} {}B", g.nodes.len(), g.edges.len(), g.files, bytes);
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    if e.kind() == std::io::ErrorKind::NotFound {
                        eprintln!("E:load:{e} (hint: run 'zincos b' to build the index)");
                    } else {
                        eprintln!("E:load:{e}");
                    }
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
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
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
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
            let limit = find_flag(&args[1..], "-n")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(3);
            let budget = find_flag(&args[1..], "-b")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(1500);
            let repo_root = security::infer_repo_root_or_cwd(&idx);
            match tools::cmd_brief(&args[1], &idx, &repo_root, limit, budget) {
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
        "mcp" => {
            if matches!(args.get(1).map(String::as_str), Some("-h" | "--help")) {
                println!("usage: zincos mcp [-i idx]\n\nRun RAM-resident MCP JSON-RPC 2.0 server over stdio.");
                return ExitCode::SUCCESS;
            }
            let idx = find_flag(&args[1..], "-i")
                .map(PathBuf::from)
                .unwrap_or_else(default_read_idx);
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
            let hist = read_hist(&idx);
            let report = predict::simulate_counterfactual(&fg, hist.as_deref(), target, depth);
            println!("{}", report.format_report());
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
            let repo_root = infer_repo_root(&idx);
            let hist = read_hist(&idx);
            let profile = predict::temporal_profile(&repo_root, hist.as_deref(), target_path, limit);
            println!("{}", profile.format_profile());
            ExitCode::SUCCESS
        }
        "gain" => {
            print!("{}", tools::show_gain());
            ExitCode::SUCCESS
        }
        "-V" | "--version" => {
            println!("zincos {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        "h" | "-h" | "--help" => {
            print_help();
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("E:cmd:{other}");
            ExitCode::FAILURE
        }
    }
}

