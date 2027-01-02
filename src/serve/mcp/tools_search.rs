use super::super::bundle::RamStore;
use super::super::mcp_envelope::*;
use super::super::mcp_repo::*;
use super::{McpToolCtx, ToolDispatch};
use crate::tools;
use std::path::PathBuf;

pub(super) fn handle_search_tool<S: RamStore>(
    tool: &str,
    ctx: &mut McpToolCtx<'_, S>,
) -> ToolDispatch {
    let id = ctx.id;
    let args = ctx.args;
    let idx_path = ctx.idx_path;
    let session = &mut *ctx.session;
    let target_idx = &mut *ctx.target_idx;
    let repo_root = &mut *ctx.repo_root;
    let repo_key = &mut *ctx.repo_key;
    macro_rules! resolve_repo_here {
        () => {{
            let explicit_repo = match parse_explicit_repo_arg(args) {
                Ok(r) => r,
                Err((true, e)) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                Err((false, e)) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            let (resolved_idx, resolved_root) =
                match resolve_mcp_repo_for_tool(idx_path, session, explicit_repo.as_deref(), &[]) {
                    Ok(pair) => pair,
                    Err(e) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
                };
            *target_idx = resolved_idx;
            *repo_root = resolved_root;
            *repo_key = repo_key_str(repo_root);
        }};
    }
    let res: Result<String, String> = match tool {
        "zincos_diagnose" => {
            let text = match req_str(args, "text") {
                Ok(s) => s,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let max_lines = match opt_usize(args, "max_lines", 40) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            resolve_repo_here!();
            Ok(crate::intel::cmd_diagnose(text, target_idx, max_lines))
        }
        "zincos_grep" => {
            let pat = match req_str(args, "pattern") {
                Ok(s) => s,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let mut roots: Vec<PathBuf> = Vec::new();
            if let Some(v) = args.get("paths") {
                match v {
                    crate::json::Value::Null => {}
                    crate::json::Value::Arr(arr) => {
                        for item in arr {
                            match item {
                                crate::json::Value::Str(s) if !s.is_empty() => {
                                    roots.push(PathBuf::from(s));
                                }
                                _ => {
                                    return ToolDispatch::Early(mcp_error(
                                    id,
                                    -32602,
                                    "invalid param 'paths': expected array of non-empty strings",
                                ));
                                }
                            }
                        }
                    }
                    _ => {
                        return ToolDispatch::Early(mcp_error(
                            id,
                            -32602,
                            "invalid param 'paths': expected array of strings",
                        ));
                    }
                }
            }
            if roots.is_empty() {
                let root = match args.get("path") {
                    None | Some(crate::json::Value::Null) => ".",
                    Some(crate::json::Value::Str(s)) if !s.is_empty() => s.as_str(),
                    Some(_) => {
                        return ToolDispatch::Early(mcp_error(
                            id,
                            -32602,
                            "invalid param 'path': expected string",
                        ))
                    }
                };
                roots.push(PathBuf::from(root));
            }
            let files_only = match opt_bool(args, "files_only", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let count_only = match opt_bool(args, "count", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            if files_only && count_only {
                return ToolDispatch::Early(mcp_error(
                    id,
                    -32602,
                    "mutually exclusive options: 'files_only' and 'count' cannot be combined",
                ));
            }
            let explicit_repo = match parse_explicit_repo_arg(args) {
                Ok(r) => r,
                Err((true, e)) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                Err((false, e)) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            let code_only = match opt_bool(args, "code_only", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let hidden = match opt_bool(args, "hidden", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let all_hits = match opt_bool(args, "all", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let rank = match opt_bool(args, "rank", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let per_file = match opt_usize(args, "per_file", 0) {
                Ok(v) => v.min(100),
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let regex = match opt_bool(args, "regex", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let context = match opt_usize(args, "context", 0) {
                Ok(v) => v.min(5),
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let word = match opt_bool(args, "whole_word", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let case_sensitive = match opt_bool(args, "case_sensitive", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let no_trunc = match opt_bool(args, "no_trunc", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let mut globs: Vec<String> = Vec::new();
            if let Some(g) = match opt_str(args, "glob") {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            } {
                globs.push(g.to_string());
            }
            if let Some(v) = args.get("globs") {
                match v {
                    crate::json::Value::Null => {}
                    crate::json::Value::Arr(arr) => {
                        for item in arr {
                            match item {
                                crate::json::Value::Str(s) if !s.is_empty() => {
                                    globs.push(s.clone())
                                }
                                _ => {
                                    return ToolDispatch::Early(mcp_error(
                                    id,
                                    -32602,
                                    "invalid param 'globs': expected array of non-empty strings",
                                ));
                                }
                            }
                        }
                    }
                    _ => {
                        return ToolDispatch::Early(mcp_error(
                            id,
                            -32602,
                            "invalid param 'globs': expected array of strings",
                        ));
                    }
                }
            }
            session.ledger.record_query();
            let opts = tools::GrepOpts {
                files_only,
                count_only,
                code_only,
                hidden,
                all_hits,
                rank,
                per_file,
                regex,
                globs,
                context,
                word,
                case_sensitive,
                no_trunc,
                ..tools::GrepOpts::default()
            };
            let (_, search_root) = match resolve_mcp_repo_for_tool(
                idx_path,
                session,
                explicit_repo.as_deref(),
                &roots,
            ) {
                Ok(pair) => pair,
                Err(e) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            tools::cmd_grep_in_repo(&search_root, &search_root, pat, &roots, &opts).map(|g| g.out)
        }
        "zincos_find" => {
            let pat = match opt_str(args, "pattern") {
                Ok(Some(s)) => s,
                Ok(None) => "",
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let mut targets: Vec<PathBuf> = Vec::new();
            if let Some(v) = args.get("paths") {
                match v {
                    crate::json::Value::Null => {}
                    crate::json::Value::Arr(arr) => {
                        for item in arr {
                            match item {
                                crate::json::Value::Str(s) if !s.is_empty() => {
                                    targets.push(PathBuf::from(s));
                                }
                                _ => {
                                    return ToolDispatch::Early(mcp_error(
                                    id,
                                    -32602,
                                    "invalid param 'paths': expected array of non-empty strings",
                                ));
                                }
                            }
                        }
                    }
                    _ => {
                        return ToolDispatch::Early(mcp_error(
                            id,
                            -32602,
                            "invalid param 'paths': expected array of strings",
                        ));
                    }
                }
            }
            if targets.is_empty() {
                let root = match args.get("path") {
                    None | Some(crate::json::Value::Null) => ".",
                    Some(crate::json::Value::Str(s)) if !s.is_empty() => s.as_str(),
                    Some(_) => {
                        return ToolDispatch::Early(mcp_error(
                            id,
                            -32602,
                            "invalid param 'path': expected string",
                        ))
                    }
                };
                targets.push(PathBuf::from(root));
            }
            let hidden = match opt_bool(args, "hidden", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let all = match opt_bool(args, "all", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let mut globs = Vec::new();
            if let Some(g) = match opt_str(args, "glob") {
                Ok(s) => s,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            } {
                if !g.is_empty() {
                    globs.push(g.to_string());
                }
            }
            if let Some(v) = args.get("globs") {
                match v {
                    crate::json::Value::Null => {}
                    crate::json::Value::Arr(arr) => {
                        for item in arr {
                            match item {
                                crate::json::Value::Str(s) if !s.is_empty() => {
                                    globs.push(s.clone())
                                }
                                _ => {
                                    return ToolDispatch::Early(mcp_error(
                                    id,
                                    -32602,
                                    "invalid param 'globs': expected array of non-empty strings",
                                ));
                                }
                            }
                        }
                    }
                    _ => {
                        return ToolDispatch::Early(mcp_error(
                            id,
                            -32602,
                            "invalid param 'globs': expected array of strings",
                        ));
                    }
                }
            }
            if pat.is_empty() && globs.is_empty() {
                return ToolDispatch::Early(mcp_error(
                    id,
                    -32602,
                    "missing required param 'pattern' (or supply 'glob'/'globs')",
                ));
            }
            let explicit_repo = match parse_explicit_repo_arg(args) {
                Ok(r) => r,
                Err((true, e)) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                Err((false, e)) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            session.ledger.record_query();
            let (_, search_root) = match resolve_mcp_repo_for_tool(
                idx_path,
                session,
                explicit_repo.as_deref(),
                &targets,
            ) {
                Ok(pair) => pair,
                Err(e) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            let fopts = tools::FindOpts { hidden, all, globs };
            tools::cmd_find_in_repo_with_opts(&search_root, &search_root, pat, &targets, &fopts)
                .map(|g| g.out)
        }
        "zincos_memory" => {
            let action = match req_str(args, "action") {
                Ok(s) => s,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            resolve_repo_here!();
            let persist_path = target_idx.parent().map(|p| p.join("task_mem.tsv"));
            match action {
                "add" => {
                    let goal = match req_str(args, "goal") {
                        Ok(s) => s,
                        Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                    };
                    let summary = match req_str(args, "summary") {
                        Ok(s) => s,
                        Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                    };
                    let mut paths = Vec::new();
                    if let Some(v) = args.get("paths") {
                        match v {
                            crate::json::Value::Null => {}
                            crate::json::Value::Arr(arr) => {
                                for item in arr {
                                    match item {
                                        crate::json::Value::Str(s) if !s.is_empty() => {
                                            paths.push(s.clone());
                                        }
                                        _ => {
                                            return ToolDispatch::Early(mcp_error(
                                            id,
                                            -32602,
                                            "invalid param 'paths': expected array of non-empty strings",
                                        ));
                                        }
                                    }
                                }
                            }
                            _ => {
                                return ToolDispatch::Early(mcp_error(
                                    id,
                                    -32602,
                                    "invalid param 'paths': expected array of strings",
                                ));
                            }
                        }
                    }
                    let index_gen = session.repo_generation(repo_key);
                    session.ledger.record_query();
                    session
                        .memory
                        .add(
                            repo_key,
                            goal,
                            summary,
                            paths,
                            index_gen,
                            persist_path.as_deref(),
                        )
                        .map(|entry| {
                            let p = if entry.paths.is_empty() {
                                "-".to_string()
                            } else {
                                entry.paths.join(", ")
                            };
                            format!(
                                "MEM+ {} repo={} gen={}\ngoal: {}\nsummary: {}\npaths: {}\n",
                                entry.id, entry.repo, entry.index_gen, entry.goal, entry.summary, p
                            )
                        })
                }
                "recall" => {
                    let query_opt = match opt_str(args, "query") {
                        Ok(v) => v,
                        Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                    };
                    let goal_opt = match opt_str(args, "goal") {
                        Ok(v) => v,
                        Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                    };
                    let limit = match opt_usize(args, "limit", 5) {
                        Ok(v) => v,
                        Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                    };
                    let q = query_opt
                        .filter(|s| !s.is_empty())
                        .or_else(|| goal_opt.filter(|s| !s.is_empty()))
                        .unwrap_or("");
                    session.ledger.record_query();
                    let entries =
                        session
                            .memory
                            .recall(repo_key, q, limit, persist_path.as_deref());
                    if entries.is_empty() {
                        Ok("0mem\n".to_string())
                    } else {
                        let mut out = format!("MEM {} repo={}:\n", entries.len(), repo_key);
                        for e in entries {
                            let p = if e.paths.is_empty() {
                                String::new()
                            } else {
                                format!(" [{}]", e.paths.join(", "))
                            };
                            out.push_str(&format!(
                                "- {} (gen={} hits={}): {} => {}{}\n",
                                e.id, e.index_gen, e.hits, e.goal, e.summary, p
                            ));
                        }
                        Ok(out)
                    }
                }
                "clear" => {
                    session.ledger.record_query();
                    session
                        .memory
                        .clear(repo_key, persist_path.as_deref())
                        .map(|()| format!("MEM cleared repo={repo_key}\n"))
                }
                other => {
                    return ToolDispatch::Early(mcp_error(
                    id,
                    -32602,
                    &format!(
                        "invalid param 'action': expected 'add', 'recall', or 'clear', got '{other}'"
                    ),
                ));
                }
            }
        }
        other => Err(format!("unknown tool: {other}")),
    };
    ToolDispatch::Done(res)
}
