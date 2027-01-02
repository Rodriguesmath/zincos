use super::super::bundle::RamStore;
use super::super::mcp_envelope::*;
use super::super::mcp_repo::*;
use super::{McpToolCtx, ToolDispatch};
use crate::session::{file_mtime_ns, PendingEvidence};
use crate::tools;
use std::path::{Path, PathBuf};

pub(super) fn handle_file_tool<S: RamStore>(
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
    let extract_chunks = &mut *ctx.extract_chunks;
    #[allow(unused_macros)]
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
        "zincos_sig" => {
            let p = match req_str(args, "path") {
                Ok(s) => s,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let compact = match opt_bool(args, "compact", true) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let explicit_repo = match parse_explicit_repo_arg(args) {
                Ok(r) => r,
                Err((true, e)) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                Err((false, e)) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            let (_, sig_root) = match resolve_mcp_repo_for_tool(
                idx_path,
                session,
                explicit_repo.as_deref(),
                &[PathBuf::from(p)],
            ) {
                Ok(pair) => pair,
                Err(e) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            let sig_repo_key = repo_key_str(&sig_root);
            let (abs, rel) =
                match crate::grep::resolve_contained_target(&sig_root, &sig_root, Path::new(p)) {
                    Ok(v) => v,
                    Err(e) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
                };
            if !abs.is_file() {
                return ToolDispatch::Early(mcp_tool_result(id, &format!("not found: {p}"), true));
            }
            session.ledger.record_query();
            let cache_key = rel.as_str();
            if compact {
                let current_gen = session.repo_generation(&sig_repo_key);
                if let Some(cached) = session.comp_cache.get_if_fresh(
                    &sig_repo_key,
                    "sig",
                    cache_key,
                    current_gen,
                    &sig_root,
                ) {
                    Ok(normalize_output_header_path(cached, &abs, &rel))
                } else {
                    let out = tools::cmd_sig_opts(&abs, true)
                        .map(|s| normalize_output_header_path(s, &abs, &rel));
                    if let Ok(ref sig) = out {
                        let mtime = file_mtime_ns(&abs);
                        session.comp_cache.insert(
                            &sig_repo_key,
                            "sig",
                            cache_key.to_string(),
                            sig.clone(),
                            current_gen,
                            vec![(cache_key.to_string(), mtime)],
                        );
                    }
                    out
                }
            } else {
                tools::cmd_sig_opts(&abs, false)
                    .map(|s| normalize_output_header_path(s, &abs, &rel))
            }
        }
        "zincos_extract" => {
            let mut targets: Vec<&str> = Vec::new();
            if let Some(v) = args.get("spec") {
                match v {
                    crate::json::Value::Null => {}
                    crate::json::Value::Str(s) if !s.is_empty() => targets.push(s.as_str()),
                    _ => {
                        return ToolDispatch::Early(mcp_error(
                            id,
                            -32602,
                            "invalid param 'spec': expected non-empty string",
                        ))
                    }
                }
            }
            if let Some(v) = args.get("specs") {
                match v {
                    crate::json::Value::Null => {}
                    crate::json::Value::Arr(arr) => {
                        for item in arr {
                            match item {
                                crate::json::Value::Str(s) if !s.is_empty() => {
                                    targets.push(s.as_str())
                                }
                                _ => return ToolDispatch::Early(mcp_error(
                                    id,
                                    -32602,
                                    "invalid param 'specs': expected array of non-empty strings",
                                )),
                            }
                        }
                    }
                    _ => {
                        return ToolDispatch::Early(mcp_error(
                            id,
                            -32602,
                            "invalid param 'specs': expected array of strings",
                        ))
                    }
                }
            }
            if targets.is_empty() {
                return ToolDispatch::Early(mcp_error(
                    id,
                    -32602,
                    "missing required param 'spec' or 'specs'",
                ));
            }
            let lean = match opt_bool(args, "lean", true) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let delta = match opt_bool(args, "delta", false) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let slice_var = match args.get("slice") {
                None | Some(crate::json::Value::Null) => None,
                Some(crate::json::Value::Str(s)) if !s.is_empty() => Some(s.as_str()),
                Some(_) => {
                    return ToolDispatch::Early(mcp_error(
                        id,
                        -32602,
                        "invalid param 'slice': expected non-empty string",
                    ))
                }
            };
            let hint = match args.get("hint") {
                None | Some(crate::json::Value::Null) => None,
                Some(crate::json::Value::Str(s)) if !s.is_empty() => Some(s.as_str()),
                Some(_) => {
                    return ToolDispatch::Early(mcp_error(
                        id,
                        -32602,
                        "invalid param 'hint': expected non-empty string",
                    ))
                }
            };
            let explicit_repo = match parse_explicit_repo_arg(args) {
                Ok(r) => r,
                Err((true, e)) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                Err((false, e)) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            let abs_hints: Vec<PathBuf> = targets
                .iter()
                .filter_map(|s| {
                    let file_part = tools::parse_target_spec(s, None)
                        .map(|p| p.path)
                        .unwrap_or_else(|_| (*s).to_string());
                    let p = PathBuf::from(&file_part);
                    if p.is_absolute() {
                        Some(p)
                    } else {
                        None
                    }
                })
                .collect();
            let (resolved_idx, resolved_root) = match resolve_mcp_repo_for_tool(
                idx_path,
                session,
                explicit_repo.as_deref(),
                &abs_hints,
            ) {
                Ok(pair) => pair,
                Err(e) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            *target_idx = resolved_idx;
            *repo_root = resolved_root;
            *repo_key = repo_key_str(repo_root);
            let mtime_before = file_mtime_ns(target_idx);
            if let Err(e) = sync_session_after_cmd(ram, session, target_idx, mtime_before, None) {
                return ToolDispatch::Early(mcp_tool_result(id, &e, true));
            }
            session.ledger.record_query();

            let canon_extract_root = crate::security::canonicalize_clean(repo_root)
                .unwrap_or_else(|_| repo_root.clone());
            let mut combined = String::new();
            let mut ok_count = 0usize;
            let mut errors: Vec<String> = Vec::new();
            let mut stats = DeltaStats::default();
            let mut pending: Vec<PendingEvidence> = Vec::new();
            let legacy_delta = delta && !envelope;
            for spec in &targets {
                // Enforce strict repository containment and secret-file exclusion on every file-based spec.
                let mut contained_pair: Option<(PathBuf, String)> = None;
                let effective_spec: String =
                    if let Ok(parsed) = tools::parse_target_spec(spec, Some(&canon_extract_root)) {
                        match crate::grep::resolve_contained_target(
                            &canon_extract_root,
                            &canon_extract_root,
                            Path::new(&parsed.path),
                        ) {
                            Ok((abs, rel)) => {
                                let escaped = tools::escape_target_spec(
                                    &abs.to_string_lossy(),
                                    &parsed.raw_selector,
                                );
                                contained_pair = Some((abs, rel));
                                escaped
                            }
                            Err(e) => {
                                errors.push(format!("E:{spec}: {e}"));
                                continue;
                            }
                        }
                    } else {
                        (*spec).to_string()
                    };
                let (resolved_spec, parsed_sel) =
                    parse_extract_selector(&effective_spec, &canon_extract_root);
                let mut staged_item: Option<PendingEvidence> = None;
                let mut chunk_path: Option<String> = None;
                let mut chunk_sym: Option<String> = None;
                let mut chunk_range: Option<(usize, usize)> = None;
                if let Some(ref sel) = parsed_sel {
                    let sym_key: Option<String> = match (sel.sym.as_deref(), slice_var, hint) {
                        (Some(s), None, None) => Some(s.to_string()),
                        (Some(s), sv, h) => {
                            Some(format!("{s}|{}|{}", sv.unwrap_or(""), h.unwrap_or("")))
                        }
                        (None, Some(sv), h) => Some(format!("|s={sv}|h={}", h.unwrap_or(""))),
                        (None, None, Some(h)) => Some(format!("|h={h}")),
                        (None, None, None) => None,
                    };
                    chunk_path = contained_pair
                        .as_ref()
                        .map(|(_, rel)| rel.clone())
                        .or_else(|| Some(sel.file.clone()));
                    chunk_range = sel.range;
                    if legacy_delta {
                        let delta_file = chunk_path.as_deref().unwrap_or(sel.file.as_str());
                        let (emit, item) = stage_delta_entry(
                            session,
                            &mut stats,
                            repo_root,
                            delta_file,
                            sym_key.as_deref(),
                            sel.range,
                            sel.est_bytes,
                            spec.as_bytes(),
                        );
                        if !emit {
                            pending.push(item);
                            continue;
                        }
                        staged_item = Some(item);
                    }
                    chunk_sym = sym_key;
                } else if legacy_delta {
                    stats.new += 1;
                }
                match tools::cmd_extract(&resolved_spec, target_idx, lean, slice_var, hint) {
                    Ok(raw_chunk) => {
                        let chunk = if let Some((ref abs, ref rel)) = contained_pair {
                            normalize_output_header_path(raw_chunk, abs, rel)
                        } else {
                            raw_chunk
                        };
                        if !combined.is_empty() && !chunk.is_empty() {
                            combined.push('\n');
                        }
                        combined.push_str(&chunk);
                        ok_count += 1;
                        if envelope {
                            let is_unparsed = parsed_sel.is_none();
                            extract_chunks.push(ExtractChunk {
                                path: chunk_path.unwrap_or_else(|| (*spec).to_string()),
                                symbol: chunk_sym.or_else(|| {
                                    if is_unparsed {
                                        Some("__extract__".to_string())
                                    } else {
                                        None
                                    }
                                }),
                                line_range: chunk_range,
                                payload: chunk,
                            });
                        }
                        if let Some(item) = staged_item {
                            pending.push(item);
                        }
                    }
                    Err(e) => {
                        errors.push(format!("E:{spec}: {e}"));
                    }
                }
            }
            if ok_count == 0 && !(legacy_delta && stats.cached > 0 && errors.is_empty()) {
                Err(errors.join("\n"))
            } else {
                if !errors.is_empty() {
                    if !combined.is_empty() && !combined.ends_with('\n') {
                        combined.push('\n');
                    }
                    combined.push_str(&errors.join("\n"));
                    combined.push('\n');
                }
                if legacy_delta {
                    if !combined.is_empty() && !combined.ends_with('\n') {
                        combined.push('\n');
                    }
                    combined.push_str(&stats.footer(session.generation));
                    combined.push('\n');
                }
                if !pending.is_empty() {
                    session.ledger.commit_delivered(pending);
                }
                Ok(combined)
            }
        }
        "zincos_map" => {
            let dir = match opt_str(args, "dir") {
                Ok(Some(d)) => d,
                Ok(None) => ".",
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let limit = match opt_usize(args, "limit", 60) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let budget = match opt_usize(args, "budget", 0) {
                Ok(0) => None,
                Ok(v) => Some(v),
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let explicit_repo = match parse_explicit_repo_arg(args) {
                Ok(r) => r,
                Err((true, e)) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                Err((false, e)) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            let (_, map_root) = match resolve_mcp_repo_for_tool(
                idx_path,
                session,
                explicit_repo.as_deref(),
                &[PathBuf::from(dir)],
            ) {
                Ok(pair) => pair,
                Err(e) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            let (abs, rel) =
                match crate::grep::resolve_contained_target(&map_root, &map_root, Path::new(dir)) {
                    Ok(v) => v,
                    Err(e) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
                };
            if !abs.exists() {
                return ToolDispatch::Early(mcp_tool_result(
                    id,
                    &format!("not found: {dir}"),
                    true,
                ));
            }
            session.ledger.record_query();
            crate::tools::cmd_map(&abs, limit, budget).map(|out| {
                if abs.is_dir() {
                    crate::tools::relabel_map_paths(&out, &rel)
                } else {
                    out
                }
            })
        }
        "zincos_anchor" => {
            let target = match req_str(args, "target") {
                Ok(s) => s,
                Err(e) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
            };
            let explicit_repo = match parse_explicit_repo_arg(args) {
                Ok(r) => r,
                Err((true, e)) => return ToolDispatch::Early(mcp_error(id, -32602, &e)),
                Err((false, e)) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            let parsed_hint = tools::parse_target_spec(target, None).ok();
            let hint_paths: Vec<PathBuf> = parsed_hint
                .as_ref()
                .map(|p| vec![PathBuf::from(&p.path)])
                .unwrap_or_default();
            let (_, anch_root) = match resolve_mcp_repo_for_tool(
                idx_path,
                session,
                explicit_repo.as_deref(),
                &hint_paths,
            ) {
                Ok(pair) => pair,
                Err(e) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            let parsed = match tools::parse_target_spec(target, Some(&anch_root)) {
                Ok(p) => p,
                Err(e) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            let (abs, rel) = match crate::grep::resolve_contained_target(
                &anch_root,
                &anch_root,
                Path::new(&parsed.path),
            ) {
                Ok(v) => v,
                Err(e) => return ToolDispatch::Early(mcp_tool_result(id, &e, true)),
            };
            session.ledger.record_query();
            let escaped = tools::escape_target_spec(&abs.to_string_lossy(), &parsed.raw_selector);
            crate::intel::cmd_anchor(&escaped).map(|s| normalize_output_header_path(s, &abs, &rel))
        }
        other => Err(format!("unknown tool: {other}")),
    };
    ToolDispatch::Done(res)
}
