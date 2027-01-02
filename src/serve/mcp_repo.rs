use super::bundle::{bundle_path_for, write_bundle};
use super::daemon::json_esc_local;
use super::mcp_envelope::resolve_repo_path;
use crate::session::{file_mtime_ns, SessionId, SessionManager, SessionState};
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

pub(super) use crate::security::{
    infer_repo_root, is_parent_multi_repo_workspace, repo_idx_pair, validate_mcp_repo_dir,
};

/// Auto-build index + ZBND1 bundle on first MCP miss — strictly gated on `<root>/.git`
/// so we never accidentally scan `/` or `$HOME`. Also upgrades legacy pre-ZINV3 / missing-bundle
/// indexes automatically when `<root>/.git` exists.
pub(super) fn ensure_mcp_idx(idx_path: &Path) -> Result<(), String> {
    if idx_path.exists() {
        let bnd = bundle_path_for(idx_path);
        if bnd.is_file() {
            return Ok(());
        }
        let inv = PathBuf::from(format!("{}.inv", idx_path.display()));
        if let Ok(mut f) = File::open(&inv) {
            let mut magic = [0u8; 5];
            if f.read_exact(&mut magic).is_ok() && &magic == b"ZINV3" {
                return Ok(());
            }
        }
        if let Some(root) = infer_repo_root(idx_path) {
            if root.join(".git").exists() {
                return rebuild_mcp_idx(idx_path);
            }
        }
        return Ok(());
    }
    rebuild_mcp_idx(idx_path)
}

pub(super) fn rebuild_mcp_idx(idx_path: &Path) -> Result<(), String> {
    let Some(root) = infer_repo_root(idx_path) else {
        return Err(format!(
            "Index not ready at {}. Run `zincos b .` first.",
            idx_path.display()
        ));
    };
    if !root.join(".git").exists() {
        return Err(format!(
            "No .git directory at {}. Pass explicit `repo` parameter or run `zincos b <dir>` first.",
            root.display()
        ));
    }
    if let Some(parent) = idx_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let inv = PathBuf::from(format!("{}.inv", idx_path.display()));
    let g = crate::scan::scan_dir_with_inv(&root, Some(&inv));
    g.save(idx_path).map_err(|e| format!("save idx:{e}"))?;
    let hist = PathBuf::from(format!("{}.hist", idx_path.display()));
    crate::intel::build_hist_index(&root, &hist);
    if let Err(e) = write_bundle(idx_path) {
        let _ = fs::remove_file(bundle_path_for(idx_path));
        return Err(format!("write bundle: {e}"));
    }
    let mt_path = PathBuf::from(format!("{}.mtimes", idx_path.display()));
    let manifest = format!(
        "{}{}",
        crate::security::format_mtimes_header(&root, crate::INDEX_SCHEMA_VER),
        crate::intel::compute_manifest(&root)
    );
    let _ = fs::write(&mt_path, manifest);
    Ok(())
}

/// Validate explicit `repo` argument if supplied.
/// Returns `Ok(None)` when absent/null, `Ok(Some(canon_dir))` when valid, or `Err((is_invalid_param, msg))`.
pub(super) fn parse_explicit_repo_arg(
    args: &crate::json::Value,
) -> Result<Option<PathBuf>, (bool, String)> {
    match args.get("repo") {
        None | Some(crate::json::Value::Null) => Ok(None),
        Some(crate::json::Value::Str(s)) if !s.trim().is_empty() => {
            let p = PathBuf::from(s.trim());
            let canon = crate::security::canonicalize_clean(&p)
                .map_err(|_| (false, format!("repo root not found: {}", p.display())))?;
            if !canon.is_dir() {
                return Err((
                    false,
                    format!("repo root is not a directory: {}", p.display()),
                ));
            }
            validate_mcp_repo_dir(&canon).map_err(|e| (false, e))?;
            Ok(Some(canon))
        }
        Some(_) => Err((
            true,
            "invalid param 'repo': expected non-empty string".to_string(),
        )),
    }
}

/// Unified repo resolution for MCP tools (`explicit repo > session repo > abs-path repo > default_idx repo > error`).
pub(super) fn resolve_mcp_repo_for_tool(
    default_idx: &Path,
    session: &SessionState,
    explicit_repo: Option<&Path>,
    abs_hints: &[PathBuf],
) -> Result<(PathBuf, PathBuf), String> {
    if let Some(repo) = explicit_repo {
        return Ok(repo_idx_pair(repo.to_path_buf()));
    }
    if let Some(ref srepo) = session.active_repo {
        if srepo.is_dir() {
            return Ok(repo_idx_pair(srepo.clone()));
        }
    }
    for hint in abs_hints {
        if hint.is_absolute() {
            if let Some(inferred) = crate::grep::find_repo_root_ancestry(hint) {
                let canon = crate::security::canonicalize_clean(&inferred).unwrap_or(inferred);
                validate_mcp_repo_dir(&canon)?;
                return Ok(repo_idx_pair(canon));
            }
        }
    }
    let inferred_default = infer_repo_root(default_idx);
    // If an explicit custom index file was supplied (`zincos mcp -i /tmp/.../foo.idx`) and exists,
    // honor it even when launched from a multi-repo parent workspace.
    if inferred_default.is_none() && default_idx.is_file() {
        let root = default_idx
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let canon = crate::security::canonicalize_clean(&root).unwrap_or(root);
        return Ok((default_idx.to_path_buf(), canon));
    }
    let default_root = inferred_default.unwrap_or_else(|| PathBuf::from("."));
    let canon_default =
        crate::security::canonicalize_clean(&default_root).unwrap_or(default_root.clone());
    if is_parent_multi_repo_workspace(&canon_default) {
        // The index the caller named is why it is here at all: a server started with
        // `-i /nope/idx` from a workspace that is not a repository was told only about
        // the workspace, so the one path it had typed never came back.
        let idx_note = if default_idx.is_file() {
            String::new()
        } else {
            format!("; no index at {}", default_idx.display())
        };
        return Err(format!(
            "missing repository context: pass explicit 'repo' parameter (workspace '{}' is not a repository{idx_note})",
            canon_default.display()
        ));
    }
    validate_mcp_repo_dir(&canon_default)?;
    Ok((default_idx.to_path_buf(), canon_default))
}

pub(super) fn normalize_output_header_path(out: String, abs_path: &Path, rel: &str) -> String {
    let abs_s = abs_path.to_string_lossy();
    if let Some(rest) = out.strip_prefix(abs_s.as_ref()) {
        return format!("{rel}{rest}");
    }
    out
}

pub(super) fn mcp_tools_list_json() -> &'static str {
    concat!(
        r#"{"tools":["#,
        r#"{"name":"zincos_brief","description":"Start here. One-shot briefing for a task or bug report: ranked candidate files, a lean slice of the most likely symbol, and its signatures, within a hard token budget -- it replaces the separate loc -> sig -> read calls. If the answer says `-- low conf`, confirm the file with zincos_grep before reading code.","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (auto-indexes if .git exists)."},"n":{"type":"integer","default":3},"budget":{"type":"integer","default":1500},"concise":{"type":"boolean","default":false},"exact":{"type":"boolean","default":false},"delta":{"type":"boolean","default":false},"plan":{"type":"boolean","default":false},"prefetch":{"type":"boolean","default":false},"sid":{"type":"integer"},"envelope":{"type":"boolean","default":false},"ack_seq":{"type":"integer"},"mode":{"type":"string","enum":["full","delta"]},"scope":{"type":"string"}},"required":["query"]}},"#,
        r#"{"name":"zincos_loc","description":"Ranked candidate files with their symbol names and line numbers for a task or bug report (BM25F + PPR + co-change, RAM-resident, auto-indexes if .git exists). Use when you want the list without a body. Next: zincos_extract with the `file:sym` it printed.","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"n":{"type":"integer","default":10},"coarse":{"type":"boolean","default":false},"exact":{"type":"boolean","default":false},"delta":{"type":"boolean","default":false},"plan":{"type":"boolean","default":false},"prefetch":{"type":"boolean","default":false},"sid":{"type":"integer"},"envelope":{"type":"boolean","default":false},"ack_seq":{"type":"integer"},"mode":{"type":"string","enum":["full","delta"]},"scope":{"type":"string"}},"required":["query"]}},"#,
        r#"{"name":"zincos_ctx","description":"U-shaped context pack within a token budget: the top files, their signatures, and the dependencies between them. Use when the shape of a module matters more than one symbol; use zincos_brief when you want the code that most likely holds the edit.","inputSchema":{"type":"object","properties":{"task":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"budget":{"type":"integer","default":2000},"delta":{"type":"boolean","default":false},"plan":{"type":"boolean","default":false},"sid":{"type":"integer"},"envelope":{"type":"boolean","default":false},"ack_seq":{"type":"integer"},"mode":{"type":"string","enum":["full","delta"]},"scope":{"type":"string"}},"required":["task"]}},"#,
        r#"{"name":"zincos_sig","description":"Signatures and types of a file, without bodies -- the cheap way to see what a file offers before reading any of it. With compact=false each row also carries the doc sentence that explains the symbol, which is often the answer on its own.","inputSchema":{"type":"object","properties":{"path":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (explicit repo overrides session/default)."},"compact":{"type":"boolean","default":true},"sid":{"type":"integer"}},"required":["path"]}},"#,
        r#"{"name":"zincos_extract","description":"Read code: one or more `file:sym`, `file:a-b` line ranges, or base36 ids from zincos_loc, in a single call, with optional lean pruning, variable slice, or goal hint. Pass the spelling the previous answer printed -- a bare basename resolves when it names exactly one indexed file, and a miss lists the file's definitions.","inputSchema":{"type":"object","properties":{"spec":{"type":"string","description":"Single target spec: file:sym, file:a-b, file:line, or base36 id from zincos_loc."},"specs":{"type":"array","items":{"type":"string"},"description":"Batch of target specs to extract in one call."},"lean":{"type":"boolean","default":true},"slice":{"type":"string","description":"Optional variable name for slicing."},"hint":{"type":"string","description":"Optional goal hint for line pruning."},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"delta":{"type":"boolean","default":false},"sid":{"type":"integer"},"envelope":{"type":"boolean","default":false},"ack_seq":{"type":"integer"},"mode":{"type":"string","enum":["full","delta"]},"scope":{"type":"string"}}}},"#,
        r#"{"name":"zincos_anchor","description":"The smallest block of lines around file:line or file:symbol that appears exactly once in the file -- what to quote when you are about to edit, so the patch applies on the first try. Use it before writing a change; use zincos_extract when you want to read the code.","inputSchema":{"type":"object","properties":{"target":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (explicit repo overrides session/default)."},"sid":{"type":"integer"}},"required":["target"]}},"#,
        r#"{"name":"zincos_impact","description":"What a change touches: for the current git diff (or the refs you pass), the callers, the files that usually change with these, and which affected symbols have no test. Use it before you call a change done, to find the tests that matter; use zincos_counterfactual for a change you have not made yet.","inputSchema":{"type":"object","properties":{"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"topo":{"type":"boolean","default":false},"sid":{"type":"integer"}}}},"#,
        r#"{"name":"zincos_grep","description":"Fast literal or regex search (case-insensitive by default, a|b alternation, multi-path, globs, context). Use it for text that is not an identifier -- error messages, config keys -- or to confirm a file after `-- low conf`.","inputSchema":{"type":"object","properties":{"pattern":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (explicit repo overrides session/default)."},"path":{"type":"string","default":"."},"paths":{"type":"array","items":{"type":"string"},"description":"Optional list of directories/files to search (overrides path)."},"files_only":{"type":"boolean","default":false,"description":"Emit matching file paths only (-l; mutually exclusive with count)."},"count":{"type":"boolean","default":false,"description":"Emit hit counts per file (-c; mutually exclusive with files_only)."},"code_only":{"type":"boolean","default":false},"hidden":{"type":"boolean","default":false,"description":"Include hidden files/dirs while still excluding .git, .gitignore, and secrets."},"all":{"type":"boolean","default":false,"description":"Disable 6-hit per-file cap (auto-on for single-file path)."},"rank":{"type":"boolean","default":false},"per_file":{"type":"integer","default":0},"regex":{"type":"boolean","default":false,"description":"Opt-in bounded Thompson-NFA regex (., [], *, +, ?, {m,n}, ^, $, \\b/\\B, |, (...), (?:...), \\d/\\w/\\s)."},"glob":{"type":"string","description":"Include glob (or !<pat> to exclude)."},"globs":{"type":"array","items":{"type":"string"},"description":"Repeatable include/exclude globs (prefix ! to exclude)."},"context":{"type":"integer","default":0,"minimum":0,"maximum":5,"description":"Context lines around each hit (max 5)."},"whole_word":{"type":"boolean","default":false},"case_sensitive":{"type":"boolean","default":false},"no_trunc":{"type":"boolean","default":false,"description":"Do not truncate matching lines at 120 chars."},"sid":{"type":"integer"}},"required":["pattern"]}},"#,
        r#"{"name":"zincos_find","description":"Fast file path search (a|b alternation, --all, include/exclude globs; the pattern is optional when a glob is set). Use it when you know a name but not where it lives.","inputSchema":{"type":"object","properties":{"pattern":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (explicit repo overrides session/default)."},"path":{"type":"string","default":"."},"paths":{"type":"array","items":{"type":"string"},"description":"Optional list of directories/files to search (overrides path)."},"hidden":{"type":"boolean","default":false,"description":"Include hidden files/dirs while still excluding .git, .gitignore, and secrets."},"all":{"type":"boolean","default":false,"description":"Return all matching files instead of capping output at 50."},"glob":{"type":"string","description":"Include glob (or !<pat> to exclude)."},"globs":{"type":"array","items":{"type":"string"},"description":"Repeatable include/exclude globs (prefix ! to exclude)."},"sid":{"type":"integer"}}}},"#,
        r#"{"name":"zincos_memory","description":"Per-repo task memory: action=add stores a note under a key, recall returns what was stored for a similar task, clear empties it (task_mem.tsv). Use it to carry a finding across sessions instead of deriving it again.","inputSchema":{"type":"object","properties":{"action":{"type":"string","enum":["add","recall","clear"]},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"goal":{"type":"string"},"query":{"type":"string"},"summary":{"type":"string"},"paths":{"type":"array","items":{"type":"string"}},"limit":{"type":"integer","default":5},"sid":{"type":"integer"}},"required":["action"]}},"#,
        r#"{"name":"zincos_counterfactual","description":"Hypothetical blast radius for a file or symbol you have not touched: reverse dependencies, tests, co-change peers, and the blind spots the graph cannot see (dynamic dispatch, reflection, config). Use it to choose between two designs before writing either.","inputSchema":{"type":"object","properties":{"target":{"type":"string","description":"File path or symbol name to simulate."},"depth":{"type":"integer","default":2,"minimum":1,"maximum":4},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"sid":{"type":"integer"}},"required":["target"]}},"#,
        r#"{"name":"zincos_temporal","description":"Why this file changes: the recent commits that touched it, the files that change with it, and the words its commit messages reuse. Use it to guess where a bug report came from, or which area a feature request belongs to, when the code alone does not say.","inputSchema":{"type":"object","properties":{"path":{"type":"string","description":"Repository-relative file path."},"limit":{"type":"integer","default":10,"minimum":1,"maximum":20},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"sid":{"type":"integer"}},"required":["path"]}},"#,
        r#"{"name":"zincos_relations","description":"The semantic edges of one symbol -- incoming or outgoing -- with their kinds (calls, imports, inherits, implements) and evidence, in canonical order. Use it to see what a symbol is built on; use zincos_sem_impact to see what would break.","inputSchema":{"type":"object","properties":{"symbol":{"type":"string","description":"Bare, qualified (Type::method), file-scoped (path:sym), or canonical_key symbol query."},"incoming":{"type":"boolean","default":false},"kind":{"type":"string","description":"Optional edge relation kind filter."},"limit":{"type":"integer","default":50,"minimum":1,"maximum":500},"format":{"type":"string","enum":["json","text"],"default":"json"},"rebuild":{"type":"boolean","default":false},"repo":{"type":"string","description":"Optional repo root path (explicit repo overrides session/default)."},"sid":{"type":"integer"}},"required":["symbol"]}},"#,
        r#"{"name":"zincos_explain","description":"Why the graph believes what it believes about a symbol: the extraction rule, the resolution it chose, the evidence at file:line, and the alternatives it rejected. Use it when an answer looks wrong and you need to know whether the code or the index is at fault.","inputSchema":{"type":"object","properties":{"symbol":{"type":"string","description":"Source symbol query."},"target":{"type":"string","description":"Optional target symbol query."},"kind":{"type":"string","description":"Optional edge relation kind filter."},"limit":{"type":"integer","default":50,"minimum":1,"maximum":500},"format":{"type":"string","enum":["json","text"],"default":"json"},"rebuild":{"type":"boolean","default":false},"repo":{"type":"string","description":"Optional repo root path (explicit repo overrides session/default)."},"sid":{"type":"integer"}},"required":["symbol"]}},"#,
        r#"{"name":"zincos_sem_impact","description":"Everything reachable upstream of a symbol through incoming semantic edges, depth 1 to 6, with provenance per hop. It answers what breaks if this changes without running the build; zincos_relations answers the opposite direction.","inputSchema":{"type":"object","properties":{"symbol":{"type":"string","description":"Target symbol query."},"depth":{"type":"integer","default":2,"minimum":1,"maximum":6},"limit":{"type":"integer","default":50,"minimum":1,"maximum":500},"format":{"type":"string","enum":["json","text"],"default":"json"},"rebuild":{"type":"boolean","default":false},"repo":{"type":"string","description":"Optional repo root path (explicit repo overrides session/default)."},"sid":{"type":"integer"}},"required":["symbol"]}},"#,
        r#"{"name":"zincos_session","description":"Session state for this server. action=open returns a `sid` (integer) to pass as `sid` on later calls; status reports the context ledger (bytes delivered vs saved), cache hits and the low-conf streak. It is what makes a `delta` answer possible: `zincos_brief` with envelope=true returns only what changed since the previous answer on the same sid, and asks for `ack_seq` once the previous `sequence` is acked. Open once at the start, reuse the number, and read `full_reason` when an answer comes back full.","inputSchema":{"type":"object","properties":{"action":{"type":"string","enum":["status","reset","save","load","open","close","metrics"],"default":"status","description":"Session operation: status (default), reset, save, load, open, close, or metrics."},"repo":{"type":"string","description":"Optional repo root path (on open/status: binds or reports repo; on reset: invalidates only that repo's ledger and comp_cache)."},"session_id":{"type":"string","description":"Optional session ID for save/load (default: \"default\")."},"sid":{"type":"integer"},"ttl_secs":{"type":"integer"}}}},"#,
        r#"{"name":"zincos_map","description":"One screen of a repository's shape when you have never seen it: entry points first, then files by how much information their definitions carry, each row naming its most informative symbols and `(+N)` for the rest, and a closing line that says which directories the cut-off left out. Use it before any search when the question is \"where would this live?\"; use zincos_loc when the question already names the behaviour.","inputSchema":{"type":"object","properties":{"dir":{"type":"string","description":"Directory to map, repo-relative (default '.')."},"limit":{"type":"integer","default":60,"description":"Maximum rows."},"budget":{"type":"integer","description":"Optional token budget for the whole map."},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"sid":{"type":"integer"}},"required":[]}},"#,
        r#"{"name":"zincos_diagnose","description":"Turn a failing output you already have into the lines that matter: ANSI stripped, duplicate frames collapsed, dependency noise dropped, then TRACE names the file and symbol of every frame the index knows. Nothing is executed -- paste the log, the traceback or the compiler output. Start here instead of reading 400 lines of test output; if it answers `0frame`, the failure names no file the index has and the whole log is the short answer.","inputSchema":{"type":"object","properties":{"text":{"type":"string","description":"The raw output: test log, traceback, compiler or lint errors."},"max_lines":{"type":"integer","default":40},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"sid":{"type":"integer"}},"required":["text"]}}"#,
        r#"]}"#
    )
}

pub(super) fn mcp_error(id: &str, code: i32, msg: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":{code},"message":"{}"}}}}"#,
        json_esc_local(msg)
    )
}

pub(super) fn mcp_tool_result(id: &str, text: &str, is_error: bool) -> String {
    mcp_tool_result_with(id, text, is_error, None)
}

/// `structured` is already-serialised JSON for the same answer, emitted beside the text.
/// A caller that can read fields does not have to re-parse `path -> sym@line` out of the
/// prose, and a caller that cannot ignores the field -- which is why this is additive
/// rather than a second shape of the same tool.
pub(super) fn mcp_tool_result_with(
    id: &str,
    text: &str,
    is_error: bool,
    structured: Option<&str>,
) -> String {
    match structured {
        Some(json) => format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"content":[{{"type":"text","text":"{}"}}],"structuredContent":{json},"isError":{is_error}}}}}"#,
            json_esc_local(text)
        ),
        None => format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"content":[{{"type":"text","text":"{}"}}],"isError":{is_error}}}}}"#,
            json_esc_local(text)
        ),
    }
}

pub(super) fn req_str<'a>(args: &'a crate::json::Value, key: &str) -> Result<&'a str, String> {
    match args.get(key) {
        Some(crate::json::Value::Str(s)) if !s.is_empty() => Ok(s.as_str()),
        Some(_) => Err(format!("invalid param '{key}': expected non-empty string")),
        None => Err(format!("missing required param '{key}'")),
    }
}

pub(super) fn opt_usize(
    args: &crate::json::Value,
    key: &str,
    default: usize,
) -> Result<usize, String> {
    match args.get(key) {
        None | Some(crate::json::Value::Null) => Ok(default),
        Some(v) => v
            .as_usize()
            .ok_or_else(|| format!("invalid param '{key}': expected non-negative integer")),
    }
}

pub(super) fn opt_bool(
    args: &crate::json::Value,
    key: &str,
    default: bool,
) -> Result<bool, String> {
    match args.get(key) {
        None | Some(crate::json::Value::Null) => Ok(default),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| format!("invalid param '{key}': expected boolean")),
    }
}

pub(super) fn opt_str<'a>(
    args: &'a crate::json::Value,
    key: &str,
) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(crate::json::Value::Null) => Ok(None),
        Some(crate::json::Value::Str(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("invalid param '{key}': expected string")),
    }
}

pub(super) fn opt_exact(args: &crate::json::Value, q: &str) -> Result<bool, String> {
    match args.get("exact") {
        None | Some(crate::json::Value::Null) => Ok(crate::planner::plan_retrieval(q, 0, false)
            .strategy
            == crate::planner::QueryStrategy::ExactSymbol),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| "invalid param 'exact': expected boolean".to_string()),
    }
}

pub(super) fn opt_u64_opt(args: &crate::json::Value, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(crate::json::Value::Null) => Ok(None),
        Some(crate::json::Value::Num(n))
            if n.is_finite() && *n >= 0.0 && n.fract() == 0.0 && *n <= u64::MAX as f64 =>
        {
            Ok(Some(*n as u64))
        }
        Some(_) => Err(format!(
            "invalid param '{key}': expected non-negative integer"
        )),
    }
}

pub(super) fn opt_sid(args: &crate::json::Value) -> Result<Option<SessionId>, String> {
    opt_u64_opt(args, "sid").map(|opt| opt.map(SessionId))
}

pub(super) fn resolve_tool_session<'a>(
    mgr: Option<&'a mut SessionManager>,
    default_session: &'a mut SessionState,
    sid: Option<SessionId>,
) -> Result<(&'a mut SessionState, bool), String> {
    match sid {
        None => Ok((default_session, false)),
        Some(id) => match mgr {
            Some(m) => m
                .get_mut(id, SessionManager::now_epoch_s())
                .map(|s| (s, true))
                .map_err(|e| e.to_string()),
            None => Err(format!("unknown session: {}", id.0)),
        },
    }
}

pub(super) fn sanitize_session_id(raw: Option<&str>) -> String {
    let s: String = raw
        .unwrap_or("default")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    if s.is_empty() {
        "default".to_string()
    } else {
        s
    }
}

pub(super) fn session_tsv_path(target_idx: &Path, session_id: &str) -> PathBuf {
    let base = match target_idx.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    base.join("sessions").join(format!("{session_id}.tsv"))
}

pub(super) fn collect_output_paths(tool: &str, out: &str) -> Vec<String> {
    let mut seen = Vec::new();
    let mut push_unique = |path: &str| {
        let p = path.trim();
        if !p.is_empty() && !seen.iter().any(|s| s == p) {
            seen.push(p.to_owned());
        }
    };
    match tool {
        "loc" => {
            for line in out.lines() {
                let trimmed = line.trim();
                if !trimmed.is_empty()
                    && trimmed != "0hit"
                    && !trimmed.starts_with("zconf=")
                    && !trimmed.starts_with("-- ")
                {
                    let path = trimmed
                        .split_once(" -> ")
                        .map(|(f, _)| f)
                        .unwrap_or(trimmed);
                    push_unique(path);
                }
            }
        }
        "brief" => {
            let mut in_loc = false;
            for line in out.lines() {
                if line == "LOC:" {
                    in_loc = true;
                } else if let Some(inner) = line
                    .strip_prefix("SLICE (")
                    .and_then(|s| s.strip_suffix("):"))
                {
                    in_loc = false;
                    let file_s = inner.rsplit_once(':').map(|(f, _)| f).unwrap_or(inner);
                    push_unique(file_s);
                } else if let Some(file_s) = line
                    .strip_prefix("SIG (")
                    .and_then(|s| s.strip_suffix("):"))
                {
                    in_loc = false;
                    push_unique(file_s);
                } else if in_loc {
                    let trimmed = line.trim();
                    if !trimmed.is_empty()
                        && trimmed != "0hit"
                        && !trimmed.starts_with("zconf=")
                        && !trimmed.starts_with("-- ")
                    {
                        let path = trimmed
                            .split_once(" -> ")
                            .map(|(f, _)| f)
                            .unwrap_or(trimmed);
                        push_unique(path);
                    }
                }
            }
        }
        "ctx" => {
            let mut in_deps = false;
            for line in out.lines() {
                if let Some(path) = line.strip_prefix("@ ") {
                    in_deps = false;
                    push_unique(path);
                } else if line == "DEPS:" {
                    in_deps = true;
                } else if line.starts_with("TGT:") || line.starts_with("AGG:") {
                    in_deps = false;
                } else if in_deps {
                    if let Some((_, rest)) = line.trim().split_once('@') {
                        let path = rest.split_once('#').map(|(p, _)| p).unwrap_or(rest);
                        push_unique(path);
                    }
                }
            }
        }
        _ => {}
    }
    seen
}

pub(super) fn collect_output_mtimes(
    tool: &str,
    out: &str,
    repo_root: &Path,
) -> Vec<(String, Option<u128>)> {
    collect_output_paths(tool, out)
        .into_iter()
        .map(|p| {
            let mtime = file_mtime_ns(&resolve_repo_path(repo_root, &p));
            (p, mtime)
        })
        .collect()
}
