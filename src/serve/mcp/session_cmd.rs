use super::super::bundle::RamStore;
use super::super::mcp_repo::{
    mcp_error, mcp_tool_result, opt_sid, opt_str, opt_usize, repo_idx_pair,
    resolve_tool_session, sanitize_session_id, session_tsv_path, validate_mcp_repo_dir,
};
use crate::session::{
    CompositionalCache, ContextLedger, SessionManager, SessionState, DEFAULT_SESSION_TTL_SECS,
};
use std::fs;
use std::path::Path;

pub(super) fn handle_session_tool<S: RamStore>(
    id: &str,
    args: &crate::json::Value,
    ram: &mut S,
    mgr: Option<&mut SessionManager>,
    default_session: &mut SessionState,
    target_idx: &Path,
    repo_key: &str,
) -> Option<String> {
    let action = match opt_str(args, "action") {
        Ok(None) => "status",
        Ok(Some(s)) => s,
        Err(e) => return Some(mcp_error(id, -32602, &e)),
    };
    let explicit_repo = match opt_str(args, "repo") {
        Ok(Some("")) => {
            return Some(mcp_error(
                id,
                -32602,
                "invalid param 'repo': expected non-empty string",
            ));
        }
        Ok(s) => s,
        Err(e) => return Some(mcp_error(id, -32602, &e)),
    };
    let sid_raw = match opt_str(args, "session_id") {
        Ok(s) => s,
        Err(e) => return Some(mcp_error(id, -32602, &e)),
    };
    let res: Result<String, String> = match action {
        "open" => {
            if let Err(e) = opt_sid(args) {
                return Some(mcp_error(id, -32602, &e));
            }
            let ttl_opt = match args.get("ttl_secs") {
                None | Some(crate::json::Value::Null) => None,
                Some(_) => {
                    let v = match opt_usize(args, "ttl_secs", 0) {
                        Ok(v) if v > 0 => v as u64,
                        Ok(_) => {
                            return Some(mcp_error(
                                id,
                                -32602,
                                "invalid param 'ttl_secs': expected positive integer",
                            ));
                        }
                        Err(e) => return Some(mcp_error(id, -32602, &e)),
                    };
                    Some(v)
                }
            };
            match mgr {
                Some(m) => {
                    let bound_repo = match explicit_repo {
                        Some(r) => match fs::canonicalize(r) {
                            Ok(c) if c.is_dir() => {
                                if let Err(e) = validate_mcp_repo_dir(&c) {
                                    return Some(mcp_tool_result(id, &e, true));
                                }
                                Some(c)
                            }
                            _ => {
                                return Some(mcp_tool_result(
                                    id,
                                    &format!("repo root not found: {r}"),
                                    true,
                                ));
                            }
                        },
                        None => None,
                    };
                    let sid = m.open(ttl_opt, SessionManager::now_epoch_s());
                    if let Some(ref br) = bound_repo {
                        if let Ok(s) = m.get_mut(sid, SessionManager::now_epoch_s()) {
                            s.active_repo = Some(br.clone());
                        }
                    }
                    let ttl = ttl_opt.unwrap_or(DEFAULT_SESSION_TTL_SECS);
                    Ok(format!(
                        "sid={} ttl_secs={ttl} seq=0 active_sessions={}\n",
                        sid.0,
                        m.active_count()
                    ))
                }
                None => Err("session manager unavailable".to_string()),
            }
        }
        "close" => {
            let sid = match args.get("sid") {
                None | Some(crate::json::Value::Null) => {
                    return Some(mcp_error(id, -32602, "missing required param 'sid'"));
                }
                Some(_) => match opt_sid(args) {
                    Ok(Some(s)) if s.0 > 0 => s,
                    _ => {
                        return Some(mcp_error(
                            id,
                            -32602,
                            "invalid param 'sid': expected positive integer",
                        ));
                    }
                },
            };
            match mgr {
                Some(m) => m
                    .close(sid)
                    .map(|()| format!("closed sid={}\n", sid.0))
                    .map_err(|e| e.to_string()),
                None => Err(format!("unknown session: {}", sid.0)),
            }
        }
        "metrics" => match mgr {
            Some(mgr) => {
                let m = mgr.metrics();
                let lim = mgr.limits();
                let pool_slots = ram.slot_count();
                Ok(format!(
                    r#"{{"active_sessions":{},"total_opened":{},"total_closed":{},"total_expired":{},"total_evicted":{},"total_accounted_bytes":{},"total_ledger_evictions":{},"total_queries":{},"ram_pool_slots":{},"max_sessions":{},"max_ledger_entries":{},"max_ledger_bytes":{},"default_ttl_secs":{}}}"#,
                    m.active_sessions,
                    m.total_opened,
                    m.total_closed,
                    m.total_expired,
                    m.total_evicted,
                    m.total_accounted_bytes,
                    m.total_ledger_evictions,
                    m.total_queries,
                    pool_slots,
                    lim.max_sessions,
                    lim.max_ledger_entries,
                    lim.max_ledger_bytes,
                    lim.default_ttl_secs,
                ))
            }
            None => Err("session manager unavailable".to_string()),
        },
        "status" | "reset" | "save" | "load" => {
            let sid = match opt_sid(args) {
                Ok(s) => s,
                Err(e) => return Some(mcp_error(id, -32602, &e)),
            };
            let session = match resolve_tool_session(mgr, default_session, sid) {
                Ok((s, _)) => s,
                Err(e) => return Some(mcp_tool_result(id, &e, true)),
            };
            match action {
                "status" => {
                    let active_gen = if explicit_repo.is_some() {
                        session.repo_generation(repo_key)
                    } else {
                        session.generation
                    };
                    let ledger = session.ledger.summary();
                    let (cc_entries, cc_bytes, cc_hits) = session.comp_cache.stats();
                    Ok(format!(
                        "SESSION runtime_version={} protocol_version=2024-11-05 generation={} seq={} ledger(entries={} bytes_delivered={} bytes_saved={} queries={}) comp_cache(entries={} bytes={} hits={}) low_conf_streak={} accounted_bytes={} evictions={}\n",
                        env!("CARGO_PKG_VERSION"),
                        active_gen,
                        session.next_seq.0,
                        ledger.entries,
                        ledger.bytes_delivered,
                        ledger.bytes_saved,
                        ledger.queries_count,
                        cc_entries,
                        cc_bytes,
                        cc_hits,
                        session.low_conf_streak,
                        ledger.accounted_bytes,
                        ledger.evictions,
                    ))
                }
                "reset" => {
                    if explicit_repo.is_some() {
                        session.ledger.invalidate_repo(repo_key);
                        session.comp_cache.invalidate_repo(repo_key);
                        Ok(format!("SESSION reset repo={repo_key}\n"))
                    } else {
                        session.ledger = ContextLedger::default();
                        session.comp_cache = CompositionalCache::default();
                        session.low_conf_streak = 0;
                        Ok("SESSION reset all\n".to_string())
                    }
                }
                "save" => {
                    let save_id = sanitize_session_id(sid_raw);
                    let save_idx = if explicit_repo.is_some() {
                        target_idx.to_path_buf()
                    } else if let Some(ref srepo) = session.active_repo {
                        repo_idx_pair(srepo.clone()).0
                    } else {
                        target_idx.to_path_buf()
                    };
                    let tsv_path = session_tsv_path(&save_idx, &save_id);
                    let summary = session.ledger.summary();
                    session.ledger.save_to_tsv(&tsv_path).map(|()| {
                        format!(
                            "SESSION saved id={} entries={} path={}\n",
                            save_id,
                            summary.entries,
                            tsv_path.display()
                        )
                    })
                }
                "load" => {
                    let load_id = sanitize_session_id(sid_raw);
                    let load_idx = if explicit_repo.is_some() {
                        target_idx.to_path_buf()
                    } else if let Some(ref srepo) = session.active_repo {
                        repo_idx_pair(srepo.clone()).0
                    } else {
                        target_idx.to_path_buf()
                    };
                    let tsv_path = session_tsv_path(&load_idx, &load_id);
                    session.ledger.load_from_tsv(&tsv_path).map(|loaded| {
                        let summary = session.ledger.summary();
                        format!(
                            "SESSION loaded id={} loaded={} entries={} path={}\n",
                            load_id,
                            loaded,
                            summary.entries,
                            tsv_path.display()
                        )
                    })
                }
                _ => unreachable!(),
            }
        }
        other => {
            return Some(mcp_error(
                id,
                -32602,
                &format!(
                    "invalid param 'action': expected 'status', 'reset', 'save', 'load', 'open', 'close', or 'metrics', got '{other}'"
                ),
            ));
        }
    };
    Some(match res {
        Ok(out) => mcp_tool_result(id, &out, false),
        Err(e) => mcp_tool_result(id, &e, true),
    })
}
