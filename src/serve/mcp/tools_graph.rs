use super::super::bundle::RamStore;
use super::super::mcp_envelope::*;
use super::super::mcp_repo::*;
use super::{McpToolCtx, ToolDispatch};
use crate::planner::normalized_cache_key;
use crate::session::file_mtime_ns;
use crate::tools;
use std::fs;
use std::path::Path;

pub(super) fn handle_graph_tool<S: RamStore>(
    tool: &str,
    ctx: &mut McpToolCtx<'_, S>,
) -> ToolDispatch {
    let id = ctx.id;
    let args = ctx.args;
    let idx_path = ctx.idx_path;
    let ram = &mut *ctx.ram;
    let session = &mut *ctx.session;
    let envelope = ctx.envelope;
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
        "zincos_brief" => {
            let q = match req_str(args, "query") {
                Ok(s) => s,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let n = match opt_usize(args, "n", 3) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let budget = match opt_usize(args, "budget", 1500) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let concise = match opt_bool(args, "concise", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let delta = match opt_bool(args, "delta", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let plan = match opt_bool(args, "plan", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let prefetch = match opt_bool(args, "prefetch", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let exact = match opt_exact(args, q) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            resolve_repo_here!();
            let mtime_before = file_mtime_ns(target_idx);
            if let Err(e) = ensure_mcp_idx(target_idx) {
                return ToolDispatch::Early(mcp_tool_result(id, &e, true));
            }
            if let Some(r) = ram.active(target_idx) {
                if let Err(e) = r.check_reload() {
                    ram.drop_slot(target_idx);
                    session.set_index_failed(format!("reload: {e}"));
                    session.mark_resync_required(repo_key);
                    return ToolDispatch::Early(mcp_tool_result(
                        id,
                        &format!("Index reload failed: {e}"),
                        true,
                    ));
                }
                sync_session_from_ram(session, r);
            }
            let norm_key = format!(
                "{n}:{budget}{}{}:{}",
                if exact { ":exact" } else { "" },
                if concise { ":concise" } else { "" },
                normalized_cache_key(q)
            );
            let current_gen = session.repo_generation(repo_key);
            let raw_res = if let Some(cached) = session.comp_cache.get_if_fresh(
                repo_key,
                "brief",
                &norm_key,
                current_gen,
                repo_root,
            ) {
                Ok(cached)
            } else {
                let out = match ensure_ram_loaded(ram, session, target_idx, repo_key) {
                    Ok(true) => ram_loc_with_rebuild_opts(
                        ram,
                        session,
                        target_idx,
                        repo_key,
                        q,
                        n.max(1),
                        (false, false, exact),
                    )
                    .and_then(|loc_out| {
                        tools::cmd_brief_from_loc_opts(q, &loc_out, repo_root, budget, concise)
                    }),
                    _ => {
                        let bytes_before = snapshot_idx_bytes(target_idx);
                        let out = tools::cmd_brief(q, target_idx, repo_root, n, budget);
                        if let Err(e) = sync_session_after_cmd(
                            ram,
                            session,
                            target_idx,
                            mtime_before,
                            bytes_before,
                        ) {
                            if out.is_ok() {
                                return ToolDispatch::Early(mcp_tool_result(id, &e, true));
                            }
                        }
                        out
                    }
                };
                if let Ok(ref raw_out) = out {
                    if !raw_out.contains("0hit") && !raw_out.contains("-- low conf (0 term match)")
                    {
                        let post_gen = session.repo_generation(repo_key);
                        let file_mtimes = collect_output_mtimes("brief", raw_out, repo_root);
                        session.comp_cache.insert(
                            repo_key,
                            "brief",
                            norm_key,
                            raw_out.clone(),
                            post_gen,
                            file_mtimes,
                        );
                    }
                }
                out
            };
            session.ledger.record_query();
            match raw_res {
                Ok(raw_out) => {
                    let mut out = if delta && !envelope {
                        apply_delta_brief(session, repo_root, repo_key, &raw_out)
                    } else {
                        raw_out.clone()
                    };
                    let top_prefetch = if prefetch && !envelope {
                        apply_prefetch(
                            ram, session, target_idx, repo_root, repo_key, "brief", &raw_out,
                            &mut out,
                        )
                    } else {
                        None
                    };
                    if plan && !envelope {
                        append_plan_diagnostics(
                            session,
                            &mut out,
                            &raw_out,
                            q,
                            top_prefetch.as_deref(),
                        );
                    }
                    Ok(out)
                }
                Err(e) => Err(e),
            }
        }
        "zincos_loc" => {
            let q = match req_str(args, "query") {
                Ok(s) => s,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let n = match opt_usize(args, "n", 10) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let coarse = match opt_bool(args, "coarse", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let delta = match opt_bool(args, "delta", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let plan = match opt_bool(args, "plan", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let prefetch = match opt_bool(args, "prefetch", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let exact = match opt_exact(args, q) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            resolve_repo_here!();
            if let Err(e) = ensure_mcp_idx(target_idx) {
                return ToolDispatch::Early(mcp_tool_result(id, &e, true));
            }
            let existed = ram.active(target_idx).is_some();
            let initial_gen = session.repo_generation(repo_key).max(1);
            match ram.get_or_load(target_idx, initial_gen) {
                Ok(r) => {
                    if existed {
                        if let Err(e) = r.check_reload() {
                            ram.drop_slot(target_idx);
                            session.set_index_failed(format!("reload: {e}"));
                            session.mark_resync_required(repo_key);
                            return ToolDispatch::Early(mcp_tool_result(
                                id,
                                &format!("Index reload failed: {e}"),
                                true,
                            ));
                        }
                    }
                    sync_session_from_ram(session, r);
                }
                Err(e) => {
                    session.set_index_failed(format!("load: {e}"));
                    session.mark_resync_required(repo_key);
                    return ToolDispatch::Early(mcp_tool_result(
                        id,
                        &format!(
                            "Index not ready at {} ({e}). Run `zincos b .` first.",
                            target_idx.display()
                        ),
                        true,
                    ));
                }
            }
            let loc_res = ram_loc_with_rebuild_opts(
                ram,
                session,
                target_idx,
                repo_key,
                q,
                n,
                (coarse, plan, exact),
            );
            session.ledger.record_query();
            match loc_res {
                Ok(raw_out) => {
                    let mut out = if delta && !envelope {
                        apply_delta_loc(session, repo_root, q, &raw_out)
                    } else {
                        raw_out.clone()
                    };
                    let top_prefetch = if prefetch && !envelope {
                        apply_prefetch(
                            ram, session, target_idx, repo_root, repo_key, "loc", &raw_out,
                            &mut out,
                        )
                    } else {
                        None
                    };
                    if plan && !envelope {
                        append_plan_diagnostics(
                            session,
                            &mut out,
                            &raw_out,
                            q,
                            top_prefetch.as_deref(),
                        );
                    }
                    Ok(out)
                }
                Err(e) => Err(e),
            }
        }
        "zincos_ctx" => {
            let task = match req_str(args, "task") {
                Ok(s) => s,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let budget = match opt_usize(args, "budget", 2000) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let delta = match opt_bool(args, "delta", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let plan = match opt_bool(args, "plan", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            resolve_repo_here!();
            if let Err(e) = ensure_mcp_idx(target_idx) {
                return ToolDispatch::Early(mcp_tool_result(id, &e, true));
            }
            if let Err(e) = ensure_ram_loaded(ram, session, target_idx, repo_key) {
                return ToolDispatch::Early(mcp_tool_result(id, &e, true));
            }
            let norm_key = format!("{budget}:{}", normalized_cache_key(task));
            let current_gen = session.repo_generation(repo_key);
            let raw_res = if let Some(cached) =
                session
                    .comp_cache
                    .get_if_fresh(repo_key, "ctx", &norm_key, current_gen, repo_root)
            {
                Ok(cached)
            } else {
                // The pack takes its file order from the scorer that answers `loc`, so a
                // model that asks for context and a model that asks for candidates are
                // not told different files.
                let seed_paths = crate::intel::loc_seed_paths(task, target_idx);
                let out = if let Some(res) = ram.active(target_idx).and_then(|r| {
                    r.idx_bytes()?;
                    r.queries += 1;
                    let idx_bytes = r.idx_bytes()?;
                    Some(crate::intel::cmd_ctx_from_bytes_seeded(
                        task,
                        idx_bytes,
                        r.hist_str(),
                        repo_root,
                        budget,
                        &seed_paths,
                    ))
                }) {
                    res
                } else {
                    let mtime_before = file_mtime_ns(target_idx);
                    let bytes_before = snapshot_idx_bytes(target_idx);
                    let out = crate::intel::cmd_ctx(task, target_idx, budget);
                    if let Err(e) =
                        sync_session_after_cmd(ram, session, target_idx, mtime_before, bytes_before)
                    {
                        if out.is_ok() {
                            return ToolDispatch::Early(mcp_tool_result(id, &e, true));
                        }
                    }
                    out
                };
                if let Ok(ref raw_out) = out {
                    if raw_out.trim() != "0hit" {
                        let post_gen = session.repo_generation(repo_key);
                        let file_mtimes = collect_output_mtimes("ctx", raw_out, repo_root);
                        session.comp_cache.insert(
                            repo_key,
                            "ctx",
                            norm_key,
                            raw_out.clone(),
                            post_gen,
                            file_mtimes,
                        );
                    }
                }
                out
            };
            session.ledger.record_query();
            raw_res.map(|raw_out| {
                let mut out = if delta && !envelope {
                    apply_delta_ctx(session, repo_root, repo_key, &raw_out)
                } else {
                    raw_out.clone()
                };
                if plan && !envelope {
                    append_plan_diagnostics(session, &mut out, &raw_out, task, None);
                }
                // A bare `0hit` is the whole answer otherwise, and a model that receives it
                // has nothing to run next; the CLI has decorated it since the hint existed.
                crate::tools::with_zero_hit_hint(out, task)
            })
        }
        "zincos_impact" => {
            let topo = match opt_bool(args, "topo", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            resolve_repo_here!();
            if let Err(e) = ensure_ram_loaded(ram, session, target_idx, repo_key) {
                return ToolDispatch::Early(mcp_tool_result(id, &e, true));
            }
            session.ledger.record_query();
            if let Some(res) = ram.active(target_idx).and_then(|r| {
                r.idx_bytes()?;
                r.queries += 1;
                let idx_bytes = r.idx_bytes()?;
                Some(tools::cmd_impact_from_bytes(
                    target_idx,
                    idx_bytes,
                    r.hist_str(),
                    &[],
                    topo,
                ))
            }) {
                res
            } else {
                tools::cmd_impact(target_idx, &[], topo)
            }
        }
        "zincos_counterfactual" => {
            let target = match req_str(args, "target") {
                Ok(s) => s,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let depth = match opt_usize(args, "depth", 2) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            resolve_repo_here!();
            if let Err(e) = ensure_mcp_idx(target_idx) {
                return ToolDispatch::Early(mcp_tool_result(id, &e, true));
            }
            if let Err(e) = ensure_ram_loaded(ram, session, target_idx, repo_key) {
                return ToolDispatch::Early(mcp_tool_result(id, &e, true));
            }
            session.ledger.record_query();
            let has_sem = crate::semantic::query::sem_path_for(target_idx).is_file();
            if let Some(report) = ram.active(target_idx).and_then(|r| {
                r.fast_loc().map(|fg| {
                    crate::predict::simulate_counterfactual_in_repo(
                        fg,
                        r.hist_str(),
                        Some(repo_root.as_path()),
                        target,
                        depth,
                    )
                    .format_report_with_hint(has_sem)
                })
            }) {
                Ok(report)
            } else {
                match fs::read(&target_idx) {
                    Ok(bytes) => match crate::graph::OwnedFastLoc::from_bytes(&bytes) {
                        Some(fg) => {
                            let hist = fs::read_to_string(format!("{}.hist", target_idx.display()))
                                .ok()
                                .filter(|s| !s.is_empty());
                            Ok(crate::predict::simulate_counterfactual_in_repo(
                                &fg,
                                hist.as_deref(),
                                Some(repo_root.as_path()),
                                target,
                                depth,
                            )
                            .format_report_with_hint(has_sem))
                        }
                        None => Err(format!(
                            "Counterfactual requires Z2C index at {}",
                            target_idx.display()
                        )),
                    },
                    Err(e) => Err(format!(
                        "Index not ready at {} ({e}). Run `zincos b .` first.",
                        target_idx.display()
                    )),
                }
            }
        }
        "zincos_temporal" => {
            let path = match req_str(args, "path") {
                Ok(s) => s,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let limit = match opt_usize(args, "limit", 10) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            resolve_repo_here!();
            let p_obj = Path::new(path);
            let has_escape = p_obj.is_absolute()
                || p_obj
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir));
            if has_escape {
                return ToolDispatch::Early(mcp_tool_result(
                    id,
                    &format!(
                        "path escapes repository root: {} (root: {})",
                        path,
                        repo_root.display()
                    ),
                    true,
                ));
            }
            let fname = p_obj.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if crate::grep::is_sensitive_secret_file(fname)
                || crate::grep::path_touches_git_internal(path)
            {
                return ToolDispatch::Early(mcp_tool_result(
                    id,
                    &format!("access to sensitive path is excluded: {path}"),
                    true,
                ));
            }
            if repo_root.join(p_obj).symlink_metadata().is_ok() {
                let canon_root = crate::security::canonicalize_clean(repo_root)
                    .unwrap_or_else(|_| repo_root.clone());
                if let Err(e) =
                    crate::security::resolve_contained_target(&canon_root, &canon_root, p_obj)
                {
                    return ToolDispatch::Early(mcp_tool_result(id, &e, true));
                }
            }
            if let Err(e) = ensure_ram_loaded(ram, session, target_idx, repo_key) {
                return ToolDispatch::Early(mcp_tool_result(id, &e, true));
            }
            let hist_owned = ram
                .active(target_idx)
                .and_then(|r| r.hist_str().map(str::to_owned))
                .or_else(|| {
                    fs::read_to_string(format!("{}.hist", target_idx.display()))
                        .ok()
                        .filter(|s| !s.is_empty())
                });
            session.ledger.record_query();
            Ok(
                crate::predict::temporal_profile(repo_root, hist_owned.as_deref(), path, limit)
                    .format_profile(),
            )
        }
        "zincos_relations" | "zincos_explain" | "zincos_sem_impact" => {
            use crate::semantic::query;
            let symbol = match req_str(args, "symbol") {
                Ok(s) => s,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let limit = match opt_usize(args, "limit", query::DEFAULT_QUERY_LIMIT) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let rebuild = match opt_bool(args, "rebuild", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let format = match opt_str(args, "format") {
                Ok(Some("text")) => "text",
                Ok(Some("json")) | Ok(None) => "json",
                Ok(Some(other)) => {
                    return ToolDispatch::Early(mcp_error(
                        id,
                        -32602,
                        &format!(
                            "invalid param 'format': expected 'json' or 'text', got '{other}'"
                        ),
                    ));
                }
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let incoming = if tool == "zincos_relations" {
                match opt_bool(args, "incoming", false) {
                    Ok(v) => v,
                    Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                }
            } else {
                false
            };
            let kind = if tool == "zincos_relations" || tool == "zincos_explain" {
                match opt_str(args, "kind") {
                    Ok(v) => v,
                    Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                }
            } else {
                None
            };
            let target = if tool == "zincos_explain" {
                match opt_str(args, "target") {
                    Ok(v) => v,
                    Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                }
            } else {
                None
            };
            let depth = if tool == "zincos_sem_impact" {
                match opt_usize(args, "depth", query::DEFAULT_QUERY_DEPTH) {
                    Ok(v) => v,
                    Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                }
            } else {
                query::DEFAULT_QUERY_DEPTH
            };
            resolve_repo_here!();
            let format_err = |e: query::QueryError| {
                if format == "json" {
                    e.format_json()
                } else {
                    e.format_text()
                }
            };
            let sem_repo_key = query::repo_key_for(repo_root);
            let graph =
                match query::load_or_build_sem_graph(repo_root, target_idx, &sem_repo_key, rebuild)
                {
                    Ok(g) => g,
                    Err(e) => {
                        return ToolDispatch::Early(mcp_tool_result(id, &format_err(e), true))
                    }
                };
            session.ledger.record_query();
            let qres = match tool {
                "zincos_relations" => query::query_relations(
                    &graph,
                    symbol,
                    &query::RelationsOpts {
                        incoming,
                        kind,
                        limit,
                    },
                ),
                "zincos_explain" => query::query_explain(
                    &graph,
                    symbol,
                    &query::ExplainOpts {
                        target,
                        kind,
                        limit,
                    },
                ),
                _ => {
                    query::query_sem_impact(&graph, symbol, &query::SemImpactOpts { depth, limit })
                }
            };
            match qres {
                Ok(r) => Ok(if format == "json" {
                    query::format_json(&r)
                } else {
                    query::format_text(&r)
                }),
                Err(e) => Err(format_err(e)),
            }
        }
        other => Err(format!("unknown tool: {other}")),
    };
    ToolDispatch::Done(res)
}
