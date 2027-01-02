use super::super::mcp_repo::{opt_bool, opt_str, opt_u64_opt};
use super::resolve_repo_path;
use crate::session::{
    compute_context_delta_checked, file_content_revision, file_mtime_ns, fnv1a64_bytes,
    ScopedEvidenceInput, SessionState,
};
use crate::tools;
use std::fs;
use std::path::Path;

pub(crate) struct ParsedExtractSelector {
    pub(crate) file: String,
    pub(crate) sym: Option<String>,
    pub(crate) range: Option<(usize, usize)>,
    pub(crate) est_bytes: usize,
}

pub(crate) fn parse_extract_selector(
    spec: &str,
    repo_root: &Path,
) -> (String, Option<ParsedExtractSelector>) {
    let Ok(parsed) = tools::parse_target_spec(spec, Some(repo_root)) else {
        return (spec.to_string(), None);
    };
    let p = Path::new(&parsed.path);
    let abs = if p.is_file() {
        p.to_path_buf()
    } else if repo_root.join(p).is_file() {
        repo_root.join(p)
    } else {
        return (spec.to_string(), None);
    };
    let resolved_spec = if !p.is_file() {
        tools::escape_target_spec(&abs.to_string_lossy(), &parsed.raw_selector)
    } else {
        tools::escape_target_spec(&parsed.path, &parsed.raw_selector)
    };
    let file_est = fs::metadata(&abs)
        .map(|m| (m.len() as usize).clamp(64, 2048))
        .unwrap_or(128);
    let (sym, range, est) = match parsed.selector {
        tools::TargetSelector::LineRange(a, b) => (
            None,
            Some((a, b)),
            (b.saturating_sub(a).saturating_add(1))
                .saturating_mul(48)
                .max(64),
        ),
        tools::TargetSelector::Line(ln) => (None, Some((ln, ln)), 96),
        tools::TargetSelector::Symbol { .. } => (Some(parsed.raw_selector), None, file_est),
    };
    (
        resolved_spec,
        Some(ParsedExtractSelector {
            file: parsed.path,
            sym,
            range,
            est_bytes: est,
        }),
    )
}

pub(crate) struct ExtractChunk {
    pub(crate) path: String,
    pub(crate) symbol: Option<String>,
    pub(crate) line_range: Option<(usize, usize)>,
    pub(crate) payload: String,
}

pub(crate) struct EnvelopeArgs<'a> {
    pub(crate) envelope: bool,
    pub(crate) ack_seq: Option<u64>,
    pub(crate) mode: Option<&'a str>,
    pub(crate) scope: Option<&'a str>,
}

pub(crate) fn parse_envelope_args(args: &crate::json::Value) -> Result<EnvelopeArgs<'_>, String> {
    let envelope = opt_bool(args, "envelope", false)?;
    let ack_seq = opt_u64_opt(args, "ack_seq")?;
    let mode = opt_str(args, "mode")?;
    if let Some(m) = mode {
        if m != "full" && m != "delta" {
            return Err(format!(
                "invalid param 'mode': expected 'full' or 'delta', got '{m}'"
            ));
        }
    }
    let scope = opt_str(args, "scope")?;
    Ok(EnvelopeArgs {
        envelope,
        ack_seq,
        mode,
        scope,
    })
}

pub(crate) fn make_scoped_input(
    repo_root: &Path,
    path: String,
    symbol: Option<String>,
    line_range: Option<(usize, usize)>,
    payload: String,
) -> ScopedEvidenceInput {
    let abs = resolve_repo_path(repo_root, &path);
    let mtime = file_mtime_ns(&abs);
    let content_revision =
        file_content_revision(&abs).unwrap_or_else(|| fnv1a64_bytes(&[payload.as_bytes()]));
    ScopedEvidenceInput {
        path,
        symbol,
        line_range,
        file_mtime_ns: mtime,
        content_revision,
        payload,
    }
}

pub(crate) fn build_scoped_inputs_and_envelope(
    session: &mut SessionState,
    args: &crate::json::Value,
    tool: &str,
    repo_root: &Path,
    repo_key: &str,
    raw_out: &str,
    extract_chunks: &[ExtractChunk],
) -> Result<Option<String>, String> {
    let env_args = parse_envelope_args(args)?;
    if !env_args.envelope {
        return Ok(None);
    }
    let force_full = matches!(env_args.mode, Some("full"))
        || (env_args.mode.is_none() && session.next_seq.0 == 0);
    let mut inputs = Vec::new();
    match tool {
        "zincos_loc" => {
            for line in raw_out.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty()
                    || trimmed == "0hit"
                    || trimmed.starts_with("zconf=")
                    || trimmed.starts_with("-- ")
                {
                    continue;
                }
                let path = trimmed
                    .split_once(" -> ")
                    .map(|(p, _)| p.trim())
                    .unwrap_or(trimmed);
                inputs.push(make_scoped_input(
                    repo_root,
                    path.to_owned(),
                    Some("__loc__".to_owned()),
                    None,
                    trimmed.to_owned(),
                ));
            }
        }
        "zincos_brief" => {
            let lines: Vec<&str> = raw_out.lines().collect();
            let mut i = 0usize;
            while i < lines.len() {
                let line = lines[i];
                if line == "LOC:" {
                    i += 1;
                    let start = i;
                    while i < lines.len()
                        && !lines[i].starts_with("SLICE (")
                        && !lines[i].starts_with("SIG (")
                    {
                        i += 1;
                    }
                    for loc_line in &lines[start..i] {
                        let trimmed = loc_line.trim();
                        if trimmed.is_empty()
                            || trimmed == "0hit"
                            || trimmed.starts_with("zconf=")
                            || trimmed.starts_with("-- ")
                        {
                            continue;
                        }
                        let path = trimmed
                            .split_once(" -> ")
                            .map(|(p, _)| p.trim())
                            .unwrap_or(trimmed);
                        inputs.push(make_scoped_input(
                            repo_root,
                            path.to_owned(),
                            Some("__brief_loc__".to_owned()),
                            None,
                            trimmed.to_owned(),
                        ));
                    }
                } else if let Some(inner) = line
                    .strip_prefix("SLICE (")
                    .and_then(|s| s.strip_suffix("):"))
                {
                    let (file_s, range) = match inner.rsplit_once(':') {
                        Some((f, ln_s)) => (
                            f.trim(),
                            ln_s.trim().parse::<usize>().ok().map(|ln| (ln, ln)),
                        ),
                        None => (inner.trim(), None),
                    };
                    let start = i;
                    i += 1;
                    while i < lines.len() && !lines[i].starts_with("SIG (") {
                        i += 1;
                    }
                    let mut end = i;
                    while end > start + 1 && lines[end - 1].is_empty() {
                        end -= 1;
                    }
                    let section = lines[start..end].join("\n");
                    inputs.push(make_scoped_input(
                        repo_root,
                        file_s.to_owned(),
                        Some("__brief_slice__".to_owned()),
                        range,
                        section,
                    ));
                } else if let Some(file_s) = line
                    .strip_prefix("SIG (")
                    .and_then(|s| s.strip_suffix("):"))
                {
                    let start = i;
                    i = lines.len();
                    let mut end = i;
                    while end > start + 1 && lines[end - 1].is_empty() {
                        end -= 1;
                    }
                    let section = lines[start..end].join("\n");
                    inputs.push(make_scoped_input(
                        repo_root,
                        file_s.trim().to_owned(),
                        Some("__brief_sig__".to_owned()),
                        None,
                        section,
                    ));
                } else {
                    i += 1;
                }
            }
        }
        "zincos_ctx" => {
            let lines: Vec<&str> = raw_out.lines().collect();
            let mut i = 0usize;
            while i < lines.len() {
                let line = lines[i];
                if let Some(path) = line.strip_prefix("@ ") {
                    let path = path.trim();
                    let start = i;
                    i += 1;
                    while i < lines.len() && lines[i].starts_with("  ") {
                        i += 1;
                    }
                    let block = lines[start..i].join("\n");
                    inputs.push(make_scoped_input(
                        repo_root,
                        path.to_owned(),
                        Some("__ctx__".to_owned()),
                        None,
                        block,
                    ));
                } else {
                    i += 1;
                }
            }
        }
        "zincos_extract" => {
            for chunk in extract_chunks {
                inputs.push(make_scoped_input(
                    repo_root,
                    chunk.path.clone(),
                    chunk.symbol.clone(),
                    chunk.line_range,
                    chunk.payload.clone(),
                ));
            }
        }
        _ => {}
    }

    let current_gen = session.repo_generation(repo_key);
    let continuity_broken = session.is_resync_required(repo_key);
    let (env, pending, removed_keys) = compute_context_delta_checked(
        &session.ledger,
        repo_key,
        current_gen,
        session.next_seq.0,
        env_args.ack_seq,
        force_full,
        continuity_broken,
        env_args.scope,
        &inputs,
    );
    let json_out = env.to_json();
    session.ledger.commit_delivered(pending);
    session.ledger.remove_keys(&removed_keys);
    session.advance_seq();
    session.clear_resync_required(repo_key);
    Ok(Some(json_out))
}
