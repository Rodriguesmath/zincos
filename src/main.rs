mod dsl;
mod graph;
mod grep;
mod intel;
mod json;
mod planner;
mod predict;
mod scan;
mod serve;
mod session;
mod tools;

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

fn default_build_idx(root: &Path) -> PathBuf {
    if root.join(".git").is_dir() {
        root.join(GIT_IDX)
    } else {
        root.join(DEFAULT_IDX)
    }
}

fn default_read_idx() -> PathBuf {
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
            let cur_manifest = format!("#zincos-schema={INDEX_SCHEMA_VER}\n{}", intel::compute_manifest(&root));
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
            let (specs, idx, lean, want_deps, use_seen, slice_var, hint) = match parse_extract_args(&args[1..]) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("E:{e}");
                    return ExitCode::FAILURE;
                }
            };
            let mut failed = false;
            for (k, spec) in specs.iter().enumerate() {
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
            let mut used = 0usize;
            let mut skipped = 0usize;
            for f in files {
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
                        if skipped == 0 && used == 0 {
                            return ExitCode::FAILURE;
                        }
                    }
                }
            }
            if skipped > 0 {
                println!("...[+{skipped}f over -b budget]");
            }
            ExitCode::SUCCESS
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
            let json = args[1..].iter().any(|a| a == "--json");
            let hidden = args[1..].iter().any(|a| a == "--hidden");
            let pos: Vec<&String> = args[1..]
                .iter()
                .filter(|a| *a != "--json" && *a != "--hidden")
                .collect();
            if pos.is_empty() {
                eprintln!("ERR: usage: zincos f [--json] [--hidden] <pat> [dir ...]  (case-insensitive, supports a|b)");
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
            match tools::cmd_find_in_repo_opts(&repo_root, &cwd, pos[0], &targets, hidden) {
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
            if args.len() < 2 {
                eprintln!("E:usage: zincos anchor <file:line|file:sym>");
                return ExitCode::FAILURE;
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
            match tools::cmd_brief(&args[1], &idx, Path::new("."), limit, budget) {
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

fn parse_build_args(rest: &[String]) -> Result<(PathBuf, PathBuf, bool), String> {
    const USAGE: &str = "usage: zincos b [dir] [-o idx] [-f|--force]";
    let mut root = PathBuf::from(".");
    let mut explicit_out: Option<PathBuf> = None;
    let mut force = false;
    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if a == "-o" {
            let val = rest.get(i + 1).ok_or_else(|| format!("missing value for -o; {USAGE}"))?;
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
fn parse_grep_args(rest: &[String]) -> Result<(String, Vec<PathBuf>, tools::GrepOpts), String> {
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
                "--ignore-case" | "-n" | "--line-number" | "-r" | "-R" | "--recursive" | "-rn" | "-nr" | "-H" | "--with-filename"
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
            let n = rest.get(i + 1).ok_or_else(|| format!("missing value for {a}; {USAGE}"))?;
            let val: usize = n.parse().map_err(|_| format!("invalid {a} value '{n}'; {USAGE}"))?;
            opts.per_file = val.min(100);
            i += 1;
        } else if !flags_done && a == "-C" {
            let n = rest.get(i + 1).ok_or_else(|| format!("missing value for -C; {USAGE}"))?;
            let val: usize = n.parse().map_err(|_| format!("invalid -C value '{n}'; {USAGE}"))?;
            opts.context = val.min(5);
            i += 1;
        } else if !flags_done && a == "--glob" {
            let pat = rest.get(i + 1).ok_or_else(|| format!("missing value for --glob; {USAGE}"))?;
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
        return Err(format!("mutually exclusive flags '-l' and '-c' cannot be combined; {USAGE}"));
    }
    match pos.as_slice() {
        [] => Err(USAGE.to_string()),
        [p] => Ok(((*p).clone(), vec![PathBuf::from(".")], opts)),
        [p, rest_paths @ ..] => {
            let roots = rest_paths.iter().map(|d| PathBuf::from(d.as_str())).collect();
            Ok(((*p).clone(), roots, opts))
        }
    }
}

#[allow(clippy::type_complexity)]
fn parse_extract_args(
    rest: &[String],
) -> Result<(Vec<String>, PathBuf, bool, bool, bool, Option<String>, Option<String>), String> {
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
                let v = rest.get(i + 1).ok_or_else(|| format!("missing value for -i; {USAGE}"))?;
                idx = Some(PathBuf::from(v));
                i += 1;
            }
            "--slice" => {
                let v = rest.get(i + 1).ok_or_else(|| format!("missing value for --slice; {USAGE}"))?;
                slice_var = Some(v.clone());
                i += 1;
            }
            "--hint" => {
                let v = rest.get(i + 1).ok_or_else(|| format!("missing value for --hint; {USAGE}"))?;
                hint = Some(v.clone());
                i += 1;
            }
            "--file" => {
                let v = rest.get(i + 1).ok_or_else(|| format!("missing value for --file; {USAGE}"))?;
                explicit_file = Some(v.clone());
                i += 1;
            }
            "--sym" | "--line" => {
                let v = rest.get(i + 1).ok_or_else(|| format!("missing value for {a}; {USAGE}"))?;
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
    Ok((specs, idx.unwrap_or_else(default_read_idx), lean, want_deps, use_seen, slice_var, hint))
}

fn find_flag<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].as_str())
}

fn parse_positional_arg<'a>(rest: &'a [String], value_flags: &[&str]) -> Option<&'a str> {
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

fn infer_repo_root(idx_path: &Path) -> PathBuf {
    let non_empty = |p: &Path| {
        p.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    };
    if let Some(p1) = idx_path.parent() {
        if p1.file_name().and_then(|s| s.to_str()) == Some("zincos") {
            if let Some(p2) = p1.parent() {
                if p2.file_name().and_then(|s| s.to_str()) == Some(".git") {
                    return non_empty(p2);
                }
            }
        }
        if p1.file_name().and_then(|s| s.to_str()) == Some(".zincos") {
            return non_empty(p1);
        }
    }
    PathBuf::from(".")
}

fn read_hist(idx: &Path) -> Option<String> {
    fs::read_to_string(format!("{}.hist", idx.display()))
        .ok()
        .filter(|s| !s.is_empty())
}

fn json_esc(s: &str) -> String {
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

fn cmd_init(target: &str, print_only: bool) -> Result<String, String> {
    let file = match target {
        "claude" => "CLAUDE.md",
        "gemini" => "GEMINI.md",
        _ => return Err("usage: zincos init claude|gemini [--print]".to_string()),
    };
    const SNIPPET: &str = "\n<!-- zincos -->\n\
## Code Navigation (Zincos)\n\
Prefer `zincos` to cut token usage:\n\
- `zincos b .` builds the index under `.git/zincos/idx` (incremental + co-change history).\n\
- `zincos brief \"<goal>\" -b 1500` one-shot briefing (loc + lean slice + sig) to cut turns.\n\
- `zincos loc \"<goal>\" [-i idx] [-n 5]` localizes files and ranked symbols.\n\
- **Skip `zincos loc`/`brief` if the prompt/traceback already gives an exact `file:line`** — jump straight to that slice to avoid extra turns.\n\
- For giant files (>1,000 lines), use `zincos sig --compact <file>` or `zincos x <file:sym> --lean` before paging (supports `Type::method`, `Class.method`, `[kind:]sym[@line][#occ]`, and `--file <p> --sym <s>`).\n\
- `zincos sig <file>` shows signatures without bodies (Rust `impl`, C/C++ `.h`/`.hpp` typedefs & prototypes).\n\
- `zincos f [--hidden] <pat> [dir ...]` finds repo-relative file paths; `zincos g [-l|-c|-w|-s|-a|-E|--no-trunc|--code|--hidden] [-C n] [--glob p] <pat> [dir ...]` searches literals or bounded regex (`(...)`/`(?:...)`).\n\
- If `loc` prints `-- low conf`, fall back to `zincos g`.\n\
<!-- /zincos -->\n";
    if print_only {
        return Ok(SNIPPET.trim_start().to_string());
    }
    let path = Path::new(file);
    let existing = fs::read_to_string(path).unwrap_or_default();
    if existing.contains("<!-- zincos -->") {
        return Ok(format!("{file}: already initialized\n"));
    }
    let updated = format!("{existing}{SNIPPET}");
    fs::write(path, updated).map_err(|e| format!("write {file}: {e}"))?;
    Ok(format!("{file}: updated\n"))
}

/// Minimal JSON string extractor for `zincos eval` JSONL lines (`{"q":"...","gold":["..."]}`).
fn extract_json_str(line: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let pos = line.find(&needle)?;
    let rest = line[pos + needle.len()..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(n) = chars.next() {
                out.push(match n {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    other => other,
                });
            }
        } else if c == '"' {
            return Some(out);
        } else {
            out.push(c);
        }
    }
    None
}

fn extract_json_arr(line: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let Some(pos) = line.find(&needle) else { return Vec::new() };
    let Some(rest) = line[pos + needle.len()..].trim_start().strip_prefix(':').map(str::trim_start) else { return Vec::new() };
    let Some(inner) = rest.strip_prefix('[').and_then(|s| s.split(']').next()) else { return Vec::new() };
    let mut out = Vec::new();
    let mut cur = inner;
    while let Some(s) = cur.find('"') {
        let after = &cur[s + 1..];
        let Some(e) = after.find('"') else { break };
        out.push(after[..e].to_string());
        cur = &after[e + 1..];
    }
    out
}

fn cmd_eval(cases_path: &Path, idx_path: &Path) -> Result<String, String> {
    let raw = fs::read_to_string(cases_path).map_err(|e| format!("read {}: {e}", cases_path.display()))?;
    let opts = tools::LocOpts::default();
    let (mut n, mut a1, mut a5, mut a10) = (0usize, 0usize, 0usize, 0usize);
    let (mut mrr, mut tot_ms) = (0.0f64, 0.0f64);
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        let Some(q) = extract_json_str(t, "q") else { continue };
        let gold = extract_json_arr(t, "gold");
        if gold.is_empty() {
            continue;
        }
        let t0 = Instant::now();
        let out = tools::cmd_loc(&q, idx_path, 10, true, &opts)?;
        tot_ms += t0.elapsed().as_secs_f64() * 1000.0;
        let preds: Vec<&str> = out.lines().map(str::trim).filter(|l| !l.is_empty() && *l != "0hit").collect();
        n += 1;
        if let Some(pos) = preds.iter().position(|p| gold.iter().any(|g| g == p)) {
            let rank = pos + 1;
            if rank <= 1 { a1 += 1; }
            if rank <= 5 { a5 += 1; }
            if rank <= 10 { a10 += 1; }
            mrr += 1.0 / rank as f64;
        }
    }
    if n == 0 {
        return Err("no valid cases found".to_string());
    }
    let nf = n as f64;
    Ok(format!(
        "EVAL n={n} Any@1={:.1}% Any@5={:.1}% Any@10={:.1}% MRR={:.4} avg_q={:.2}ms\n",
        100.0 * a1 as f64 / nf,
        100.0 * a5 as f64 / nf,
        100.0 * a10 as f64 / nf,
        mrr / nf,
        tot_ms / nf
    ))
}

fn print_help() {
    println!(
        "zincos b [dir] [-o idx] [-f|--force]                   build (incremental mtime)\n\
         zincos ctx \"<task>\" [-i idx] [-b tokens]               U-shape context + DEPS pack\n\
         zincos sim <sym|term> [-i idx] [-n limit]              RepoFuse analogy finder\n\
         zincos brief \"<goal>\" [-i idx] [-n k] [-b tokens]        one-shot loc+slice+sig briefing\n\
         zincos loc \"<goal>\" [-i idx] [-n limit] [--json]       file->ranked sym->line localization\n\
         zincos q \"<dsl>\" [-i idx]                              graph DSL (a~b~c, *elbow)\n\
         zincos m <file|dir> [limit] [-b tokens]                skeleton / knapsack repo map\n\
         zincos sig <file> | anchor <file:line|sym>             signatures / unique edit anchor\n\
         zincos x <spec> [--file p --sym s] [--lean] [--slice v] [--hint g] [--deps]\n\
         zincos trace [file] [-i idx] | log [file] [-n lines]   stacktrace->graph / log prune\n\
         zincos check [-i idx] -- <cmd...>                      OK or compact log+trace\n\
         zincos mem [add e f | clear | q] [-f file]             episodic error->fix memory\n\
         zincos f [--json] [--hidden] <pat> [dir ...]           find repo-relative files (a|b)\n\
         zincos g [-l|-c|-w|-s|-a|-E|--no-trunc|--code|--hidden] [-C n] [--glob p] <pat> [dir|file ...]\n\
         zincos d [args] | impact [--topo]                      compact diff / change-impact\n\
         zincos cf <target> [-d depth] [-i idx]                 counterfactual blast radius + blind spots\n\
         zincos temporal <path> [-n limit] [-i idx]             co-change + hist tokens + recent commits\n\
         zincos init claude|gemini [--print]                    agent instruction snippet\n\
         zincos serve [-i idx] --stdio|--sock p|--batch f       RAM-resident JSONL server\n\
         zincos mcp [-i idx]                                    MCP JSON-RPC 2.0 server (stdio)\n\
         zincos eval <cases.jsonl> [-i idx]                     local localization benchmark\n\
         zincos s [-i idx] [--json] | gain                      stats / token savings"
    );
}

#[cfg(test)]
mod tests {
    use super::dsl;
    use super::graph::{from_b36, to_b36, Graph, Kind, Op};
    use super::scan;
    use super::tools;
    use std::fs;
    use std::path::Path;

    #[test]
    fn b36_roundtrip() {
        for n in [0u32, 1, 9, 10, 35, 36, 1295, 99999] {
            assert_eq!(from_b36(&to_b36(n)), Some(n));
        }
    }

    #[test]
    fn dsl_path_compression_and_ops() {
        let mut g = Graph::default();
        let a = g.add_node(Kind::File, "main".into(), "src/very/long/dir/main.rs".into(), 1);
        let b = g.add_node(Kind::Fn, "parseCfg".into(), "src/very/long/dir/main.rs".into(), 10);
        let c = g.add_node(Kind::Class, "Store".into(), "src/very/long/dir/db.rs".into(), 5);
        g.add_edge(a, Op::Import, b);
        g.add_edge(b, Op::Call, c);

        let search = dsl::eval(&g, "?parse").unwrap();
        assert!(search.contains("1:f:parseCfg@src/very/long/dir/main.rs#10"));

        let out_bfs = dsl::eval(&g, ">0:2").unwrap();
        assert!(out_bfs.contains("p0=src/very/long/dir/"));
        assert!(out_bfs.contains("@=#10"));
        assert!(out_bfs.contains("0:i1 1:>2"));

        let in_bfs = dsl::eval(&g, "<2:2").unwrap();
        assert!(in_bfs.contains("1:>2") && in_bfs.contains("0:i1"));

        let path = dsl::eval(&g, "0~2").unwrap();
        assert!(path.contains("0:i1 1:>2"));

        let hubs = dsl::eval(&g, "#2").unwrap();
        assert!(hubs.contains("parseCfg") && hubs.contains("D2"));

        let classes = dsl::eval(&g, "@C").unwrap();
        assert!(classes.contains("2:C:Store"));
    }

    #[test]
    fn map_extract_grep_work() {
        let tmp = std::env::temp_dir().join("zincos_v2_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        let py = tmp.join("src/auth.py");
        fs::write(
            &py,
            "class AuthMgr:\n    pass\n\ndef verify_token(x):\n    # verbose comment\n\n    if x:\n        return True\n    return False\n",
        )
        .unwrap();

        let m = tools::cmd_map(&py, 20, None).unwrap();
        assert!(m.contains("L1:C:AuthMgr") && m.contains("L4:f:verify_token"));

        let ex = tools::cmd_extract(&format!("{}:verify_token", py.display()), Path::new("nope"), false, None, None).unwrap();
        assert!(ex.contains("def verify_token") && ex.contains("return False") && ex.contains("# verbose comment"));

        let ex_lean = tools::cmd_extract(&format!("{}:verify_token", py.display()), Path::new("nope"), true, None, None).unwrap();
        assert!(ex_lean.contains("def verify_token") && !ex_lean.contains("# verbose comment") && ex_lean.len() < ex.len());

        let ex_slice = tools::cmd_extract(&format!("{}:verify_token", py.display()), Path::new("nope"), false, Some("x"), None).unwrap();
        assert!(ex_slice.contains("def verify_token") && ex_slice.contains("if x:"));

        let ex_hint = tools::cmd_extract(&format!("{}:verify_token", py.display()), Path::new("nope"), false, None, Some("return")).unwrap();
        assert!(ex_hint.contains("return True") && ex_hint.contains("[+"));

        let sig = tools::cmd_sig(&py).unwrap();
        assert!(sig.contains("def verify_token(x):") && !sig.contains("return False"));

        // BM25 camelCase/snake_case + PPR + k-core + loc
        let g = scan::scan_dir(&tmp);
        let q_bm = dsl::eval(&g, "?auth token").unwrap();
        assert!(q_bm.contains("verify_token") || q_bm.contains("AuthMgr"));
        let q_ppr = dsl::eval(&g, "*verify token:3").unwrap();
        assert!(q_ppr.contains("verify_token"));
        let q_kc = dsl::eval(&g, "^5").unwrap();
        assert!(q_kc.contains(":k"));
        let idx_loc = tmp.join("loc.idx");
        g.save(&idx_loc).unwrap();
        let loc_out = tools::cmd_loc("verify token", &idx_loc, 5, false, &tools::LocOpts::default()).unwrap();
        assert!(loc_out.contains("src/auth.py ->") && loc_out.contains("verify_token"));
        let loc_coarse = tools::cmd_loc("verify token", &idx_loc, 5, true, &tools::LocOpts::default()).unwrap();
        assert!(loc_coarse.contains("src/auth.py") && !loc_coarse.contains("->"));

        let gp = tools::cmd_grep("verify_token", &tmp).unwrap();
        assert!(gp.out.contains("src/auth.py") && gp.out.contains("4:def verify_token") && gp.hits >= 1);

        let g = scan::scan_dir(&tmp);
        let idx = tmp.join("idx");
        g.save(&idx).unwrap();
        let loaded = Graph::load(&idx).unwrap();
        assert_eq!(loaded.nodes.len(), g.nodes.len());
        assert_eq!(loaded.edges.len(), g.edges.len());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn z2_lossless_b36_ops() {
        let mut g = Graph::default();
        for i in 0..40u32 {
            g.add_node(Kind::File, format!("f{i}"), format!("src/f{i}.py"), 1);
        }
        // IDs 13=d, 14=e, 18=i, 33=x collide with op chars in the old Z1 format!
        g.add_edge(13, Op::Import, 14);
        g.add_edge(14, Op::Call, 18);
        g.add_edge(18, Op::Extend, 33);
        g.add_edge(33, Op::Define, 13);
        let idx = std::env::temp_dir().join("zincos_z2_lossless.idx");
        g.save(&idx).unwrap();
        let loaded = Graph::load(&idx).unwrap();
        assert_eq!(loaded.edges.len(), g.edges.len());
        assert_eq!(loaded.edges, g.edges);
        let _ = fs::remove_file(&idx);
    }

    #[test]
    fn loc_dqp_head_probe_consensus() {
        // Full-text goal: head carries the sharp lexical signal ("auth login"),
        // tail carries extra prose; the head-probe consensus must keep the
        // head-match file on top (full-text dilution alone would blur it).
        let tmp = std::env::temp_dir().join("zincos_dqp_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::create_dir_all(tmp.join("other")).unwrap();
        fs::write(
            tmp.join("src/auth.py"),
            "class AuthMgr:\n    def login(user, pw):\n        return True\n",
        )
        .unwrap();
        fs::write(
            tmp.join("other/misc.py"),
            "def misc(a, b):\n    return a + b\n",
        )
        .unwrap();

        let g = scan::scan_dir_with_inv(&tmp, Some(&tmp.join("dqp.idx.inv")));
        let idx = tmp.join("dqp.idx");
        g.save(&idx).unwrap();

        let head = "auth login password session cookie middleware issue description ".repeat(12);
        let goal = format!("{head}plus long tail prose with unrelated words about deployment and performance and many more words here to fill space beyond the head region of the issue text");
        assert!(goal.len() > 600);

        // head_probe: first 24 word tokens, >=3 chars, capped at head-600.
        let probe = tools::head_probe(&goal);
        let probe_toks: Vec<&str> = probe.split(' ').collect();
        assert_eq!(probe_toks.len(), 24);
        assert!(probe_toks[0] == "auth");

        let out = tools::cmd_loc(&goal, &idx, 5, true, &tools::LocOpts::default()).unwrap();
        let lines: Vec<&str> = out.lines().filter(|l| !l.is_empty() && *l != "0hit").collect();
        assert!(
            lines.first().is_some_and(|l| l.contains("src/auth.py")),
            "head-probe failed to keep sharp top-1: {out}"
        );

        // Short-goal behavior unchanged: "auth login" finds auth.py first.
        let out_short = tools::cmd_loc("auth login", &idx, 5, true, &tools::LocOpts::default()).unwrap();
        assert!(
            out_short.lines().take(3).any(|l| l.contains("src/auth.py")),
            "short-goal regression: {out_short}"
        );

        // Cascade mechanism (dedicated fixture: 1 sharp match + 7 generic files).
        let tmp2 = std::env::temp_dir().join("zincos_casc_test");
        let _ = fs::remove_dir_all(&tmp2);
        fs::create_dir_all(tmp2.join("src")).unwrap();
        fs::write(
            tmp2.join("src/auth.py"),
            "class AuthMgr:\n    def login(user, pw):\n        return True\n",
        )
        .unwrap();
        for i in 0..7 {
            fs::write(
                tmp2.join(format!("gen{i}.py")),
                format!("def generic_fn_{i}(a, b):\n    return a + b\n"),
            )
            .unwrap();
        }
        let g2 = scan::scan_dir_with_inv(&tmp2, Some(&tmp2.join("casc.idx.inv")));
        let idx2 = tmp2.join("casc.idx");
        g2.save(&idx2).unwrap();

        // Read the intrinsic confidence of a vague query, then verify the
        // --cascade K2 decision is exactly what the confidence dictates.
        let opts_conf = tools::LocOpts { conf: true, ..Default::default() };
        let out_conf = tools::cmd_loc("generic function returns sum", &idx2, 3, true, &opts_conf).unwrap();
        let conf_line = out_conf.lines().next().unwrap();
        assert!(conf_line.starts_with("zconf="), "missing zconf header: {out_conf}");
        let top: f32 = conf_line["zconf=".len()..].split(':').next().unwrap().parse().unwrap();
        let opts_casc = tools::LocOpts { cascade: Some(50), ..Default::default() };
        let out_casc = tools::cmd_loc("generic function returns sum", &idx2, 3, true, &opts_casc).unwrap();
        let got = out_casc.lines().filter(|l| !l.is_empty() && !l.starts_with("zconf=")).count();
        if top < 0.97 {
            assert!(got > 3, "cascade should expand past limit (top={top}): {out_casc}");
        } else {
            assert!(got <= 3, "cascade must respect limit when confident (top={top}): {out_casc}");
        }

        // Without --cascade the behavior is unchanged: never more than `limit`.
        let out_plain = tools::cmd_loc("generic function returns sum", &idx2, 3, true, &tools::LocOpts::default()).unwrap();
        assert!(out_plain.lines().filter(|l| !l.is_empty() && !l.starts_with("zconf=")).count() <= 3);
        let _ = fs::remove_dir_all(&tmp2);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn grep_cli_ux_contract() {
        let tmp = std::env::temp_dir().join("zincos_g_ux_test");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::create_dir_all(tmp.join("target")).unwrap();
        fs::create_dir_all(tmp.join("gen")).unwrap();
        let long = format!("fn alpha() {{ let x = \"{}\"; }}\n", "z".repeat(140));
        fs::write(tmp.join("src/a.rs"), format!("{long}fn beta() {{}}\n")).unwrap();
        fs::write(tmp.join("target/t.rs"), "fn alpha() {}\n").unwrap();
        fs::write(tmp.join("gen/g.rs"), "fn alpha() {}\n").unwrap();
        fs::write(tmp.join(".gitignore"), "/gen\n").unwrap();

        // hit: footer present, snippet cut marked, target/ and .gitignore'd gen/ excluded
        let r = tools::cmd_grep("alpha", &tmp).unwrap();
        assert_eq!(r.hits, 1);
        assert!(r.out.contains("src/a.rs") && !r.out.contains("target/") && !r.out.contains("gen/"));
        assert!(r.out.contains('…') && r.out.contains("-- 1 hits in 1 / 1 files") && r.out.contains("cut at 120"));

        // alternation `alpha|beta` now matches both lines
        let r = tools::cmd_grep("alpha|beta", &tmp).unwrap();
        assert_eq!(r.hits, 2);
        assert!(r.out.contains("-- 2 hits in 1 / 1 files"));

        // true miss: rc=1 path (hits==0) with explicit footer
        let r = tools::cmd_grep("no_such_symbol_xyz", &tmp).unwrap();
        assert_eq!(r.hits, 0);
        assert!(r.out.contains("-- 0 hits / 1 files"));

        // -l, -c, -w, -C 1, --glob
        let r_l = tools::cmd_grep_opts("alpha", &tmp, &tools::GrepOpts { files_only: true, ..Default::default() }).unwrap();
        assert!(r_l.out.starts_with("src/a.rs\n-- 1 hits"));
        let r_c = tools::cmd_grep_opts("alpha|beta", &tmp, &tools::GrepOpts { count_only: true, ..Default::default() }).unwrap();
        assert!(r_c.out.contains("src/a.rs: 2"));
        let r_w = tools::cmd_grep_opts("bet", &tmp, &tools::GrepOpts { word: true, ..Default::default() }).unwrap();
        assert_eq!(r_w.hits, 0);
        let r_ctx = tools::cmd_grep_opts("beta", &tmp, &tools::GrepOpts { context: 1, ..Default::default() }).unwrap();
        assert!(r_ctx.out.contains("1-") && r_ctx.out.contains("2:"));

        // single file as 2nd arg (extension-agnostic: explicit file is always read)
        let r = tools::cmd_grep("beta", &tmp.join("src/a.rs")).unwrap();
        assert_eq!(r.hits, 1);
        assert!(r.out.starts_with("a.rs\n") && r.out.contains("-- 1 hits in 1 / 1 files"));

        // missing path -> error (rc=2 in main)
        assert!(tools::cmd_grep("x", Path::new("/nao/existe")).unwrap_err().contains("path not found"));

        // per-file hit cap is signalled, and --glob excludes it
        let many: String = (0..9).map(|i| format!("needle {i}\n")).collect();
        fs::write(tmp.join("src/m.rs"), many).unwrap();
        let r = tools::cmd_grep("needle", &tmp).unwrap();
        assert!(r.out.contains("+3h") && r.out.contains("capped at 6"));
        // -a/--all or single-file target lifts the per-file hit cap
        let r_all = tools::cmd_grep_opts("needle", &tmp, &tools::GrepOpts { all_hits: true, ..Default::default() }).unwrap();
        assert!(!r_all.out.contains("+3h") && r_all.out.contains("9:needle 8"));
        let r_single_many = tools::cmd_grep("needle", &tmp.join("src/m.rs")).unwrap();
        assert!(!r_single_many.out.contains("+3h") && r_single_many.out.contains("9:needle 8"));
        let r_g = tools::cmd_grep_opts("needle", &tmp, &tools::GrepOpts { globs: vec!["!*m.rs".into()], ..Default::default() }).unwrap();
        assert_eq!(r_g.hits, 0);

        // argv: unknown flag / extra args rejected, `--` allows dash-patterns, flags parsed
        let v = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert!(super::parse_grep_args(&v(&["foo", "-i", "idx"])).is_err());
        assert!(super::parse_grep_args(&v(&["-l", "-c", "foo"])).is_err());
        assert_eq!(super::parse_grep_args(&v(&["a", "b", "c"])).unwrap().1, vec![std::path::PathBuf::from("b"), std::path::PathBuf::from("c")]);
        assert!(super::parse_grep_args(&v(&[])).is_err());
        let (p, _, o) = super::parse_grep_args(&v(&["-w", "-l", "-C", "2", "--glob", "!*test*", "foo"])).unwrap();
        assert_eq!(p, "foo");
        assert!(o.word && o.files_only && o.context == 2 && o.globs == vec!["!*test*"]);
        assert_eq!(super::parse_grep_args(&v(&["--", "-x", "d"])).unwrap().0, "-x");
        // rg/grep compatibility no-ops (-n, -rn, --line-number) work without error
        let (pn, dn, _) = super::parse_grep_args(&v(&["-n", "needle", "src"])).unwrap();
        assert_eq!(pn.as_str(), "needle");
        assert_eq!(dn, vec![std::path::PathBuf::from("src")]);
        assert!(super::parse_grep_args(&v(&["-E", "def .*\\("])).unwrap().2.regex);
        assert!(super::parse_grep_args(&v(&["--no-trunc", "needle"])).unwrap().2.no_trunc);
        assert_eq!(super::parse_grep_args(&v(&["-rn", "--line-number", "needle"])).unwrap().0, "needle");
        assert!(super::parse_grep_args(&v(&["-a", "needle"])).unwrap().2.all_hits);
        assert!(super::parse_grep_args(&v(&["--all", "needle"])).unwrap().2.all_hits);
        // multi-spec zincos x accepts multiple targets + flags in any order, plus explicit --file/--sym
        let (xs, _, xl, xd, _, xsl, xh) = super::parse_extract_args(&v(&["--lean", "a.py:1-5", "b.py:foo", "--deps", "--slice", "x", "--hint", "auth"])).unwrap();
        assert_eq!(xs, vec!["a.py:1-5", "b.py:foo"]);
        assert!(xl && xd && xsl.as_deref() == Some("x") && xh.as_deref() == Some("auth"));
        let (xf, _, _, _, _, _, _) = super::parse_extract_args(&v(&["--file", "ns:v1/mod:part.rs", "--sym", "Boxed::run"])).unwrap();
        assert_eq!(xf, vec!["ns\\:v1/mod\\:part.rs:Boxed::run"]);
        assert!(super::parse_extract_args(&v(&["--file", "a.rs"])).is_err());
        assert!(super::parse_extract_args(&v(&["--lean"])).is_err());

        // default_build_idx uses .git/zincos/idx inside git repos and .zincos/idx otherwise
        assert_eq!(super::default_build_idx(&tmp), tmp.join(".zincos/idx"));
        fs::create_dir_all(tmp.join(".git")).unwrap();
        assert_eq!(super::default_build_idx(&tmp), tmp.join(".git/zincos/idx"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn json_and_eval_helpers_work() {
        assert_eq!(super::json_esc("a\"b\\c\n"), "a\\\"b\\\\c\\n");
        let line = r#"{"q":"find \"auth\"","gold":["src/a.rs","src/b.rs"]}"#;
        assert_eq!(super::extract_json_str(line, "q").as_deref(), Some("find \"auth\""));
        assert_eq!(super::extract_json_arr(line, "gold"), vec!["src/a.rs", "src/b.rs"]);
        let snip = super::cmd_init("claude", true).unwrap();
        assert!(snip.contains("<!-- zincos -->") && snip.contains("zincos loc"));
        assert!(super::cmd_init("unknown", true).is_err());
    }

    #[test]
    fn cf_and_temporal_cli_helpers_work() {
        let v = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(super::parse_positional_arg(&v(&[]), &["-d", "-i"]), None);
        assert_eq!(super::parse_positional_arg(&v(&["-d", "3"]), &["-d", "-i"]), None);
        assert_eq!(super::parse_positional_arg(&v(&["-i"]), &["-d", "-i"]), None);
        assert_eq!(
            super::parse_positional_arg(&v(&["src/a.rs", "-d", "3", "-i", "x.idx"]), &["-d", "-i"]),
            Some("src/a.rs")
        );
        assert_eq!(
            super::parse_positional_arg(&v(&["-n", "5", "src/b.rs"]), &["-n", "-i"]),
            Some("src/b.rs")
        );

        assert_eq!(super::infer_repo_root(Path::new(".git/zincos/idx")), Path::new("."));
        assert_eq!(super::infer_repo_root(Path::new("/repo/.git/zincos/idx")), Path::new("/repo"));
        assert_eq!(super::infer_repo_root(Path::new(".zincos/idx")), Path::new("."));
        assert_eq!(super::infer_repo_root(Path::new("/repo/.zincos/idx")), Path::new("/repo"));
        assert_eq!(super::infer_repo_root(Path::new("/tmp/custom.idx")), Path::new("."));
    }

    #[test]
    fn parse_build_args_supports_force_and_rejects_unknown_flags() {
        let v = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let (r, _, force) = super::parse_build_args(&v(&[".", "--force"])).unwrap();
        assert_eq!(r, std::path::PathBuf::from("."));
        assert!(force);
        let (r2, out2, force2) = super::parse_build_args(&v(&["-f", "sub", "-o", "/tmp/x.idx"])).unwrap();
        assert_eq!(r2, std::path::PathBuf::from("sub"));
        assert_eq!(out2, std::path::PathBuf::from("/tmp/x.idx"));
        assert!(force2);
        assert!(super::parse_build_args(&v(&["--bogus"])).is_err());
        assert!(super::parse_build_args(&v(&["-o"])).is_err());
    }
}
