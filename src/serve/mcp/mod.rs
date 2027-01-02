mod session_cmd;
mod tools_files;
mod tools_graph;
mod tools_search;

#[cfg(test)]
use super::bundle::RamIndex;
use super::bundle::{RamPool, RamStore};
use super::mcp_envelope::{
    build_scoped_inputs_and_envelope, parse_envelope_args, repo_key_str, sync_session_from_ram,
    ExtractChunk,
};
use super::mcp_repo::{
    mcp_error, mcp_tool_result, mcp_tools_list_json, opt_sid, resolve_tool_session,
};
use crate::session::{SessionManager, SessionState};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

pub(super) enum ToolDispatch {
    Done(Result<String, String>),
    Early(String),
}

pub(super) struct McpToolCtx<'a, S: RamStore> {
    pub(super) id: &'a str,
    pub(super) args: &'a crate::json::Value,
    pub(super) idx_path: &'a Path,
    pub(super) ram: &'a mut S,
    pub(super) session: &'a mut SessionState,
    pub(super) envelope: bool,
    pub(super) target_idx: &'a mut PathBuf,
    pub(super) repo_root: &'a mut PathBuf,
    pub(super) repo_key: &'a mut String,
    pub(super) extract_chunks: &'a mut Vec<ExtractChunk>,
}

#[cfg(test)]
pub(super) fn mcp_handle_line(
    ram: &mut Option<RamIndex>,
    session: &mut SessionState,
    idx_path: &Path,
    line: &str,
) -> Option<String> {
    mcp_handle_line_store(ram, None, session, idx_path, line)
}

#[cfg(test)]
pub(super) fn mcp_handle_line_pooled(
    pool: &mut RamPool,
    session: &mut SessionState,
    idx_path: &Path,
    line: &str,
) -> Option<String> {
    mcp_handle_line_store(pool, None, session, idx_path, line)
}

pub(super) fn mcp_handle_line_managed(
    pool: &mut RamPool,
    mgr: &mut SessionManager,
    default_session: &mut SessionState,
    idx_path: &Path,
    line: &str,
) -> Option<String> {
    mcp_handle_line_store(pool, Some(mgr), default_session, idx_path, line)
}

pub(super) fn mcp_handle_line_store<S: RamStore>(
    ram: &mut S,
    mgr: Option<&mut SessionManager>,
    default_session: &mut SessionState,
    idx_path: &Path,
    line: &str,
) -> Option<String> {
    let t = line.trim();
    if t.is_empty() {
        return None;
    }
    let val = match crate::json::parse(t) {
        Ok(v) => v,
        Err(e) => return Some(mcp_error("null", -32700, &format!("Parse error: {e}"))),
    };
    if val.as_obj().is_none() {
        return Some(mcp_error(
            "null",
            -32600,
            "Invalid Request: expected JSON object",
        ));
    }
    if val.get("id").is_none() && val.get("method").is_none() {
        return Some(mcp_error("null", -32600, "Invalid Request: missing method"));
    }
    let v = val.get("id")?; // JSON-RPC notification -> no response
    let Some(id) = v.to_json_id() else {
        return Some(mcp_error("null", -32600, "Invalid Request: bad id type"));
    };
    let Some(method) = val.get("method").and_then(crate::json::Value::as_str) else {
        return Some(mcp_error(
            &id,
            -32600,
            "Invalid Request: missing method string",
        ));
    };

    match method {
        "initialize" => Some(format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"protocolVersion":"2024-11-05","capabilities":{{"tools":{{}},"experimental":{{"statefulContext":{{"protocolVersion":1,"sessionTool":"zincos_session","envelopeParams":["sid","envelope","ack_seq","mode","scope"]}}}}}},"serverInfo":{{"name":"zincos","version":"{}"}}}}}}"#,
            env!("CARGO_PKG_VERSION")
        )),
        "ping" => Some(format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{}}}}"#)),
        "tools/list" => Some(format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{}}}"#,
            mcp_tools_list_json()
        )),
        "tools/call" => {
            let Some(params) = val.get("params") else {
                return Some(mcp_error(
                    &id,
                    -32602,
                    "Invalid params: missing params object",
                ));
            };
            let Some(tool) = params.get("name").and_then(crate::json::Value::as_str) else {
                return Some(mcp_error(&id, -32602, "Invalid params: missing tool name"));
            };
            let empty_obj = crate::json::Value::Obj(std::collections::BTreeMap::new());
            let args = match params.get("arguments") {
                None | Some(crate::json::Value::Null) => &empty_obj,
                Some(a) if a.as_obj().is_some() => a,
                Some(_) => {
                    return Some(mcp_error(
                        &id,
                        -32602,
                        "Invalid params: arguments must be an object",
                    ))
                }
            };
            if tool == "zincos_session" {
                return session_cmd::handle_session_tool(
                    &id,
                    args,
                    ram,
                    mgr,
                    default_session,
                    idx_path,
                );
            }
            let mut target_idx = idx_path.to_path_buf();
            let mut repo_root = crate::security::infer_repo_root_or_cwd(idx_path);
            let mut repo_key = repo_key_str(&repo_root);
            let (session, managed_sid, envelope) = match tool {
                "zincos_brief" | "zincos_loc" | "zincos_ctx" | "zincos_extract" => {
                    let sid = match opt_sid(args) {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let envelope = match parse_envelope_args(args) {
                        Ok(ea) => ea.envelope,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    match resolve_tool_session(mgr, default_session, sid) {
                        Ok((s, is_managed)) => (s, is_managed, envelope),
                        Err(e) => return Some(mcp_tool_result(&id, &e, true)),
                    }
                }
                "zincos_sig"
                | "zincos_anchor"
                | "zincos_grep"
                | "zincos_find"
                | "zincos_impact"
                | "zincos_counterfactual"
                | "zincos_temporal"
                | "zincos_relations"
                | "zincos_explain"
                | "zincos_sem_impact"
                | "zincos_memory" => {
                    let sid = match opt_sid(args) {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    match resolve_tool_session(mgr, default_session, sid) {
                        Ok((s, is_managed)) => (s, is_managed, false),
                        Err(e) => return Some(mcp_tool_result(&id, &e, true)),
                    }
                }
                _ => (default_session, false, false),
            };
            let mut extract_chunks: Vec<ExtractChunk> = Vec::new();
            let dispatched = {
                let mut ctx = McpToolCtx {
                    id: &id,
                    args,
                    idx_path,
                    ram,
                    session,
                    envelope,
                    target_idx: &mut target_idx,
                    repo_root: &mut repo_root,
                    repo_key: &mut repo_key,
                    extract_chunks: &mut extract_chunks,
                };
                match tool {
                    "zincos_brief"
                    | "zincos_loc"
                    | "zincos_ctx"
                    | "zincos_impact"
                    | "zincos_counterfactual"
                    | "zincos_temporal"
                    | "zincos_relations"
                    | "zincos_explain"
                    | "zincos_sem_impact" => tools_graph::handle_graph_tool(tool, &mut ctx),
                    "zincos_sig" | "zincos_extract" | "zincos_anchor" => {
                        tools_files::handle_file_tool(tool, &mut ctx)
                    }
                    "zincos_grep" | "zincos_find" | "zincos_memory" => {
                        tools_search::handle_search_tool(tool, &mut ctx)
                    }
                    other => ToolDispatch::Done(Err(format!("unknown tool: {other}"))),
                }
            };
            let res: Result<String, String> = match dispatched {
                ToolDispatch::Done(r) => r,
                ToolDispatch::Early(resp) => return Some(resp),
            };
            Some(match res {
                Ok(out) => match build_scoped_inputs_and_envelope(
                    session,
                    args,
                    tool,
                    &repo_root,
                    &repo_key,
                    &out,
                    &extract_chunks,
                ) {
                    Ok(Some(json_out)) => mcp_tool_result(&id, &json_out, false),
                    Ok(None) => {
                        if managed_sid {
                            session.advance_seq();
                        }
                        mcp_tool_result(&id, &out, false)
                    }
                    Err(e) => mcp_tool_result(&id, &e, true),
                },
                Err(e) => mcp_tool_result(&id, &e, true),
            })
        }
        _ => Some(mcp_error(
            &id,
            -32601,
            &format!("Method not found: {method}"),
        )),
    }
}

/// JSON-RPC error for a handler panic. The request id is recovered from the raw line
/// so the client receives a response for the call it made instead of hanging.
pub(super) fn panic_response(line: &str, msg: &str) -> String {
    let id = crate::json::parse(line)
        .ok()
        .and_then(|v| v.get("id").and_then(|i| i.to_json_id()))
        .unwrap_or_else(|| "null".to_string());
    mcp_error(&id, -32603, msg)
}

/// Minimal zero-dependency MCP (Model Context Protocol) JSON-RPC 2.0 server over stdio.
pub fn serve_mcp(idx_path: &Path) -> Result<(), String> {
    // Load eagerly when available so first `zincos_loc` is sub-millisecond, but don't fail startup if unindexed.
    let mut pool = RamPool::default();
    let mut mgr = SessionManager::default();
    let mut default_session = SessionState::new(format!("mcp-{}", std::process::id()));
    if let Ok(r) = pool.get_or_load(idx_path, 1) {
        sync_session_from_ram(&mut default_session, r);
    }
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("stdin:{e}"))?;
        let resp = match super::catch_panic(|| {
            mcp_handle_line_managed(&mut pool, &mut mgr, &mut default_session, idx_path, &line)
        }) {
            Ok(r) => r,
            Err(e) => Some(panic_response(&line, &e)),
        };
        if let Some(resp) = resp {
            let _ = writeln!(out, "{resp}");
            let _ = out.flush();
        }
    }
    Ok(())
}
