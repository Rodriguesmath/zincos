//! Nível 1 (H144 single-file bundle `ZBND1`), Nível 2 (RAM-resident `zincos serve`
//! via Unix socket / `--stdio` JSONL), and Nível 3 (read-only Unix `mmap` zero-dep).

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use crate::graph::FxHashMap;
use crate::tools::{self, LocOpts};

const BND_MAGIC: &[u8; 6] = b"ZBND1\0";
const BND_VER: u16 = 1;
const BND_HDR: usize = 40;

pub fn bundle_path_for(idx_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.bnd", idx_path.display()))
}

pub fn sock_path_for(idx_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.sock", idx_path.display()))
}

/// Nível 1 (H144): pack `Z2C + ZINV3 + NINV1 + HIST` into one contiguous `ZBND1` file.
pub fn write_bundle(idx_path: &Path) -> io::Result<PathBuf> {
    let idx_b = fs::read(idx_path)?;
    let inv_b = fs::read(format!("{}.inv", idx_path.display())).unwrap_or_default();
    let ninv_b = fs::read(format!("{}.ninv", idx_path.display())).unwrap_or_default();
    let hist_b = fs::read(format!("{}.hist", idx_path.display())).unwrap_or_default();

    let idx_off = BND_HDR as u32;
    let inv_off = idx_off.saturating_add(idx_b.len() as u32);
    let ninv_off = inv_off.saturating_add(inv_b.len() as u32);
    let hist_off = ninv_off.saturating_add(ninv_b.len() as u32);

    let total = BND_HDR + idx_b.len() + inv_b.len() + ninv_b.len() + hist_b.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(BND_MAGIC);
    out.extend_from_slice(&BND_VER.to_le_bytes());
    out.extend_from_slice(&idx_off.to_le_bytes());
    out.extend_from_slice(&(idx_b.len() as u32).to_le_bytes());
    out.extend_from_slice(&inv_off.to_le_bytes());
    out.extend_from_slice(&(inv_b.len() as u32).to_le_bytes());
    out.extend_from_slice(&ninv_off.to_le_bytes());
    out.extend_from_slice(&(ninv_b.len() as u32).to_le_bytes());
    out.extend_from_slice(&hist_off.to_le_bytes());
    out.extend_from_slice(&(hist_b.len() as u32).to_le_bytes());
    out.extend_from_slice(&idx_b);
    out.extend_from_slice(&inv_b);
    out.extend_from_slice(&ninv_b);
    out.extend_from_slice(&hist_b);

    let out_path = bundle_path_for(idx_path);
    // Atomic write-to-temp + rename on same filesystem so live `mmap` readers keep the old inode (no SIGBUS/UB).
    let tmp_path = PathBuf::from(format!("{}.tmp.{}", out_path.display(), std::process::id()));
    fs::write(&tmp_path, out)?;
    fs::rename(&tmp_path, &out_path)?;
    Ok(out_path)
}

#[derive(Clone, Copy)]
pub struct BundleSpans {
    pub idx: (usize, usize),
    pub inv: (usize, usize),
    pub ninv: (usize, usize),
    pub hist: (usize, usize),
}

pub fn parse_bundle_spans(data: &[u8]) -> Option<BundleSpans> {
    if data.len() < BND_HDR || !data.starts_with(BND_MAGIC) {
        return None;
    }
    let ver = u16::from_le_bytes(data[6..8].try_into().ok()?);
    if ver != BND_VER {
        return None;
    }
    let pair = |o: usize| -> Option<(usize, usize)> {
        let off = u32::from_le_bytes(data[o..o + 4].try_into().ok()?) as usize;
        let len = u32::from_le_bytes(data[o + 4..o + 8].try_into().ok()?) as usize;
        if off.checked_add(len)? > data.len() {
            return None;
        }
        Some((off, off + len))
    };
    Some(BundleSpans {
        idx: pair(8)?,
        inv: pair(16)?,
        ninv: pair(24)?,
        hist: pair(32)?,
    })
}

/// Nível 3: zero-dependency read-only Unix `mmap` with safe `Vec<u8>` fallback.
pub enum MappedBuf {
    #[cfg(unix)]
    Mmap { ptr: *mut u8, len: usize },
    Owned(Vec<u8>),
}

#[cfg(unix)]
unsafe impl Send for MappedBuf {}
#[cfg(unix)]
unsafe impl Sync for MappedBuf {}

#[cfg(unix)]
extern "C" {
    fn mmap(
        addr: *mut core::ffi::c_void,
        length: usize,
        prot: core::ffi::c_int,
        flags: core::ffi::c_int,
        fd: core::ffi::c_int,
        offset: i64,
    ) -> *mut core::ffi::c_void;
    fn munmap(addr: *mut core::ffi::c_void, length: usize) -> core::ffi::c_int;
}

impl MappedBuf {
    pub fn open_ro(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let f = File::open(path)?;
            let len = f.metadata()?.len() as usize;
            if len == 0 {
                return Ok(Self::Owned(Vec::new()));
            }
            const PROT_READ: core::ffi::c_int = 1;
            const MAP_PRIVATE: core::ffi::c_int = 2;
            const MAP_FAILED: isize = -1;
            let ptr = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    len,
                    PROT_READ,
                    MAP_PRIVATE,
                    f.as_raw_fd(),
                    0,
                )
            };
            if (ptr as isize) != MAP_FAILED {
                return Ok(Self::Mmap {
                    ptr: ptr as *mut u8,
                    len,
                });
            }
        }
        Ok(Self::Owned(fs::read(path)?))
    }

    pub fn as_slice(&self) -> &[u8] {
        match self {
            #[cfg(unix)]
            Self::Mmap { ptr, len } => unsafe { std::slice::from_raw_parts(*ptr, *len) },
            Self::Owned(v) => v.as_slice(),
        }
    }
}

impl Drop for MappedBuf {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Self::Mmap { ptr, len } = *self {
            if len > 0 {
                unsafe {
                    munmap(ptr as *mut core::ffi::c_void, len);
                }
            }
        }
    }
}

/// Nível 2: RAM-resident index snapshot with mtime-based auto-reload and query cache.
pub struct RamIndex {
    idx_path: PathBuf,
    bnd_path: PathBuf,
    mtime: Option<SystemTime>,
    bundle: Option<(MappedBuf, BundleSpans)>,
    ram_fg: Option<crate::graph::OwnedFastLoc>,
    ram_inv: Option<crate::intel::FlatInv3>,
    ram_scratch: Option<tools::RamScratch>,
    idx_fallback: Vec<u8>,
    inv_fallback: Vec<u8>,
    ninv_fallback: Vec<u8>,
    hist_fallback: String,
    cache: FxHashMap<String, String>,
    pub reloads: u64,
    pub cache_hits: u64,
    pub queries: u64,
}

impl RamIndex {
    pub fn load(idx_path: &Path) -> Result<Self, String> {
        let mut s = Self {
            idx_path: idx_path.to_path_buf(),
            bnd_path: bundle_path_for(idx_path),
            mtime: None,
            bundle: None,
            ram_fg: None,
            ram_inv: None,
            ram_scratch: None,
            idx_fallback: Vec::new(),
            inv_fallback: Vec::new(),
            ninv_fallback: Vec::new(),
            hist_fallback: String::new(),
            cache: FxHashMap::default(),
            reloads: 0,
            cache_hits: 0,
            queries: 0,
        };
        s.reload()?;
        Ok(s)
    }

    fn current_mtime(&self) -> Option<SystemTime> {
        if self.bnd_path.is_file() {
            fs::metadata(&self.bnd_path).and_then(|m| m.modified()).ok()
        } else {
            fs::metadata(&self.idx_path).and_then(|m| m.modified()).ok()
        }
    }

    pub fn check_reload(&mut self) -> Result<bool, String> {
        let cur = self.current_mtime();
        if cur != self.mtime {
            self.reload()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn reload(&mut self) -> Result<(), String> {
        self.cache.clear();
        if self.bnd_path.is_file() {
            let mb = MappedBuf::open_ro(&self.bnd_path).map_err(|e| format!("mmap:{e}"))?;
            if let Some(spans) = parse_bundle_spans(mb.as_slice()) {
                let all = mb.as_slice();
                let fg = crate::graph::OwnedFastLoc::from_bytes(&all[spans.idx.0..spans.idx.1]);
                let inv = crate::intel::FlatInv3::from_zinv3_bytes(&all[spans.inv.0..spans.inv.1]);
                self.ram_scratch = match (&fg, &inv) {
                    (Some(g), Some(i)) => Some(tools::RamScratch::new(g.n_nodes(), g.paths.len(), i.n_files)),
                    _ => None,
                };
                self.ram_fg = fg;
                self.ram_inv = inv;
                self.mtime = fs::metadata(&self.bnd_path).and_then(|m| m.modified()).ok();
                self.bundle = Some((mb, spans));
                self.idx_fallback.clear();
                self.inv_fallback.clear();
                self.ninv_fallback.clear();
                self.hist_fallback.clear();
                self.reloads += 1;
                return Ok(());
            }
        }
        self.bundle = None;
        self.idx_fallback = fs::read(&self.idx_path).map_err(|e| format!("load:{e}"))?;
        self.inv_fallback = fs::read(format!("{}.inv", self.idx_path.display())).unwrap_or_default();
        let fg = crate::graph::OwnedFastLoc::from_bytes(&self.idx_fallback);
        let inv = crate::intel::FlatInv3::from_zinv3_bytes(&self.inv_fallback);
        self.ram_scratch = match (&fg, &inv) {
            (Some(g), Some(i)) => Some(tools::RamScratch::new(g.n_nodes(), g.paths.len(), i.n_files)),
            _ => None,
        };
        self.ram_fg = fg;
        self.ram_inv = inv;
        self.ninv_fallback = fs::read(format!("{}.ninv", self.idx_path.display())).unwrap_or_default();
        self.hist_fallback = fs::read_to_string(format!("{}.hist", self.idx_path.display())).unwrap_or_default();
        self.mtime = fs::metadata(&self.idx_path).and_then(|m| m.modified()).ok();
        self.reloads += 1;
        Ok(())
    }

    pub fn loc(&mut self, goal: &str, limit: usize, coarse: bool, conf: bool) -> Result<String, String> {
        let _ = self.check_reload();
        self.queries += 1;
        let cache_key = format!("{limit}:{coarse}:{conf}:{goal}");
        if let Some(hit) = self.cache.get(&cache_key) {
            self.cache_hits += 1;
            return Ok(hit.clone());
        }
        let opts = LocOpts { conf, ..Default::default() };
        let res = if let (Some(ref fg), Some(ref inv), Some(ref mut sc)) = (&self.ram_fg, &self.ram_inv, &mut self.ram_scratch) {
            let (ninv_opt, hist_opt) = if let Some((ref mb, sp)) = self.bundle {
                let all = mb.as_slice();
                let n = &all[sp.ninv.0..sp.ninv.1];
                let h = std::str::from_utf8(&all[sp.hist.0..sp.hist.1]).unwrap_or("");
                (if n.is_empty() { None } else { Some(n) }, if h.is_empty() { None } else { Some(h) })
            } else {
                (
                    if self.ninv_fallback.is_empty() { None } else { Some(self.ninv_fallback.as_slice()) },
                    if self.hist_fallback.is_empty() { None } else { Some(self.hist_fallback.as_str()) },
                )
            };
            tools::cmd_loc_ram(goal, fg, inv, ninv_opt, hist_opt, sc, limit, coarse, conf)?
        } else if let Some((ref mb, sp)) = self.bundle {
            let all = mb.as_slice();
            let raw_idx = &all[sp.idx.0..sp.idx.1];
            let inv = &all[sp.inv.0..sp.inv.1];
            let ninv = &all[sp.ninv.0..sp.ninv.1];
            let hist_s = std::str::from_utf8(&all[sp.hist.0..sp.hist.1]).unwrap_or("");
            tools::cmd_loc_mem(
                goal,
                raw_idx,
                if inv.is_empty() { None } else { Some(inv) },
                if ninv.is_empty() { None } else { Some(ninv) },
                if hist_s.is_empty() { None } else { Some(hist_s) },
                limit,
                coarse,
                &opts,
            )?
        } else {
            tools::cmd_loc_mem(
                goal,
                &self.idx_fallback,
                if self.inv_fallback.is_empty() { None } else { Some(&self.inv_fallback) },
                if self.ninv_fallback.is_empty() { None } else { Some(&self.ninv_fallback) },
                if self.hist_fallback.is_empty() { None } else { Some(&self.hist_fallback) },
                limit,
                coarse,
                &opts,
            )?
        };
        if self.cache.len() >= 256 {
            self.cache.clear();
        }
        self.cache.insert(cache_key, res.clone());
        Ok(res)
    }

    pub fn stats_json(&self) -> String {
        let mode = if self.bundle.is_some() { "zbnd1_mmap" } else { "ram_sidecars" };
        let bytes = match &self.bundle {
            Some((mb, _)) => mb.as_slice().len(),
            None => self.idx_fallback.len() + self.inv_fallback.len() + self.ninv_fallback.len() + self.hist_fallback.len(),
        };
        format!(
            "{{\"ok\":true,\"mode\":\"{mode}\",\"bytes\":{bytes},\"queries\":{},\"cache_hits\":{},\"reloads\":{}}}",
            self.queries, self.cache_hits, self.reloads
        )
    }
}

fn json_esc_local(s: &str) -> String {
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
        Err(e) => return (format!("{{\"ok\":false,\"err\":\"invalid json: {}\"}}", json_esc_local(&e)), false),
    };
    let cmd = val.get("cmd").and_then(crate::json::Value::as_str).unwrap_or("loc");
    match cmd {
        "ping" => ("{\"ok\":true,\"pong\":true}".to_string(), false),
        "stats" => (ram.stats_json(), false),
        "quit" | "stop" => ("{\"ok\":true,\"bye\":true}".to_string(), true),
        "loc" => {
            let q = val.get("q").and_then(crate::json::Value::as_str).unwrap_or("");
            if q.is_empty() {
                return ("{\"ok\":false,\"err\":\"missing q\"}".to_string(), false);
            }
            let n = val.get("n").and_then(crate::json::Value::as_usize).unwrap_or(10);
            let coarse = val.get("coarse").and_then(crate::json::Value::as_bool).unwrap_or(false);
            let conf = val.get("conf").and_then(crate::json::Value::as_bool).unwrap_or(false);
            let t0 = Instant::now();
            match ram.loc(q, n, coarse, conf) {
                Ok(out) => {
                    let ms = t0.elapsed().as_secs_f64() * 1000.0;
                    (format!("{{\"ok\":true,\"ms\":{ms:.3},\"out\":\"{}\"}}", json_esc_local(&out)), false)
                }
                Err(e) => (format!("{{\"ok\":false,\"err\":\"{}\"}}", json_esc_local(&e)), false),
            }
        }
        other => (format!("{{\"ok\":false,\"err\":\"unknown cmd: {}\"}}", json_esc_local(other)), false),
    }
}

pub fn serve_stdio(idx_path: &Path) -> Result<(), String> {
    let mut ram = RamIndex::load(idx_path)?;
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(l) = line else { break };
        let (resp, quit) = handle_line(&mut ram, &l);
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
            if t.is_empty() { return None; }
            let v = crate::json::parse(t).ok()?;
            let q = v.get("q")?.as_str()?.to_string();
            let n = v.get("n").and_then(crate::json::Value::as_usize).unwrap_or(10);
            let coarse = v.get("coarse").and_then(crate::json::Value::as_bool).unwrap_or(false);
            Some((q, n, coarse))
        })
        .collect();
    let (ninv_opt, hist_opt) = if let Some((ref mb, sp)) = ram.bundle {
        let all = mb.as_slice();
        let n = &all[sp.ninv.0..sp.ninv.1];
        let h = std::str::from_utf8(&all[sp.hist.0..sp.hist.1]).unwrap_or("");
        (if n.is_empty() { None } else { Some(n) }, if h.is_empty() { None } else { Some(h) })
    } else {
        (
            if ram.ninv_fallback.is_empty() { None } else { Some(ram.ninv_fallback.as_slice()) },
            if ram.hist_fallback.is_empty() { None } else { Some(ram.hist_fallback.as_str()) },
        )
    };
    let n_threads = threads.clamp(1, 16);
    let chunk_size = if queries.is_empty() { 1 } else { (queries.len() + n_threads - 1) / n_threads };
    let results: Vec<Vec<String>> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in queries.chunks(chunk_size) {
            handles.push(scope.spawn(move || {
                let mut sc = tools::RamScratch::new(fg.n_nodes(), fg.paths.len(), inv.n_files);
                let mut local = Vec::with_capacity(chunk.len());
                for (q, n, coarse) in chunk {
                    let t0 = Instant::now();
                    let resp = match tools::cmd_loc_ram(q, fg, inv, ninv_opt, hist_opt, &mut sc, *n, *coarse, false) {
                        Ok(out) => {
                            let ms = t0.elapsed().as_secs_f64() * 1000.0;
                            format!("{{\"ok\":true,\"ms\":{ms:.3},\"out\":\"{}\"}}", json_esc_local(&out))
                        }
                        Err(e) => format!("{{\"ok\":false,\"err\":\"{}\"}}", json_esc_local(&e)),
                    };
                    local.push(resp);
                }
                local
            }));
        }
        handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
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
    listener.set_nonblocking(true).map_err(|e| format!("nonblock:{e}"))?;
    let mut last_active = Instant::now();
    let mut buf = String::new();
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                last_active = Instant::now();
                let _ = stream.set_nonblocking(false);
                buf.clear();
                let mut reader = BufReader::new(stream.try_clone().map_err(|e| format!("clone:{e}"))?);
                if reader.read_line(&mut buf).is_ok() && !buf.is_empty() {
                    let (resp, quit) = handle_line(&mut ram, &buf);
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
pub fn try_query_daemon(idx_path: &Path, goal: &str, limit: usize, coarse: bool, conf: bool) -> Option<String> {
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
        val.get("out").and_then(crate::json::Value::as_str).map(String::from)
    } else {
        None
    }
}

fn resolve_mcp_idx(default_idx: &Path, args: &crate::json::Value) -> (PathBuf, PathBuf) {
    if let Some(repo) = args.get("repo").and_then(crate::json::Value::as_str) {
        let rp = PathBuf::from(repo);
        let git_idx = rp.join(".git/zincos/idx");
        if git_idx.exists() {
            return (git_idx, rp);
        }
        let dot_idx = rp.join(".zincos/idx");
        if dot_idx.exists() {
            return (dot_idx, rp);
        }
        return (git_idx, rp);
    }
    let root = infer_repo_root(default_idx).unwrap_or_else(|| PathBuf::from("."));
    (default_idx.to_path_buf(), root)
}

fn infer_repo_root(idx_path: &Path) -> Option<PathBuf> {
    // Expect `<root>/.git/zincos/idx` or `<root>/.zincos/idx`
    let p1 = idx_path.parent()?;
    if p1.file_name().and_then(|s| s.to_str()) == Some("zincos") {
        let p2 = p1.parent()?;
        if p2.file_name().and_then(|s| s.to_str()) == Some(".git") {
            return p2.parent().map(Path::to_path_buf);
        }
    }
    if p1.file_name().and_then(|s| s.to_str()) == Some(".zincos") {
        return p1.parent().map(Path::to_path_buf);
    }
    None
}

/// Auto-build index + ZBND1 bundle on first MCP miss — strictly gated on `<root>/.git`
/// so we never accidentally scan `/` or `$HOME`.
fn ensure_mcp_idx(idx_path: &Path) -> Result<(), String> {
    if idx_path.exists() {
        return Ok(());
    }
    rebuild_mcp_idx(idx_path)
}

fn rebuild_mcp_idx(idx_path: &Path) -> Result<(), String> {
    let Some(root) = infer_repo_root(idx_path) else {
        return Err(format!("Index not ready at {}. Run `zincos b .` first.", idx_path.display()));
    };
    if !root.join(".git").exists() {
        return Err(format!("No .git directory at {}. Run `zincos b <dir>` first.", root.display()));
    }
    if let Some(parent) = idx_path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
    }
    let inv = PathBuf::from(format!("{}.inv", idx_path.display()));
    let g = crate::scan::scan_dir_with_inv(&root, Some(&inv));
    g.save(idx_path).map_err(|e| format!("save idx:{e}"))?;
    let hist = PathBuf::from(format!("{}.hist", idx_path.display()));
    crate::intel::build_hist_index(&root, &hist);
    let _ = write_bundle(idx_path);
    Ok(())
}

fn mcp_tools_list_json() -> &'static str {
    concat!(
        r#"{"tools":["#,
        r#"{"name":"zincos_brief","description":"ONE-SHOT agent briefing: combines loc + lean slice of top symbol + compact signatures within a hard token budget. Prefer this over separate loc -> sig -> read calls.","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (auto-indexes if .git exists)."},"n":{"type":"integer","default":3},"budget":{"type":"integer","default":1500}},"required":["query"]}},"#,
        r#"{"name":"zincos_loc","description":"Locate relevant files, ranked symbols, and line numbers for a task or bug report (BM25F + PPR + co-change, RAM-resident, auto-indexes if .git exists).","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"n":{"type":"integer","default":10},"coarse":{"type":"boolean","default":false}},"required":["query"]}},"#,
        r#"{"name":"zincos_ctx","description":"Build U-shape token-budgeted context pack with dependencies and symbol signatures.","inputSchema":{"type":"object","properties":{"task":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"budget":{"type":"integer","default":2000}},"required":["task"]}},"#,
        r#"{"name":"zincos_sig","description":"Extract signatures and types of a file without function bodies.","inputSchema":{"type":"object","properties":{"path":{"type":"string"},"compact":{"type":"boolean","default":true}},"required":["path"]}},"#,
        r#"{"name":"zincos_extract","description":"Extract one or multiple symbols, base36 ids, or line ranges (file:sym, file:a-b, id) in a single call with optional lean pruning, variable slice, or goal hint.","inputSchema":{"type":"object","properties":{"spec":{"type":"string","description":"Single target spec: file:sym, file:a-b, file:line, or base36 id from zincos_loc."},"specs":{"type":"array","items":{"type":"string"},"description":"Batch of target specs to extract in one call."},"lean":{"type":"boolean","default":true},"slice":{"type":"string","description":"Optional variable name for slicing."},"hint":{"type":"string","description":"Optional goal hint for line pruning."},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."}}}},"#,
        r#"{"name":"zincos_anchor","description":"Return minimal unique edit anchor for file:line or file:symbol.","inputSchema":{"type":"object","properties":{"target":{"type":"string"}},"required":["target"]}},"#,
        r#"{"name":"zincos_impact","description":"Show change impact, callers, co-changed files, and untested targets for current git diff.","inputSchema":{"type":"object","properties":{"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"topo":{"type":"boolean","default":false}}}},"#,
        r#"{"name":"zincos_grep","description":"Fast literal case-insensitive search (supports a|b alternation, runtime AVX2).","inputSchema":{"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string","default":"."},"code_only":{"type":"boolean","default":false},"all":{"type":"boolean","default":false,"description":"Disable 6-hit per-file cap (auto-on for single-file path)."}},"required":["pattern"]}},"#,
        r#"{"name":"zincos_find","description":"Fast file path search (supports a|b alternation).","inputSchema":{"type":"object","properties":{"pattern":{"type":"string"},"path":{"type":"string","default":"."}},"required":["pattern"]}}"#,
        r#"]}"#
    )
}

fn mcp_error(id: &str, code: i32, msg: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"error":{{"code":{code},"message":"{}"}}}}"#,
        json_esc_local(msg)
    )
}

fn mcp_tool_result(id: &str, text: &str, is_error: bool) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"result":{{"content":[{{"type":"text","text":"{}"}}],"isError":{is_error}}}}}"#,
        json_esc_local(text)
    )
}

fn req_str<'a>(args: &'a crate::json::Value, key: &str) -> Result<&'a str, String> {
    match args.get(key) {
        Some(crate::json::Value::Str(s)) if !s.is_empty() => Ok(s.as_str()),
        Some(_) => Err(format!("invalid param '{key}': expected non-empty string")),
        None => Err(format!("missing required param '{key}'")),
    }
}

fn opt_usize(args: &crate::json::Value, key: &str, default: usize) -> Result<usize, String> {
    match args.get(key) {
        None | Some(crate::json::Value::Null) => Ok(default),
        Some(v) => v.as_usize().ok_or_else(|| format!("invalid param '{key}': expected non-negative integer")),
    }
}

fn opt_bool(args: &crate::json::Value, key: &str, default: bool) -> Result<bool, String> {
    match args.get(key) {
        None | Some(crate::json::Value::Null) => Ok(default),
        Some(v) => v.as_bool().ok_or_else(|| format!("invalid param '{key}': expected boolean")),
    }
}

fn mcp_handle_line(ram: &mut Option<RamIndex>, idx_path: &Path, line: &str) -> Option<String> {
    let t = line.trim();
    if t.is_empty() {
        return None;
    }
    let val = match crate::json::parse(t) {
        Ok(v) => v,
        Err(e) => return Some(mcp_error("null", -32700, &format!("Parse error: {e}"))),
    };
    if val.as_obj().is_none() {
        return Some(mcp_error("null", -32600, "Invalid Request: expected JSON object"));
    }
    let id = match val.get("id") {
        None => return None, // JSON-RPC notification -> no response
        Some(v) => match v.to_json_id() {
            Some(s) => s,
            None => return Some(mcp_error("null", -32600, "Invalid Request: bad id type")),
        },
    };
    let Some(method) = val.get("method").and_then(crate::json::Value::as_str) else {
        return Some(mcp_error(&id, -32600, "Invalid Request: missing method string"));
    };

    match method {
        "initialize" => Some(format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"protocolVersion":"2024-11-05","capabilities":{{"tools":{{}}}},"serverInfo":{{"name":"zincos","version":"{}"}}}}}}"#,
            env!("CARGO_PKG_VERSION")
        )),
        "ping" => Some(format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{{}}}}"#)),
        "tools/list" => Some(format!(r#"{{"jsonrpc":"2.0","id":{id},"result":{}}}"#, mcp_tools_list_json())),
        "tools/call" => {
            let Some(params) = val.get("params") else {
                return Some(mcp_error(&id, -32602, "Invalid params: missing params object"));
            };
            let Some(tool) = params.get("name").and_then(crate::json::Value::as_str) else {
                return Some(mcp_error(&id, -32602, "Invalid params: missing tool name"));
            };
            let empty_obj = crate::json::Value::Obj(std::collections::BTreeMap::new());
            let args = match params.get("arguments") {
                None | Some(crate::json::Value::Null) => &empty_obj,
                Some(a) if a.as_obj().is_some() => a,
                Some(_) => return Some(mcp_error(&id, -32602, "Invalid params: arguments must be an object")),
            };
            let (target_idx, repo_root) = resolve_mcp_idx(idx_path, args);
            let res: Result<String, String> = match tool {
                "zincos_brief" => {
                    let q = match req_str(args, "query") {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let n = match opt_usize(args, "n", 3) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let budget = match opt_usize(args, "budget", 1500) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    if let Err(e) = ensure_mcp_idx(&target_idx) {
                        return Some(mcp_tool_result(&id, &e, true));
                    }
                    tools::cmd_brief(q, &target_idx, &repo_root, n, budget)
                }
                "zincos_loc" => {
                    let q = match req_str(args, "query") {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let n = match opt_usize(args, "n", 10) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let coarse = match opt_bool(args, "coarse", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    if let Err(e) = ensure_mcp_idx(&target_idx) {
                        return Some(mcp_tool_result(&id, &e, true));
                    }
                    let need_load = ram.as_ref().map(|r| r.idx_path != target_idx).unwrap_or(true);
                    if need_load {
                        match RamIndex::load(&target_idx) {
                            Ok(r) => *ram = Some(r),
                            Err(e) => {
                                return Some(mcp_tool_result(
                                    &id,
                                    &format!("Index not ready at {} ({e}). Run `zincos b .` first.", target_idx.display()),
                                    true,
                                ));
                            }
                        }
                    }
                    let r = ram.as_mut().unwrap();
                    let first = r.loc(q, n, coarse, false);
                    match first {
                        Ok(ref out) if out.trim() == "0hit" || out.contains("-- low conf") => {
                            if rebuild_mcp_idx(&target_idx).is_ok() {
                                if let Ok(fresh) = RamIndex::load(&target_idx) {
                                    *ram = Some(fresh);
                                    ram.as_mut().unwrap().loc(q, n, coarse, false)
                                } else {
                                    first
                                }
                            } else {
                                first
                            }
                        }
                        other => other,
                    }
                }
                "zincos_ctx" => {
                    let task = match req_str(args, "task") {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let budget = match opt_usize(args, "budget", 2000) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    if let Err(e) = ensure_mcp_idx(&target_idx) {
                        return Some(mcp_tool_result(&id, &e, true));
                    }
                    crate::intel::cmd_ctx(task, &target_idx, budget)
                }
                "zincos_sig" => {
                    let p = match req_str(args, "path") {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let compact = match opt_bool(args, "compact", true) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    tools::cmd_sig_opts(Path::new(p), compact)
                }
                "zincos_extract" => {
                    let mut targets: Vec<&str> = Vec::new();
                    if let Some(v) = args.get("spec") {
                        match v {
                            crate::json::Value::Null => {}
                            crate::json::Value::Str(s) if !s.is_empty() => targets.push(s.as_str()),
                            _ => return Some(mcp_error(&id, -32602, "invalid param 'spec': expected non-empty string")),
                        }
                    }
                    if let Some(v) = args.get("specs") {
                        match v {
                            crate::json::Value::Null => {}
                            crate::json::Value::Arr(arr) => {
                                for item in arr {
                                    match item {
                                        crate::json::Value::Str(s) if !s.is_empty() => targets.push(s.as_str()),
                                        _ => return Some(mcp_error(&id, -32602, "invalid param 'specs': expected array of non-empty strings")),
                                    }
                                }
                            }
                            _ => return Some(mcp_error(&id, -32602, "invalid param 'specs': expected array of strings")),
                        }
                    }
                    if targets.is_empty() {
                        return Some(mcp_error(&id, -32602, "missing required param 'spec' or 'specs'"));
                    }
                    let lean = match opt_bool(args, "lean", true) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let slice_var = match args.get("slice") {
                        None | Some(crate::json::Value::Null) => None,
                        Some(crate::json::Value::Str(s)) if !s.is_empty() => Some(s.as_str()),
                        Some(_) => return Some(mcp_error(&id, -32602, "invalid param 'slice': expected non-empty string")),
                    };
                    let hint = match args.get("hint") {
                        None | Some(crate::json::Value::Null) => None,
                        Some(crate::json::Value::Str(s)) if !s.is_empty() => Some(s.as_str()),
                        Some(_) => return Some(mcp_error(&id, -32602, "invalid param 'hint': expected non-empty string")),
                    };
                    let mut combined = String::new();
                    let mut ok_count = 0usize;
                    let mut errors: Vec<String> = Vec::new();
                    for spec in &targets {
                        let resolved_spec = if let Some((file_s, sel)) = spec.rsplit_once(':') {
                            let p = Path::new(file_s);
                            if !p.is_file() && repo_root.join(file_s).is_file() {
                                format!("{}:{sel}", repo_root.join(file_s).display())
                            } else {
                                (*spec).to_string()
                            }
                        } else {
                            (*spec).to_string()
                        };
                        match tools::cmd_extract(&resolved_spec, &target_idx, lean, slice_var, hint) {
                            Ok(chunk) => {
                                if !combined.is_empty() && !chunk.is_empty() {
                                    combined.push('\n');
                                }
                                combined.push_str(&chunk);
                                ok_count += 1;
                            }
                            Err(e) => {
                                errors.push(format!("E:{spec}: {e}"));
                            }
                        }
                    }
                    if ok_count == 0 {
                        Err(errors.join("\n"))
                    } else {
                        if !errors.is_empty() {
                            if !combined.ends_with('\n') {
                                combined.push('\n');
                            }
                            combined.push_str(&errors.join("\n"));
                            combined.push('\n');
                        }
                        Ok(combined)
                    }
                }
                "zincos_anchor" => {
                    let target = match req_str(args, "target") {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    crate::intel::cmd_anchor(target)
                }
                "zincos_impact" => {
                    let topo = match opt_bool(args, "topo", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    tools::cmd_impact(&target_idx, &[], topo)
                }
                "zincos_grep" => {
                    let pat = match req_str(args, "pattern") {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let root = match args.get("path") {
                        None | Some(crate::json::Value::Null) => ".",
                        Some(crate::json::Value::Str(s)) if !s.is_empty() => s.as_str(),
                        Some(_) => return Some(mcp_error(&id, -32602, "invalid param 'path': expected string")),
                    };
                    let code_only = match opt_bool(args, "code_only", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let all_hits = match opt_bool(args, "all", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let opts = tools::GrepOpts { code_only, all_hits, ..tools::GrepOpts::default() };
                    tools::cmd_grep_opts(pat, Path::new(root), &opts).map(|g| g.out)
                }
                "zincos_find" => {
                    let pat = match req_str(args, "pattern") {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let root = match args.get("path") {
                        None | Some(crate::json::Value::Null) => ".",
                        Some(crate::json::Value::Str(s)) if !s.is_empty() => s.as_str(),
                        Some(_) => return Some(mcp_error(&id, -32602, "invalid param 'path': expected string")),
                    };
                    tools::cmd_find(pat, Path::new(root)).map(|g| g.out)
                }
                other => Err(format!("unknown tool: {other}")),
            };
            Some(match res {
                Ok(out) => mcp_tool_result(&id, &out, false),
                Err(e) => mcp_tool_result(&id, &e, true),
            })
        }
        _ => Some(mcp_error(&id, -32601, &format!("Method not found: {method}"))),
    }
}

/// Minimal zero-dependency MCP (Model Context Protocol) JSON-RPC 2.0 server over stdio.
pub fn serve_mcp(idx_path: &Path) -> Result<(), String> {
    // Load eagerly when available so first `zincos_loc` is sub-millisecond, but don't fail startup if unindexed.
    let mut ram = RamIndex::load(idx_path).ok();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("stdin:{e}"))?;
        if let Some(resp) = mcp_handle_line(&mut ram, idx_path, &line) {
            let _ = writeln!(out, "{resp}");
            let _ = out.flush();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zbnd1_mmap_and_ram_index_work() {
        let tmp = std::env::temp_dir().join(format!("zincos_srv_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/auth.rs"), "pub fn check_token(tok: &str) -> bool { !tok.is_empty() }\n").unwrap();
        let idx = tmp.join("idx");
        let inv = PathBuf::from(format!("{}.inv", idx.display()));
        let g = crate::scan::scan_dir_with_inv(&tmp, Some(&inv));
        g.save(&idx).unwrap();
        let bnd = write_bundle(&idx).unwrap();
        assert!(bnd.is_file());
        let mb = MappedBuf::open_ro(&bnd).unwrap();
        let sp = parse_bundle_spans(mb.as_slice()).unwrap();
        assert_eq!(sp.idx.1 - sp.idx.0, fs::metadata(&idx).unwrap().len() as usize);

        let mut ram = RamIndex::load(&idx).unwrap();
        let (r1, q1) = handle_line(&mut ram, r#"{"cmd":"loc","q":"check_token","n":5,"coarse":true}"#);
        assert!(!q1 && r1.contains("\"ok\":true") && r1.contains("src/auth.rs"), "got: {r1}");
        let (r2, _) = handle_line(&mut ram, r#"{"cmd":"loc","q":"check_token","n":5,"coarse":true}"#);
        assert!(r2.contains("src/auth.rs"));
        assert_eq!(ram.cache_hits, 1);
        let (st, _) = handle_line(&mut ram, r#"{"cmd":"stats"}"#);
        assert!(st.contains("zbnd1_mmap"), "got: {st}");
        let (bad, _) = handle_line(&mut ram, r#"{not json"#);
        assert!(bad.contains("invalid json"), "got: {bad}");
        let (_, q2) = handle_line(&mut ram, r#"{"cmd":"quit"}"#);
        assert!(q2);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_jsonrpc_protocol_and_fuzz_cases_work() {
        let mut ram = None;
        let fake_idx = Path::new("/tmp/zincos_nonexistent_mcp_idx");
        let init = mcp_handle_line(
            &mut ram,
            fake_idx,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        ).unwrap();
        assert!(init.contains("\"protocolVersion\":\"2024-11-05\"") && init.contains("\"id\":1"));
        assert!(mcp_handle_line(&mut ram, fake_idx, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        let list = mcp_handle_line(&mut ram, fake_idx, r#"{"jsonrpc":"2.0","id":"abc","method":"tools/list"}"#).unwrap();
        assert!(list.contains("zincos_loc") && list.contains("zincos_sig") && list.contains("zincos_extract") && list.contains("\"id\":\"abc\""));
        let ping = mcp_handle_line(&mut ram, fake_idx, r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#).unwrap();
        assert!(ping.contains("\"result\":{}"));
        let unkn = mcp_handle_line(&mut ram, fake_idx, r#"{"jsonrpc":"2.0","id":3,"method":"bogus"}"#).unwrap();
        assert!(unkn.contains("-32601"));
        // Parse error (-32700)
        let perr = mcp_handle_line(&mut ram, fake_idx, r#"{"jsonrpc":"2.0", broken"#).unwrap();
        assert!(perr.contains("-32700"), "got: {perr}");
        // Invalid request (-32600)
        let ireq = mcp_handle_line(&mut ram, fake_idx, r#"[1, 2, 3]"#).unwrap();
        assert!(ireq.contains("-32600"), "got: {ireq}");
        // Missing required param (-32602)
        let mparam = mcp_handle_line(
            &mut ram,
            fake_idx,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_loc","arguments":{}}}"#,
        ).unwrap();
        assert!(mparam.contains("-32602"), "got: {mparam}");
        // Wrong param type (-32602)
        let btype = mcp_handle_line(
            &mut ram,
            fake_idx,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"zincos_loc","arguments":{"query":"foo","n":"ten"}}}"#,
        ).unwrap();
        assert!(btype.contains("-32602"), "got: {btype}");
        // Colliding key names inside nested arguments + \uXXXX escape
        let nested = mcp_handle_line(
            &mut ram,
            fake_idx,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"arguments":{"query":"{\"name\":\"fake\"} \u00e9","n":5},"name":"zincos_loc"}}"#,
        ).unwrap();
        assert!(nested.contains("\"isError\":true") && nested.contains("zincos b ."), "got: {nested}");

        // zincos_extract: missing spec (-32602) and valid file:symbol + file:a-b extraction
        let ex_missing = mcp_handle_line(
            &mut ram,
            fake_idx,
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"zincos_extract","arguments":{}}}"#,
        ).unwrap();
        assert!(ex_missing.contains("-32602"), "got: {ex_missing}");
        let ex_tmp = std::env::temp_dir().join(format!("zincos_mcp_ex_{}.py", std::process::id()));
        fs::write(&ex_tmp, "def alpha():\n    return 1\n\ndef beta(x):\n    y = x + 2\n    return y\n").unwrap();
        let ex_sym = mcp_handle_line(
            &mut ram,
            fake_idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"{}:beta","lean":true}}}}}}"#,
                ex_tmp.display()
            ),
        ).unwrap();
        assert!(ex_sym.contains("\"isError\":false") && ex_sym.contains("def beta") && !ex_sym.contains("def alpha"), "got: {ex_sym}");
        let ex_batch = mcp_handle_line(
            &mut ram,
            fake_idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"specs":["{0}:alpha","{0}:beta"],"lean":true}}}}}}"#,
                ex_tmp.display()
            ),
        ).unwrap();
        assert!(ex_batch.contains("\"isError\":false") && ex_batch.contains("def alpha") && ex_batch.contains("def beta"), "got: {ex_batch}");
        // Partial success in batch specs: valid symbol still returned alongside error line
        let ex_partial = mcp_handle_line(
            &mut ram,
            fake_idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"specs":["{0}:missing_sym","{0}:beta"],"lean":true}}}}}}"#,
                ex_tmp.display()
            ),
        ).unwrap();
        assert!(ex_partial.contains("\"isError\":false") && ex_partial.contains("def beta") && ex_partial.contains("E:"), "got: {ex_partial}");
        let _ = fs::remove_file(&ex_tmp);

        // Stale RamIndex auto-rebuild in zincos_loc when a brand-new symbol is added to a git repo
        let stale_tmp = std::env::temp_dir().join(format!("zincos_mcp_stale_{}", std::process::id()));
        let _ = fs::remove_dir_all(&stale_tmp);
        fs::create_dir_all(stale_tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(stale_tmp.join("src")).unwrap();
        fs::write(stale_tmp.join("src/old.rs"), "pub fn old_marker() {}\n").unwrap();
        let stale_idx = stale_tmp.join(".git/zincos/idx");
        let _ = rebuild_mcp_idx(&stale_idx).unwrap();
        let mut live_ram = Some(RamIndex::load(&stale_idx).unwrap());
        fs::write(stale_tmp.join("src/new.rs"), "pub fn brand_new_mcp_symbol() -> u32 { 7 }\n").unwrap();
        let loc_fresh = mcp_handle_line(
            &mut live_ram,
            &stale_idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"brand_new_mcp_symbol","repo":"{}"}}}}}}"#,
                stale_tmp.display()
            ),
        ).unwrap();
        assert!(loc_fresh.contains("\"isError\":false") && loc_fresh.contains("src/new.rs"), "got: {loc_fresh}");
        let _ = fs::remove_dir_all(&stale_tmp);
    }

    #[test]
    fn zbnd1_atomic_rewrite_keeps_live_mmap_valid() {
        let tmp = std::env::temp_dir().join(format!("zincos_atomic_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/a.rs"), "pub fn first_fn() {}\n").unwrap();
        let idx = tmp.join("idx");
        let inv = PathBuf::from(format!("{}.inv", idx.display()));
        crate::scan::scan_dir_with_inv(&tmp, Some(&inv)).save(&idx).unwrap();
        let bnd = write_bundle(&idx).unwrap();
        let live_mb = MappedBuf::open_ro(&bnd).unwrap();
        let old_len = live_mb.as_slice().len();

        // Rewrite bundle atomically while old mmap stays alive
        fs::write(tmp.join("src/b.rs"), "pub fn second_fn_with_longer_name() {}\n").unwrap();
        crate::scan::scan_dir_with_inv(&tmp, Some(&inv)).save(&idx).unwrap();
        let _ = write_bundle(&idx).unwrap();
        // Old mapping must remain intact and valid
        assert_eq!(live_mb.as_slice().len(), old_len);
        assert!(live_mb.as_slice().starts_with(BND_MAGIC));
        let _ = fs::remove_dir_all(&tmp);
    }
}
