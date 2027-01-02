#[cfg(unix)]
use super::bundle::sock_path_for;
use super::bundle::RamIndex;
use crate::tools;
use std::fs;
use std::io::{self, BufRead, Write};
#[cfg(unix)]
use std::io::{BufReader, Read};
use std::path::Path;
use std::time::Instant;

pub(super) fn json_esc_local(s: &str) -> String {
    crate::json::escape_str(s)
}

/// Handle one JSONL request line and return `(response_json, should_quit)`.
pub fn handle_line(ram: &mut RamIndex, line: &str) -> (String, bool) {
    let t = line.trim();
    if t.is_empty() {
        return (String::new(), false);
    }
    let val = match crate::json::parse(t) {
        Ok(v) => v,
        Err(e) => {
            return (
                format!(
                    "{{\"ok\":false,\"err\":\"invalid json: {}\"}}",
                    json_esc_local(&e)
                ),
                false,
            )
        }
    };
    let cmd = val
        .get("cmd")
        .and_then(crate::json::Value::as_str)
        .unwrap_or("loc");
    match cmd {
        "ping" => ("{\"ok\":true,\"pong\":true}".to_string(), false),
        "stats" => (ram.stats_json(), false),
        "quit" | "stop" => ("{\"ok\":true,\"bye\":true}".to_string(), true),
        "loc" => {
            let q = val
                .get("q")
                .and_then(crate::json::Value::as_str)
                .unwrap_or("");
            if q.is_empty() {
                return ("{\"ok\":false,\"err\":\"missing q\"}".to_string(), false);
            }
            let n = val
                .get("n")
                .and_then(crate::json::Value::as_usize)
                .unwrap_or(10);
            let coarse = val
                .get("coarse")
                .and_then(crate::json::Value::as_bool)
                .unwrap_or(false);
            let conf = val
                .get("conf")
                .and_then(crate::json::Value::as_bool)
                .unwrap_or(false);
            let scores = val
                .get("scores")
                .and_then(crate::json::Value::as_bool)
                .unwrap_or(false);
            let t0 = Instant::now();
            let opts = crate::tools::LocOpts {
                conf,
                scores,
                ..Default::default()
            };
            match ram.loc_with_opts(q, n, coarse, &opts) {
                Ok(out) => {
                    let ms = t0.elapsed().as_secs_f64() * 1000.0;
                    // Decorate at the boundary, not in the engine: the rebuild path
                    // compares `out.trim() == "0hit"` before this point.
                    let out = crate::tools::with_zero_hit_hint(out, q);
                    // The estimate the text path prints inside `-- low conf` is not in
                    // `out` when the marker does not fire, and a JSON caller has nothing
                    // to read it off. Same function, same fit, emitted at the boundary.
                    let p = match crate::tools::confidence_from_answer(&out) {
                        Some(p) => format!("{p:.4}"),
                        None => "null".to_string(),
                    };
                    (
                        format!(
                            "{{\"ok\":true,\"ms\":{ms:.3},\"p\":{p},\"out\":\"{}\"}}",
                            json_esc_local(&out)
                        ),
                        false,
                    )
                }
                Err(e) => (
                    format!("{{\"ok\":false,\"err\":\"{}\"}}", json_esc_local(&e)),
                    false,
                ),
            }
        }
        other => (
            format!(
                "{{\"ok\":false,\"err\":\"unknown cmd: {}\"}}",
                json_esc_local(other)
            ),
            false,
        ),
    }
}

pub fn serve_stdio(idx_path: &Path) -> Result<(), String> {
    let mut ram = RamIndex::load(idx_path)?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(l) = line else { break };
        let (resp, quit) = match super::catch_panic(|| handle_line(&mut ram, &l)) {
            Ok(v) => v,
            Err(e) => (
                format!("{{\"ok\":false,\"err\":\"{}\"}}", json_esc_local(&e)),
                false,
            ),
        };
        if !resp.is_empty() {
            let _ = writeln!(out, "{resp}");
            let _ = out.flush();
        }
        if quit {
            break;
        }
    }
    Ok(())
}

/// Shared-memory parallel batch evaluator: 1 immutable `OwnedFastLoc` + `FlatInv3` in RAM
/// shared across `threads` scoped workers (each with its own private `RamScratch`).
pub fn serve_batch_file(idx_path: &Path, batch_path: &Path, threads: usize) -> Result<(), String> {
    let ram = RamIndex::load(idx_path)?;
    let (Some(ref fg), Some(ref inv)) = (&ram.ram_fg, &ram.ram_inv) else {
        return Err("batch requires Z2C + ZINV3 bundle/index".to_string());
    };
    let raw = fs::read_to_string(batch_path).map_err(|e| format!("batch read:{e}"))?;
    let queries: Vec<(String, usize, bool)> = raw
        .lines()
        .filter_map(|l| {
            let t = l.trim();
            if t.is_empty() {
                return None;
            }
            let v = crate::json::parse(t).ok()?;
            let q = v.get("q")?.as_str()?.to_string();
            let n = v
                .get("n")
                .and_then(crate::json::Value::as_usize)
                .unwrap_or(10);
            let coarse = v
                .get("coarse")
                .and_then(crate::json::Value::as_bool)
                .unwrap_or(false);
            Some((q, n, coarse))
        })
        .collect();
    let (ninv_opt, hist_opt) = if let Some((ref mb, sp)) = ram.bundle {
        let all = mb.as_slice();
        let n = &all[sp.ninv.0..sp.ninv.1];
        let h = std::str::from_utf8(&all[sp.hist.0..sp.hist.1]).unwrap_or("");
        (
            if n.is_empty() { None } else { Some(n) },
            if h.is_empty() { None } else { Some(h) },
        )
    } else {
        (
            if ram.ninv_fallback.is_empty() {
                None
            } else {
                Some(ram.ninv_fallback.as_slice())
            },
            if ram.hist_fallback.is_empty() {
                None
            } else {
                Some(ram.hist_fallback.as_str())
            },
        )
    };
    let n_threads = threads.clamp(1, 16);
    let chunk_size = if queries.is_empty() {
        1
    } else {
        queries.len().div_ceil(n_threads)
    };
    let results: Vec<Vec<String>> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in queries.chunks(chunk_size) {
            handles.push(scope.spawn(move || {
                let mut sc = tools::RamScratch::new(fg.n_nodes(), fg.paths.len(), inv.n_files);
                let mut local = Vec::with_capacity(chunk.len());
                for (q, n, coarse) in chunk {
                    let t0 = Instant::now();
                    let resp = match super::catch_panic(|| {
                        tools::cmd_loc_ram(
                            q, fg, inv, ninv_opt, hist_opt, &mut sc, *n, *coarse, false, false,
                        )
                    }) {
                        Ok(Ok(out)) => {
                            let ms = t0.elapsed().as_secs_f64() * 1000.0;
                            format!(
                                "{{\"ok\":true,\"ms\":{ms:.3},\"out\":\"{}\"}}",
                                json_esc_local(&out)
                            )
                        }
                        Ok(Err(e)) => {
                            format!("{{\"ok\":false,\"err\":\"{}\"}}", json_esc_local(&e))
                        }
                        Err(e) => format!("{{\"ok\":false,\"err\":\"{}\"}}", json_esc_local(&e)),
                    };
                    local.push(resp);
                }
                local
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for batch in results {
        for line in batch {
            let _ = writeln!(out, "{line}");
        }
    }
    let _ = out.flush();
    Ok(())
}

#[cfg(unix)]
pub fn serve_unix(idx_path: &Path, sock_path: &Path, idle_sec: u64) -> Result<(), String> {
    use std::os::unix::net::UnixListener;
    let mut ram = RamIndex::load(idx_path)?;
    let _ = fs::remove_file(sock_path);
    if let Some(parent) = sock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let listener = UnixListener::bind(sock_path).map_err(|e| format!("bind:{e}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("nonblock:{e}"))?;
    let mut last_active = Instant::now();
    let mut buf = String::new();
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                last_active = Instant::now();
                let _ = stream.set_nonblocking(false);
                buf.clear();
                let mut reader =
                    BufReader::new(stream.try_clone().map_err(|e| format!("clone:{e}"))?);
                if reader.read_line(&mut buf).is_ok() && !buf.is_empty() {
                    let (resp, quit) = match super::catch_panic(|| handle_line(&mut ram, &buf)) {
                        Ok(v) => v,
                        Err(e) => (
                            format!("{{\"ok\":false,\"err\":\"{}\"}}", json_esc_local(&e)),
                            false,
                        ),
                    };
                    let _ = writeln!(stream, "{resp}");
                    let _ = stream.flush();
                    if quit {
                        break;
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if idle_sec > 0 && last_active.elapsed().as_secs() >= idle_sec {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => return Err(format!("accept:{e}")),
        }
    }
    let _ = fs::remove_file(sock_path);
    Ok(())
}

/// Optional fast client path: send one JSONL `loc` request to a live Unix socket.
#[cfg(unix)]
pub fn try_query_daemon(
    idx_path: &Path,
    goal: &str,
    limit: usize,
    coarse: bool,
    conf: bool,
) -> Option<String> {
    use std::os::unix::net::UnixStream;
    let sp = sock_path_for(idx_path);
    if !sp.exists() {
        return None;
    }
    let mut stream = UnixStream::connect(&sp).ok()?;
    let req = format!(
        "{{\"cmd\":\"loc\",\"q\":\"{}\",\"n\":{limit},\"coarse\":{coarse},\"conf\":{conf}}}\n",
        json_esc_local(goal)
    );
    stream.write_all(req.as_bytes()).ok()?;
    stream.flush().ok()?;
    let mut resp = String::new();
    stream.read_to_string(&mut resp).ok()?;
    let val = crate::json::parse(&resp).ok()?;
    if val.get("ok").and_then(crate::json::Value::as_bool) == Some(true) {
        val.get("out")
            .and_then(crate::json::Value::as_str)
            .map(String::from)
    } else {
        None
    }
}
