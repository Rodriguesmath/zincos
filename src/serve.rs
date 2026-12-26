//! Nível 1 (H144 single-file bundle `ZBND1`), Nível 2 (RAM-resident `zincos serve`
//! via Unix socket / `--stdio` JSONL), and Nível 3 (read-only Unix `mmap` zero-dep).

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::graph::FxHashMap;
use crate::planner::{ConfidenceLevel, assess_uncertainty, normalized_cache_key};
use crate::session::{
    CompositionalCache, ContextLedger, DEFAULT_SESSION_TTL_SECS, DeltaStatus, IndexState,
    PendingEvidence, ScopedEvidenceInput, SessionId, SessionManager, SessionState,
    compute_context_delta_checked, file_content_revision, file_mtime_ns, fnv1a64_bytes,
};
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
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = PathBuf::from(format!(
        "{}.tmp.{}.{}",
        out_path.display(),
        std::process::id(),
        nanos
    ));
    let mut tmp_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp_path)?;
    if let Err(e) = tmp_file.write_all(&out).and_then(|()| tmp_file.flush()) {
        drop(tmp_file);
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    drop(tmp_file);
    if let Err(e) = fs::rename(&tmp_path, &out_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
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
    pub generation: u64,
    pub fingerprint: u64,
    pub cache_hits: u64,
    pub queries: u64,
}

impl RamIndex {
    pub fn load(idx_path: &Path) -> Result<Self, String> {
        Self::load_with_generation(idx_path, 1)
    }

    pub fn load_with_generation(idx_path: &Path, gen: u64) -> Result<Self, String> {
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
            generation: 0,
            fingerprint: 0,
            cache_hits: 0,
            queries: 0,
        };
        s.reload()?;
        s.generation = gen;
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
            let prev_gen = self.generation;
            self.reload()?;
            return Ok(self.generation != prev_gen);
        }
        Ok(false)
    }

    fn reload(&mut self) -> Result<(), String> {
        if self.bnd_path.is_file() {
            let mb = MappedBuf::open_ro(&self.bnd_path).map_err(|e| format!("mmap:{e}"))?;
            let Some(spans) = parse_bundle_spans(mb.as_slice()) else {
                return Err("corrupt index".into());
            };
            let all = mb.as_slice();
            let idx_bytes = &all[spans.idx.0..spans.idx.1];
            let inv_bytes = &all[spans.inv.0..spans.inv.1];
            let fg = crate::graph::OwnedFastLoc::from_bytes(idx_bytes);
            let inv = crate::intel::FlatInv3::from_zinv3_bytes(inv_bytes);
            let (Some(fg), Some(inv)) = (fg, inv) else {
                return Err("corrupt index".into());
            };
            let new_fingerprint = crate::session::fnv1a64_bytes(&[idx_bytes, inv_bytes]);
            let mtime = fs::metadata(&self.bnd_path).and_then(|m| m.modified()).ok();
            if self.reloads > 0 && new_fingerprint == self.fingerprint {
                self.mtime = mtime;
                return Ok(());
            }
            let scratch = tools::RamScratch::new(fg.n_nodes(), fg.paths.len(), inv.n_files);
            self.ram_scratch = Some(scratch);
            self.ram_fg = Some(fg);
            self.ram_inv = Some(inv);
            self.mtime = mtime;
            self.bundle = Some((mb, spans));
            self.idx_fallback.clear();
            self.inv_fallback.clear();
            self.ninv_fallback.clear();
            self.hist_fallback.clear();
            self.cache.clear();
            self.reloads += 1;
            self.generation += 1;
            self.fingerprint = new_fingerprint;
            return Ok(());
        }
        let idx_fallback = fs::read(&self.idx_path).map_err(|e| format!("load:{e}"))?;
        let inv_fallback = fs::read(format!("{}.inv", self.idx_path.display())).unwrap_or_default();
        let fg = crate::graph::OwnedFastLoc::from_bytes(&idx_fallback);
        let inv = crate::intel::FlatInv3::from_zinv3_bytes(&inv_fallback);
        let (Some(fg), Some(inv)) = (fg, inv) else {
            return Err("corrupt index".into());
        };
        let new_fingerprint = crate::session::fnv1a64_bytes(&[&idx_fallback, &inv_fallback]);
        let mtime = fs::metadata(&self.idx_path).and_then(|m| m.modified()).ok();
        if self.reloads > 0 && new_fingerprint == self.fingerprint {
            self.mtime = mtime;
            return Ok(());
        }
        let ninv_fallback = fs::read(format!("{}.ninv", self.idx_path.display())).unwrap_or_default();
        let hist_fallback = fs::read_to_string(format!("{}.hist", self.idx_path.display())).unwrap_or_default();
        let scratch = tools::RamScratch::new(fg.n_nodes(), fg.paths.len(), inv.n_files);
        self.ram_scratch = Some(scratch);
        self.bundle = None;
        self.idx_fallback = idx_fallback;
        self.inv_fallback = inv_fallback;
        self.ninv_fallback = ninv_fallback;
        self.hist_fallback = hist_fallback;
        self.ram_fg = Some(fg);
        self.ram_inv = Some(inv);
        self.mtime = mtime;
        self.cache.clear();
        self.reloads += 1;
        self.generation += 1;
        self.fingerprint = new_fingerprint;
        Ok(())
    }

    pub fn loc(&mut self, goal: &str, limit: usize, coarse: bool, conf: bool) -> Result<String, String> {
        let opts = LocOpts { conf, ..Default::default() };
        self.loc_with_opts(goal, limit, coarse, &opts)
    }

    pub fn loc_with_opts(&mut self, goal: &str, limit: usize, coarse: bool, opts: &LocOpts) -> Result<String, String> {
        self.check_reload()?;
        self.queries += 1;
        let conf = opts.conf;
        let cache_key = format!("{limit}:{coarse}:{conf}:{}:{goal}", opts.exact);
        if let Some(hit) = self.cache.get(&cache_key) {
            self.cache_hits += 1;
            return Ok(hit.clone());
        }
        let res = if !opts.exact {
            if let (Some(ref fg), Some(ref inv), Some(ref mut sc)) = (&self.ram_fg, &self.ram_inv, &mut self.ram_scratch) {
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
                    opts,
                )?
            } else {
                tools::cmd_loc_mem(
                    goal,
                    &self.idx_fallback,
                    if self.inv_fallback.is_empty() { None } else { Some(self.inv_fallback.as_slice()) },
                    if self.ninv_fallback.is_empty() { None } else { Some(self.ninv_fallback.as_slice()) },
                    if self.hist_fallback.is_empty() { None } else { Some(self.hist_fallback.as_str()) },
                    limit,
                    coarse,
                    opts,
                )?
            }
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
                opts,
            )?
        } else {
            tools::cmd_loc_mem(
                goal,
                &self.idx_fallback,
                if self.inv_fallback.is_empty() { None } else { Some(self.inv_fallback.as_slice()) },
                if self.ninv_fallback.is_empty() { None } else { Some(self.ninv_fallback.as_slice()) },
                if self.hist_fallback.is_empty() { None } else { Some(self.hist_fallback.as_str()) },
                limit,
                coarse,
                opts,
            )?
        };
        if self.cache.len() >= 256 {
            self.cache.clear();
        }
        self.cache.insert(cache_key, res.clone());
        Ok(res)
    }

    pub(crate) fn fast_loc(&self) -> Option<&crate::graph::OwnedFastLoc> {
        self.ram_fg.as_ref()
    }

    pub(crate) fn idx_bytes(&self) -> Option<&[u8]> {
        if let Some((ref mb, sp)) = self.bundle {
            let s = &mb.as_slice()[sp.idx.0..sp.idx.1];
            if s.is_empty() { None } else { Some(s) }
        } else if self.idx_fallback.is_empty() {
            None
        } else {
            Some(self.idx_fallback.as_slice())
        }
    }

    pub(crate) fn hist_str(&self) -> Option<&str> {
        if let Some((ref mb, sp)) = self.bundle {
            let h = std::str::from_utf8(&mb.as_slice()[sp.hist.0..sp.hist.1]).unwrap_or("");
            if h.is_empty() { None } else { Some(h) }
        } else if self.hist_fallback.is_empty() {
            None
        } else {
            Some(self.hist_fallback.as_str())
        }
    }

    pub fn stats_json(&self) -> String {
        let mode = if self.bundle.is_some() { "zbnd1_mmap" } else { "ram_sidecars" };
        let bytes = match &self.bundle {
            Some((mb, _)) => mb.as_slice().len(),
            None => self.idx_fallback.len() + self.inv_fallback.len() + self.ninv_fallback.len() + self.hist_fallback.len(),
        };
        format!(
            "{{\"ok\":true,\"mode\":\"{mode}\",\"bytes\":{bytes},\"queries\":{},\"cache_hits\":{},\"reloads\":{},\"generation\":{}}}",
            self.queries, self.cache_hits, self.reloads, self.generation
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
    let chunk_size = if queries.is_empty() { 1 } else { queries.len().div_ceil(n_threads) };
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

fn infer_repo_from_abs_hint(hint: &str) -> Option<PathBuf> {
    let raw = hint.split(':').next().unwrap_or(hint).trim();
    if raw.is_empty() {
        return None;
    }
    let p = Path::new(raw);
    if !p.is_absolute() {
        return None;
    }
    let mut cur = if p.is_file() { p.parent()? } else { p };
    loop {
        if cur.join(".git").exists() || cur.join(".zincos/idx").exists() {
            return Some(cur.to_path_buf());
        }
        cur = cur.parent()?;
    }
}

fn repo_idx_pair(rp: PathBuf) -> (PathBuf, PathBuf) {
    let git_idx = rp.join(".git/zincos/idx");
    if git_idx.exists() {
        return (git_idx, rp);
    }
    let dot_idx = rp.join(".zincos/idx");
    if dot_idx.exists() {
        return (dot_idx, rp);
    }
    (git_idx, rp)
}

fn resolve_mcp_idx(default_idx: &Path, args: &crate::json::Value) -> (PathBuf, PathBuf) {
    if let Some(repo) = args.get("repo").and_then(crate::json::Value::as_str) {
        return repo_idx_pair(PathBuf::from(repo));
    }
    // Safe inference only from unambiguous absolute path/target/spec/paths[0] inside a repo root.
    for key in ["path", "target", "spec"] {
        if let Some(hint) = args.get(key).and_then(crate::json::Value::as_str) {
            if let Some(inferred) = infer_repo_from_abs_hint(hint) {
                return repo_idx_pair(inferred);
            }
        }
    }
    if let Some(crate::json::Value::Arr(arr)) = args.get("paths") {
        for item in arr {
            if let Some(hint) = item.as_str() {
                if let Some(inferred) = infer_repo_from_abs_hint(hint) {
                    return repo_idx_pair(inferred);
                }
            }
        }
    }
    let root = infer_repo_root(default_idx).unwrap_or_else(|| PathBuf::from("."));
    (default_idx.to_path_buf(), root)
}

fn infer_repo_root(idx_path: &Path) -> Option<PathBuf> {
    // Expect `<root>/.git/zincos/idx` or `<root>/.zincos/idx`
    let non_empty_parent = |p: &Path| {
        p.parent().map(|parent| {
            if parent.as_os_str().is_empty() {
                PathBuf::from(".")
            } else {
                parent.to_path_buf()
            }
        })
    };
    let p1 = idx_path.parent()?;
    if p1.file_name().and_then(|s| s.to_str()) == Some("zincos") {
        let p2 = p1.parent()?;
        if p2.file_name().and_then(|s| s.to_str()) == Some(".git") {
            return non_empty_parent(p2);
        }
    }
    if p1.file_name().and_then(|s| s.to_str()) == Some(".zincos") {
        return non_empty_parent(p1);
    }
    None
}

/// Auto-build index + ZBND1 bundle on first MCP miss — strictly gated on `<root>/.git`
/// so we never accidentally scan `/` or `$HOME`. Also upgrades legacy pre-ZINV3 / missing-bundle
/// indexes automatically when `<root>/.git` exists.
fn ensure_mcp_idx(idx_path: &Path) -> Result<(), String> {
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

fn rebuild_mcp_idx(idx_path: &Path) -> Result<(), String> {
    let Some(root) = infer_repo_root(idx_path) else {
        return Err(format!("Index not ready at {}. Run `zincos b .` first.", idx_path.display()));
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
        "#zincos-schema={}\n{}",
        crate::INDEX_SCHEMA_VER,
        crate::intel::compute_manifest(&root)
    );
    let _ = fs::write(&mt_path, manifest);
    Ok(())
}

fn is_parent_multi_repo_workspace(dir: &Path) -> bool {
    if dir.join(".git").exists() || dir.join(".zincos/idx").exists() {
        return false;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    let mut child_repos = 0usize;
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() && (p.join(".git").exists() || p.join(".zincos/idx").exists()) {
            child_repos += 1;
            if child_repos >= 1 {
                return true;
            }
        }
    }
    false
}

/// Validate explicit `repo` argument if supplied.
/// Returns `Ok(None)` when absent/null, `Ok(Some(canon_dir))` when valid, or `Err((is_invalid_param, msg))`.
fn parse_explicit_repo_arg(args: &crate::json::Value) -> Result<Option<PathBuf>, (bool, String)> {
    match args.get("repo") {
        None | Some(crate::json::Value::Null) => Ok(None),
        Some(crate::json::Value::Str(s)) if !s.trim().is_empty() => {
            let p = PathBuf::from(s.trim());
            let canon = fs::canonicalize(&p)
                .map_err(|_| (false, format!("repo root not found: {}", p.display())))?;
            if !canon.is_dir() {
                return Err((false, format!("repo root is not a directory: {}", p.display())));
            }
            Ok(Some(canon))
        }
        Some(_) => Err((true, "invalid param 'repo': expected non-empty string".to_string())),
    }
}

/// Unified repo resolution for MCP tools (`explicit repo > session repo > abs-path repo > default_idx repo > error`).
fn resolve_mcp_repo_for_tool(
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
                return Ok(repo_idx_pair(inferred));
            }
        }
    }
    let default_root = infer_repo_root(default_idx).unwrap_or_else(|| PathBuf::from("."));
    let canon_default = fs::canonicalize(&default_root).unwrap_or(default_root.clone());
    if is_parent_multi_repo_workspace(&canon_default) {
        return Err(format!(
            "missing repository context: pass explicit 'repo' parameter (workspace '{}' is not a repository)",
            canon_default.display()
        ));
    }
    Ok((default_idx.to_path_buf(), canon_default))
}

fn normalize_output_header_path(out: String, abs_path: &Path, rel: &str) -> String {
    let abs_s = abs_path.to_string_lossy();
    if let Some(rest) = out.strip_prefix(abs_s.as_ref()) {
        return format!("{rel}{rest}");
    }
    out
}

fn mcp_tools_list_json() -> &'static str {
    concat!(
        r#"{"tools":["#,
        r#"{"name":"zincos_brief","description":"ONE-SHOT agent briefing: combines loc + lean slice of top symbol + compact signatures within a hard token budget. Prefer this over separate loc -> sig -> read calls.","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (auto-indexes if .git exists)."},"n":{"type":"integer","default":3},"budget":{"type":"integer","default":1500},"concise":{"type":"boolean","default":false},"exact":{"type":"boolean","default":false},"delta":{"type":"boolean","default":false},"plan":{"type":"boolean","default":false},"prefetch":{"type":"boolean","default":false},"sid":{"type":"integer"},"envelope":{"type":"boolean","default":false},"ack_seq":{"type":"integer"},"mode":{"type":"string","enum":["full","delta"]},"scope":{"type":"string"}},"required":["query"]}},"#,
        r#"{"name":"zincos_loc","description":"Locate relevant files, ranked symbols, and line numbers for a task or bug report (BM25F + PPR + co-change, RAM-resident, auto-indexes if .git exists).","inputSchema":{"type":"object","properties":{"query":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"n":{"type":"integer","default":10},"coarse":{"type":"boolean","default":false},"exact":{"type":"boolean","default":false},"delta":{"type":"boolean","default":false},"plan":{"type":"boolean","default":false},"prefetch":{"type":"boolean","default":false},"sid":{"type":"integer"},"envelope":{"type":"boolean","default":false},"ack_seq":{"type":"integer"},"mode":{"type":"string","enum":["full","delta"]},"scope":{"type":"string"}},"required":["query"]}},"#,
        r#"{"name":"zincos_ctx","description":"Build U-shape token-budgeted context pack with dependencies and symbol signatures.","inputSchema":{"type":"object","properties":{"task":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"budget":{"type":"integer","default":2000},"delta":{"type":"boolean","default":false},"plan":{"type":"boolean","default":false},"sid":{"type":"integer"},"envelope":{"type":"boolean","default":false},"ack_seq":{"type":"integer"},"mode":{"type":"string","enum":["full","delta"]},"scope":{"type":"string"}},"required":["task"]}},"#,
        r#"{"name":"zincos_sig","description":"Extract signatures and types of a file without function bodies.","inputSchema":{"type":"object","properties":{"path":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (explicit repo overrides session/default)."},"compact":{"type":"boolean","default":true},"sid":{"type":"integer"}},"required":["path"]}},"#,
        r#"{"name":"zincos_extract","description":"Extract one or multiple symbols, base36 ids, or line ranges (file:sym, file:a-b, id) in a single call with optional lean pruning, variable slice, or goal hint.","inputSchema":{"type":"object","properties":{"spec":{"type":"string","description":"Single target spec: file:sym, file:a-b, file:line, or base36 id from zincos_loc."},"specs":{"type":"array","items":{"type":"string"},"description":"Batch of target specs to extract in one call."},"lean":{"type":"boolean","default":true},"slice":{"type":"string","description":"Optional variable name for slicing."},"hint":{"type":"string","description":"Optional goal hint for line pruning."},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"delta":{"type":"boolean","default":false},"sid":{"type":"integer"},"envelope":{"type":"boolean","default":false},"ack_seq":{"type":"integer"},"mode":{"type":"string","enum":["full","delta"]},"scope":{"type":"string"}}}},"#,
        r#"{"name":"zincos_anchor","description":"Return minimal unique edit anchor for file:line or file:symbol.","inputSchema":{"type":"object","properties":{"target":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (explicit repo overrides session/default)."},"sid":{"type":"integer"}},"required":["target"]}},"#,
        r#"{"name":"zincos_impact","description":"Show change impact, callers, co-changed files, and untested targets for current git diff.","inputSchema":{"type":"object","properties":{"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"topo":{"type":"boolean","default":false}}}},"#,
        r#"{"name":"zincos_grep","description":"Fast literal/regex search (case-insensitive by default, a|b alternation, multi-path, globs, context, runtime AVX2).","inputSchema":{"type":"object","properties":{"pattern":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (explicit repo overrides session/default)."},"path":{"type":"string","default":"."},"paths":{"type":"array","items":{"type":"string"},"description":"Optional list of directories/files to search (overrides path)."},"files_only":{"type":"boolean","default":false,"description":"Emit matching file paths only (-l; mutually exclusive with count)."},"count":{"type":"boolean","default":false,"description":"Emit hit counts per file (-c; mutually exclusive with files_only)."},"code_only":{"type":"boolean","default":false},"hidden":{"type":"boolean","default":false,"description":"Include hidden files/dirs while still excluding .git, .gitignore, and secrets."},"all":{"type":"boolean","default":false,"description":"Disable 6-hit per-file cap (auto-on for single-file path)."},"rank":{"type":"boolean","default":false},"per_file":{"type":"integer","default":0},"regex":{"type":"boolean","default":false,"description":"Opt-in bounded Thompson-NFA regex (., [], *, +, ?, ^, $, |, (...), (?:...), \\d/\\w/\\s)."},"glob":{"type":"string","description":"Include glob (or !<pat> to exclude)."},"globs":{"type":"array","items":{"type":"string"},"description":"Repeatable include/exclude globs (prefix ! to exclude)."},"context":{"type":"integer","default":0,"minimum":0,"maximum":5,"description":"Context lines around each hit (max 5)."},"whole_word":{"type":"boolean","default":false},"case_sensitive":{"type":"boolean","default":false},"no_trunc":{"type":"boolean","default":false,"description":"Do not truncate matching lines at 120 chars."},"sid":{"type":"integer"}},"required":["pattern"]}},"#,
        r#"{"name":"zincos_find","description":"Fast file path search (supports a|b alternation).","inputSchema":{"type":"object","properties":{"pattern":{"type":"string"},"repo":{"type":"string","description":"Optional repo root path (explicit repo overrides session/default)."},"path":{"type":"string","default":"."},"paths":{"type":"array","items":{"type":"string"},"description":"Optional list of directories/files to search (overrides path)."},"hidden":{"type":"boolean","default":false,"description":"Include hidden files/dirs while still excluding .git, .gitignore, and secrets."},"sid":{"type":"integer"}},"required":["pattern"]}},"#,
        r#"{"name":"zincos_memory","description":"Isolated per-repo episodic task memory (add, recall, clear) persisted to task_mem.tsv.","inputSchema":{"type":"object","properties":{"action":{"type":"string","enum":["add","recall","clear"]},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."},"goal":{"type":"string"},"query":{"type":"string"},"summary":{"type":"string"},"paths":{"type":"array","items":{"type":"string"}},"limit":{"type":"integer","default":5}},"required":["action"]}},"#,
        r#"{"name":"zincos_counterfactual","description":"Simulate reverse-dependency blast radius (callers, tests, co-change peers, blind spots) for a file or symbol.","inputSchema":{"type":"object","properties":{"target":{"type":"string","description":"File path or symbol name to simulate."},"depth":{"type":"integer","default":2,"minimum":1,"maximum":4},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."}},"required":["target"]}},"#,
        r#"{"name":"zincos_temporal","description":"Build temporal structural profile (co-change peers, commit message tokens, recent git commits) for a repository file.","inputSchema":{"type":"object","properties":{"path":{"type":"string","description":"Repository-relative file path."},"limit":{"type":"integer","default":10,"minimum":1,"maximum":20},"repo":{"type":"string","description":"Optional repo root path (defaults to server cwd)."}},"required":["path"]}},"#,
        r#"{"name":"zincos_session","description":"Open, close, inspect, reset, save, load, or view aggregate metrics for runtime session state (generation, context ledger, compositional cache, low-conf streak).","inputSchema":{"type":"object","properties":{"action":{"type":"string","enum":["status","reset","save","load","open","close","metrics"],"default":"status","description":"Session operation: status (default), reset, save, load, open, close, or metrics."},"repo":{"type":"string","description":"Optional repo root path (on open/status: binds or reports repo; on reset: invalidates only that repo's ledger and comp_cache)."},"session_id":{"type":"string","description":"Optional session ID for save/load (default: \"default\")."},"sid":{"type":"integer"},"ttl_secs":{"type":"integer"}}}}"#,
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

fn opt_str<'a>(args: &'a crate::json::Value, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(crate::json::Value::Null) => Ok(None),
        Some(crate::json::Value::Str(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(format!("invalid param '{key}': expected string")),
    }
}

fn opt_exact(args: &crate::json::Value, q: &str) -> Result<bool, String> {
    match args.get("exact") {
        None | Some(crate::json::Value::Null) => Ok(
            crate::planner::plan_retrieval(q, 0, false).strategy
                == crate::planner::QueryStrategy::ExactSymbol,
        ),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| "invalid param 'exact': expected boolean".to_string()),
    }
}

fn opt_u64_opt(args: &crate::json::Value, key: &str) -> Result<Option<u64>, String> {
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

fn opt_sid(args: &crate::json::Value) -> Result<Option<SessionId>, String> {
    opt_u64_opt(args, "sid").map(|opt| opt.map(SessionId))
}

fn resolve_tool_session<'a>(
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

fn sanitize_session_id(raw: Option<&str>) -> String {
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

fn session_tsv_path(target_idx: &Path, session_id: &str) -> PathBuf {
    let base = match target_idx.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    base.join("sessions").join(format!("{session_id}.tsv"))
}

fn collect_output_paths(tool: &str, out: &str) -> Vec<String> {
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
                } else if let Some(inner) =
                    line.strip_prefix("SLICE (").and_then(|s| s.strip_suffix("):"))
                {
                    in_loc = false;
                    let file_s = inner.rsplit_once(':').map(|(f, _)| f).unwrap_or(inner);
                    push_unique(file_s);
                } else if let Some(file_s) =
                    line.strip_prefix("SIG (").and_then(|s| s.strip_suffix("):"))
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

fn collect_output_mtimes(tool: &str, out: &str, repo_root: &Path) -> Vec<(String, Option<u128>)> {
    collect_output_paths(tool, out)
        .into_iter()
        .map(|p| {
            let mtime = file_mtime_ns(&resolve_repo_path(repo_root, &p));
            (p, mtime)
        })
        .collect()
}

struct RamPool {
    slots: Vec<RamIndex>,
    max_slots: usize,
}

impl Default for RamPool {
    fn default() -> Self {
        Self {
            slots: Vec::new(),
            max_slots: 4,
        }
    }
}

impl RamPool {
    fn active(&mut self, idx_path: &Path) -> Option<&mut RamIndex> {
        self.slots.iter_mut().find(|r| r.idx_path == idx_path)
    }

    fn get_or_load(&mut self, idx_path: &Path, initial_gen: u64) -> Result<&mut RamIndex, String> {
        if let Some(pos) = self.slots.iter().position(|r| r.idx_path == idx_path) {
            if pos + 1 < self.slots.len() {
                let item = self.slots.remove(pos);
                self.slots.push(item);
            }
            return Ok(self.slots.last_mut().unwrap());
        }
        let fresh = RamIndex::load_with_generation(idx_path, initial_gen)?;
        if self.max_slots > 0 && self.slots.len() >= self.max_slots {
            self.slots.remove(0);
        }
        self.slots.push(fresh);
        Ok(self.slots.last_mut().unwrap())
    }
}

trait RamStore {
    fn active(&mut self, idx_path: &Path) -> Option<&mut RamIndex>;
    fn get_or_load(&mut self, idx_path: &Path, initial_gen: u64) -> Result<&mut RamIndex, String>;
    fn replace_slot(&mut self, idx_path: &Path, fresh: RamIndex);
    fn drop_slot(&mut self, idx_path: &Path);
    fn slot_count(&self) -> usize;
}

impl RamStore for Option<RamIndex> {
    fn active(&mut self, idx_path: &Path) -> Option<&mut RamIndex> {
        self.as_mut().filter(|r| r.idx_path == idx_path)
    }

    fn get_or_load(&mut self, idx_path: &Path, initial_gen: u64) -> Result<&mut RamIndex, String> {
        if self.as_ref().is_some_and(|r| r.idx_path == idx_path) {
            return Ok(self.as_mut().unwrap());
        }
        let fresh = RamIndex::load_with_generation(idx_path, initial_gen)?;
        *self = Some(fresh);
        Ok(self.as_mut().unwrap())
    }

    fn replace_slot(&mut self, _idx_path: &Path, fresh: RamIndex) {
        *self = Some(fresh);
    }

    fn drop_slot(&mut self, idx_path: &Path) {
        if self.as_ref().is_some_and(|r| r.idx_path == idx_path) {
            *self = None;
        }
    }

    fn slot_count(&self) -> usize {
        usize::from(self.is_some())
    }
}

impl RamStore for RamPool {
    fn active(&mut self, idx_path: &Path) -> Option<&mut RamIndex> {
        RamPool::active(self, idx_path)
    }

    fn get_or_load(&mut self, idx_path: &Path, initial_gen: u64) -> Result<&mut RamIndex, String> {
        RamPool::get_or_load(self, idx_path, initial_gen)
    }

    fn replace_slot(&mut self, idx_path: &Path, fresh: RamIndex) {
        if let Some(pos) = self.slots.iter().position(|r| r.idx_path == idx_path) {
            self.slots.remove(pos);
        } else if self.max_slots > 0 && self.slots.len() >= self.max_slots {
            self.slots.remove(0);
        }
        self.slots.push(fresh);
    }

    fn drop_slot(&mut self, idx_path: &Path) {
        self.slots.retain(|r| r.idx_path != idx_path);
    }

    fn slot_count(&self) -> usize {
        self.slots.len()
    }
}

fn ensure_ram_loaded<S: RamStore>(
    ram: &mut S,
    session: &mut SessionState,
    target_idx: &Path,
    repo_key: &str,
) -> Result<bool, String> {
    let existed = ram.active(target_idx).is_some();
    if !existed && !target_idx.exists() {
        return Ok(false);
    }
    let initial_gen = session.repo_generation(repo_key).max(1);
    match ram.get_or_load(target_idx, initial_gen) {
        Ok(r) => {
            if existed {
                if let Err(e) = r.check_reload() {
                    ram.drop_slot(target_idx);
                    session.set_index_failed(format!("reload: {e}"));
                    session.mark_resync_required(repo_key);
                    return Err(format!("Index reload failed: {e}"));
                }
            }
            sync_session_from_ram(session, r);
            Ok(true)
        }
        Err(e) => {
            session.mark_resync_required(repo_key);
            Err(e)
        }
    }
}

fn ram_loc_with_rebuild_opts<S: RamStore>(
    ram: &mut S,
    session: &mut SessionState,
    target_idx: &Path,
    repo_key: &str,
    q: &str,
    n: usize,
    (coarse, conf, exact): (bool, bool, bool),
) -> Result<String, String> {
    let Some(r) = ram.active(target_idx) else {
        return Err("RamIndex not loaded".to_string());
    };
    let loc_opts = LocOpts { conf, exact, ..Default::default() };
    let first = r.loc_with_opts(q, n, coarse, &loc_opts);
    let cur_gen = r.generation;
    let loc_res = match first {
        Ok(ref out) if out.trim() == "0hit" || out.contains("-- low conf") => {
            let old_idx = fs::read(target_idx).unwrap_or_default();
            let old_inv = fs::read(format!("{}.inv", target_idx.display())).unwrap_or_default();
            let next_gen = cur_gen.max(session.repo_generation(repo_key)) + 1;
            if rebuild_mcp_idx(target_idx).is_ok() {
                let new_idx = fs::read(target_idx).unwrap_or_default();
                let new_inv = fs::read(format!("{}.inv", target_idx.display())).unwrap_or_default();
                if new_idx != old_idx || new_inv != old_inv {
                    match RamIndex::load_with_generation(target_idx, next_gen) {
                        Ok(fresh) => {
                            ram.replace_slot(target_idx, fresh);
                            ram.active(target_idx).unwrap().loc_with_opts(q, n, coarse, &loc_opts)
                        }
                        Err(_) => {
                            session.mark_resync_required(repo_key);
                            first
                        }
                    }
                } else {
                    if let Some(r_mut) = ram.active(target_idx) {
                        r_mut.mtime = r_mut.current_mtime();
                    }
                    first
                }
            } else {
                first
            }
        }
        Err(e) => {
            ram.drop_slot(target_idx);
            session.set_index_failed(format!("reload: {e}"));
            session.mark_resync_required(repo_key);
            return Err(e);
        }
        other => other,
    };
    if loc_res.is_err() {
        session.mark_resync_required(repo_key);
    } else if let Some(active_ram) = ram.active(target_idx) {
        sync_session_from_ram(session, active_ram);
    }
    loc_res
}

#[allow(clippy::too_many_arguments)]
fn apply_prefetch<S: RamStore>(
    ram: &mut S,
    session: &mut SessionState,
    target_idx: &Path,
    repo_root: &Path,
    repo_key: &str,
    tool: &str,
    raw_out: &str,
    out: &mut String,
) -> Option<String> {
    let seeds = collect_output_paths(tool, raw_out);
    let cands = if !seeds.is_empty() {
        let seed_refs: Vec<&str> = seeds.iter().map(String::as_str).collect();
        if ensure_ram_loaded(ram, session, target_idx, repo_key).unwrap_or(false) {
            if let Some(r) = ram.active(target_idx) {
                if let Some(fg) = r.fast_loc() {
                    let hist = r.hist_str();
                    crate::predict::prefetch_candidates(
                        fg,
                        hist,
                        &seed_refs,
                        &|p| session.ledger.has_path(repo_key, p),
                        3,
                    )
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let current_gen = session.repo_generation(repo_key);
    for cand in cands.iter().take(2) {
        if session
            .comp_cache
            .get_if_fresh(repo_key, "sig", &cand.path, current_gen, repo_root)
            .is_none()
        {
            let abs = resolve_repo_path(repo_root, &cand.path);
            if let Ok(sig) = tools::cmd_sig_opts(&abs, true) {
                let mtime = file_mtime_ns(&abs);
                session.comp_cache.insert(
                    repo_key,
                    "sig",
                    cand.path.clone(),
                    sig,
                    current_gen,
                    vec![(cand.path.clone(), mtime)],
                );
            }
        }
    }

    let top_path = cands.first().map(|c| c.path.clone());
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if cands.is_empty() {
        out.push_str("[prefetch: none]\n");
    } else {
        let items: Vec<String> = cands
            .iter()
            .map(|c| format!("{} ({:.2}, {})", c.path, c.score, c.reason))
            .collect();
        out.push_str(&format!("[prefetch: {}]\n", items.join(", ")));
    }
    top_path
}

fn append_plan_diagnostics(
    session: &mut SessionState,
    out: &mut String,
    raw_out: &str,
    query: &str,
    top_prefetch: Option<&str>,
) {
    let ledger_entries = session.ledger.summary().entries;
    let plan_info = crate::predict::adapt_plan(
        query,
        ledger_entries,
        session.low_conf_streak,
        top_prefetch,
    );
    let zconf_line = raw_out.lines().find(|l| l.trim_start().starts_with("zconf="));
    let report = assess_uncertainty(raw_out, zconf_line);
    let is_low = matches!(
        report.level,
        ConfidenceLevel::Low | ConfidenceLevel::Empty
    );
    session.record_confidence(is_low);
    let _diag_fields = (
        plan_info.normalized_key.len(),
        plan_info.reason.len(),
        report.gaps.len(),
    );
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!(
        "[plan={:?} next={} delta={}]\n{}\n",
        plan_info.strategy,
        plan_info.recommended_tool,
        plan_info.use_delta,
        report.format_line()
    ));
}

#[derive(Default)]
struct DeltaStats {
    new: usize,
    cached: usize,
    stale: usize,
    saved: usize,
}

impl DeltaStats {
    fn record(&mut self, status: DeltaStatus, bytes: usize) -> bool {
        match status {
            DeltaStatus::New => {
                self.new += 1;
                true
            }
            DeltaStatus::StaleIndexGen | DeltaStatus::StaleFileMtime => {
                self.stale += 1;
                true
            }
            DeltaStatus::Cached => {
                self.cached += 1;
                self.saved = self.saved.saturating_add(bytes);
                false
            }
        }
    }

    fn footer(&self, gen: u64) -> String {
        format!(
            "[delta: {} new, {} cached, {} stale | gen={gen} | saved={}B]",
            self.new, self.cached, self.stale, self.saved
        )
    }
}

fn repo_key_str(repo_root: &Path) -> String {
    if repo_root.as_os_str().is_empty() {
        ".".to_string()
    } else {
        repo_root.to_string_lossy().into_owned()
    }
}

fn resolve_repo_path(repo_root: &Path, path: &str) -> PathBuf {
    let p = Path::new(path);
    if p.is_absolute() || (p.is_file() && repo_root.as_os_str().is_empty()) {
        p.to_path_buf()
    } else {
        let joined = repo_root.join(p);
        if joined.exists() || !p.exists() {
            joined
        } else {
            p.to_path_buf()
        }
    }
}

fn sync_session_from_ram(session: &mut SessionState, ram: &RamIndex) {
    let repo_root = infer_repo_root(&ram.idx_path).unwrap_or_else(|| PathBuf::from("."));
    let repo_key = repo_key_str(&repo_root);
    let next_gen = session.repo_generation(&repo_key).max(ram.generation);
    session.invalidate_if_identity_changed(&repo_key, next_gen, ram.fingerprint);
    session.set_repo_identity(&repo_key, next_gen, ram.fingerprint);
    session.generation = next_gen;
    session.set_index_ready(&ram.idx_path);
}

fn snapshot_idx_bytes(idx_path: &Path) -> Option<(Vec<u8>, Vec<u8>)> {
    let idx_b = fs::read(idx_path).ok()?;
    let inv_b = fs::read(format!("{}.inv", idx_path.display())).unwrap_or_default();
    Some((idx_b, inv_b))
}

fn sync_session_after_cmd<S: RamStore>(
    ram: &mut S,
    session: &mut SessionState,
    idx_path: &Path,
    mtime_before: Option<u128>,
    bytes_before: Option<(Vec<u8>, Vec<u8>)>,
) -> Result<(), String> {
    if let Some(r) = ram.active(idx_path) {
        if let (Some(prev), Some(curr)) = (&bytes_before, snapshot_idx_bytes(idx_path)) {
            if *prev == curr {
                r.mtime = r.current_mtime();
                sync_session_from_ram(session, r);
                return Ok(());
            }
        }
        if let Err(e) = r.check_reload() {
            let repo_root = infer_repo_root(idx_path).unwrap_or_else(|| PathBuf::from("."));
            let repo_key = repo_key_str(&repo_root);
            ram.drop_slot(idx_path);
            session.set_index_failed(format!("reload: {e}"));
            session.mark_resync_required(&repo_key);
            return Err(format!("Index reload failed: {e}"));
        }
        sync_session_from_ram(session, r);
        return Ok(());
    }
    if !idx_path.exists() {
        return Ok(());
    }
    let mtime_after = file_mtime_ns(idx_path);
    let same_ready = matches!(
        &session.index_state,
        IndexState::Ready { idx_path: prev, .. } if prev == idx_path
    );
    let content_changed = match (&bytes_before, snapshot_idx_bytes(idx_path)) {
        (Some(prev), Some(curr)) => *prev != curr,
        _ => mtime_after != mtime_before,
    };
    let repo_root = infer_repo_root(idx_path).unwrap_or_else(|| PathBuf::from("."));
    let repo_key = repo_key_str(&repo_root);
    let cur_gen = session.repo_generation(&repo_key);
    if !same_ready || content_changed || cur_gen == 0 {
        let next_gen = cur_gen + 1;
        session.set_repo_generation(&repo_key, next_gen);
        session.generation = next_gen;
    } else {
        session.generation = cur_gen;
    }
    session.set_index_ready(idx_path);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn stage_delta_entry(
    session: &SessionState,
    stats: &mut DeltaStats,
    repo_root: &Path,
    path: &str,
    symbol: Option<&str>,
    line_range: Option<(usize, usize)>,
    bytes: usize,
    fallback_content: &[u8],
) -> (bool, PendingEvidence) {
    let abs = resolve_repo_path(repo_root, path);
    let mtime = file_mtime_ns(&abs);
    let content_rev =
        file_content_revision(&abs).unwrap_or_else(|| fnv1a64_bytes(&[fallback_content]));
    let repo_key = repo_key_str(repo_root);
    let gen = session.repo_generation(&repo_key);
    let (status, item) = session.ledger.inspect_delta(
        &repo_key,
        path,
        symbol,
        line_range,
        mtime,
        content_rev,
        gen,
        bytes,
    );
    (stats.record(status, bytes), item)
}

fn filter_loc_lines<'a>(
    session: &SessionState,
    stats: &mut DeltaStats,
    pending: &mut Vec<PendingEvidence>,
    repo_root: &Path,
    symbol_tag: Option<&str>,
    lines: impl Iterator<Item = &'a str>,
    kept: &mut Vec<&'a str>,
) {
    let mut low_conf_lines: Vec<&'a str> = Vec::new();
    let mut file_kept = 0usize;
    let cached_before = stats.cached;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == "0hit" || trimmed.starts_with("zconf=") {
            kept.push(line);
            continue;
        }
        if trimmed.starts_with("-- ") {
            low_conf_lines.push(line);
            continue;
        }
        let path = trimmed
            .split_once(" -> ")
            .map(|(p, _)| p.trim())
            .unwrap_or(trimmed);
        let bytes = line.len() + 1;
        let (emit, item) = stage_delta_entry(
            session,
            stats,
            repo_root,
            path,
            symbol_tag,
            None,
            bytes,
            line.as_bytes(),
        );
        pending.push(item);
        if emit {
            kept.push(line);
            file_kept += 1;
        }
    }
    if file_kept > 0 || stats.cached == cached_before {
        kept.extend(low_conf_lines);
    }
}

fn apply_delta_loc(
    session: &mut SessionState,
    repo_root: &Path,
    query: &str,
    out: &str,
) -> String {
    let mut stats = DeltaStats::default();
    let mut pending = Vec::new();
    let mut kept = Vec::new();
    let loc_scope = format!("loc:{}", normalized_cache_key(query));
    filter_loc_lines(
        session,
        &mut stats,
        &mut pending,
        repo_root,
        Some(&loc_scope),
        out.lines(),
        &mut kept,
    );
    let mut res = if kept.is_empty() {
        String::new()
    } else {
        format!("{}\n", kept.join("\n"))
    };
    res.push_str(&stats.footer(session.generation));
    res.push('\n');
    session.ledger.commit_delivered(pending);
    res
}

fn apply_delta_ctx(
    session: &mut SessionState,
    repo_root: &Path,
    _repo_key: &str,
    out: &str,
) -> String {
    let mut stats = DeltaStats::default();
    let mut pending = Vec::new();
    let mut res = String::new();
    let lines: Vec<&str> = out.lines().collect();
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
            let bytes = block.len() + 1;
            let (emit, item) = stage_delta_entry(
                session,
                &mut stats,
                repo_root,
                path,
                Some("__ctx__"),
                None,
                bytes,
                block.as_bytes(),
            );
            pending.push(item);
            if emit {
                res.push_str(&block);
                res.push('\n');
            }
        } else {
            res.push_str(line);
            res.push('\n');
            i += 1;
        }
    }
    res.push_str(&stats.footer(session.generation));
    res.push('\n');
    session.ledger.commit_delivered(pending);
    res
}

fn apply_delta_brief(
    session: &mut SessionState,
    repo_root: &Path,
    _repo_key: &str,
    out: &str,
) -> String {
    let mut stats = DeltaStats::default();
    let mut pending = Vec::new();
    let mut res = String::new();
    let lines: Vec<&str> = out.lines().collect();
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
            let mut kept = Vec::new();
            filter_loc_lines(
                session,
                &mut stats,
                &mut pending,
                repo_root,
                Some("__brief_loc__"),
                lines[start..i].iter().copied(),
                &mut kept,
            );
            if !kept.is_empty() {
                res.push_str("LOC:\n");
                res.push_str(&kept.join("\n"));
                res.push('\n');
            }
        } else if let Some(inner) = line.strip_prefix("SLICE (").and_then(|s| s.strip_suffix("):")) {
            let (file_s, range) = match inner.rsplit_once(':') {
                Some((f, ln_s)) => (f.trim(), ln_s.trim().parse::<usize>().ok().map(|ln| (ln, ln))),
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
            let bytes = section.len() + 1;
            let (emit, item) = stage_delta_entry(
                session,
                &mut stats,
                repo_root,
                file_s,
                Some("__brief_slice__"),
                range,
                bytes,
                section.as_bytes(),
            );
            pending.push(item);
            if emit {
                if !res.is_empty() {
                    res.push('\n');
                }
                res.push_str(&section);
                res.push('\n');
            }
        } else if let Some(file_s) = line.strip_prefix("SIG (").and_then(|s| s.strip_suffix("):")) {
            let start = i;
            i = lines.len();
            let mut end = i;
            while end > start + 1 && lines[end - 1].is_empty() {
                end -= 1;
            }
            let section = lines[start..end].join("\n");
            let bytes = section.len() + 1;
            let (emit, item) = stage_delta_entry(
                session,
                &mut stats,
                repo_root,
                file_s.trim(),
                Some("__brief_sig__"),
                None,
                bytes,
                section.as_bytes(),
            );
            pending.push(item);
            if emit {
                if !res.is_empty() {
                    res.push('\n');
                }
                res.push_str(&section);
                res.push('\n');
            }
        } else {
            res.push_str(line);
            res.push('\n');
            i += 1;
        }
    }
    res.push_str(&stats.footer(session.generation));
    res.push('\n');
    session.ledger.commit_delivered(pending);
    res
}

struct ParsedExtractSelector {
    file: String,
    sym: Option<String>,
    range: Option<(usize, usize)>,
    est_bytes: usize,
}

fn parse_extract_selector(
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
            (b.saturating_sub(a).saturating_add(1)).saturating_mul(48).max(64),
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

struct ExtractChunk {
    path: String,
    symbol: Option<String>,
    line_range: Option<(usize, usize)>,
    payload: String,
}

struct EnvelopeArgs<'a> {
    envelope: bool,
    ack_seq: Option<u64>,
    mode: Option<&'a str>,
    scope: Option<&'a str>,
}

fn parse_envelope_args(args: &crate::json::Value) -> Result<EnvelopeArgs<'_>, String> {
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

fn make_scoped_input(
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

fn build_scoped_inputs_and_envelope(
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
                } else if let Some(inner) =
                    line.strip_prefix("SLICE (").and_then(|s| s.strip_suffix("):"))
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
                } else if let Some(file_s) =
                    line.strip_prefix("SIG (").and_then(|s| s.strip_suffix("):"))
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

#[cfg(test)]
fn mcp_handle_line(
    ram: &mut Option<RamIndex>,
    session: &mut SessionState,
    idx_path: &Path,
    line: &str,
) -> Option<String> {
    mcp_handle_line_store(ram, None, session, idx_path, line)
}

#[cfg(test)]
fn mcp_handle_line_pooled(
    pool: &mut RamPool,
    session: &mut SessionState,
    idx_path: &Path,
    line: &str,
) -> Option<String> {
    mcp_handle_line_store(pool, None, session, idx_path, line)
}

fn mcp_handle_line_managed(
    pool: &mut RamPool,
    mgr: &mut SessionManager,
    default_session: &mut SessionState,
    idx_path: &Path,
    line: &str,
) -> Option<String> {
    mcp_handle_line_store(pool, Some(mgr), default_session, idx_path, line)
}

fn mcp_handle_line_store<S: RamStore>(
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
        return Some(mcp_error("null", -32600, "Invalid Request: expected JSON object"));
    }
    let v = val.get("id")?; // JSON-RPC notification -> no response
    let Some(id) = v.to_json_id() else {
        return Some(mcp_error("null", -32600, "Invalid Request: bad id type"));
    };
    let Some(method) = val.get("method").and_then(crate::json::Value::as_str) else {
        return Some(mcp_error(&id, -32600, "Invalid Request: missing method string"));
    };

    match method {
        "initialize" => Some(format!(
            r#"{{"jsonrpc":"2.0","id":{id},"result":{{"protocolVersion":"2024-11-05","capabilities":{{"tools":{{}},"experimental":{{"statefulContext":{{"protocolVersion":1,"sessionTool":"zincos_session","envelopeParams":["sid","envelope","ack_seq","mode","scope"]}}}}}},"serverInfo":{{"name":"zincos","version":"{}"}}}}}}"#,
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
            let repo_key = repo_key_str(&repo_root);
            if tool == "zincos_session" {
                let action = match opt_str(args, "action") {
                    Ok(None) => "status",
                    Ok(Some(s)) => s,
                    Err(e) => return Some(mcp_error(&id, -32602, &e)),
                };
                let explicit_repo = match opt_str(args, "repo") {
                    Ok(Some("")) => {
                        return Some(mcp_error(
                            &id,
                            -32602,
                            "invalid param 'repo': expected non-empty string",
                        ));
                    }
                    Ok(s) => s,
                    Err(e) => return Some(mcp_error(&id, -32602, &e)),
                };
                let sid_raw = match opt_str(args, "session_id") {
                    Ok(s) => s,
                    Err(e) => return Some(mcp_error(&id, -32602, &e)),
                };
                let res: Result<String, String> = match action {
                    "open" => {
                        let ttl_opt = match args.get("ttl_secs") {
                            None | Some(crate::json::Value::Null) => None,
                            Some(_) => {
                                let v = match opt_usize(args, "ttl_secs", 0) {
                                    Ok(v) if v > 0 => v as u64,
                                    Ok(_) => {
                                        return Some(mcp_error(
                                            &id,
                                            -32602,
                                            "invalid param 'ttl_secs': expected positive integer",
                                        ));
                                    }
                                    Err(e) => return Some(mcp_error(&id, -32602, &e)),
                                };
                                Some(v)
                            }
                        };
                        match mgr {
                            Some(m) => {
                                let bound_repo = match explicit_repo {
                                    Some(r) => match fs::canonicalize(r) {
                                        Ok(c) if c.is_dir() => Some(c),
                                        _ => {
                                            return Some(mcp_tool_result(
                                                &id,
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
                                return Some(mcp_error(&id, -32602, "missing required param 'sid'"));
                            }
                            Some(_) => match opt_sid(args) {
                                Ok(Some(s)) if s.0 > 0 => s,
                                _ => {
                                    return Some(mcp_error(
                                        &id,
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
                            Err(e) => return Some(mcp_error(&id, -32602, &e)),
                        };
                        let session = match resolve_tool_session(mgr, default_session, sid) {
                            Ok((s, _)) => s,
                            Err(e) => return Some(mcp_tool_result(&id, &e, true)),
                        };
                        match action {
                            "status" => {
                                let active_gen = if explicit_repo.is_some() {
                                    session.repo_generation(&repo_key)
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
                                    session.ledger.invalidate_repo(&repo_key);
                                    session.comp_cache.invalidate_repo(&repo_key);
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
                                let tsv_path = session_tsv_path(&target_idx, &save_id);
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
                                let tsv_path = session_tsv_path(&target_idx, &load_id);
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
                            &id,
                            -32602,
                            &format!(
                                "invalid param 'action': expected 'status', 'reset', 'save', 'load', 'open', 'close', or 'metrics', got '{other}'"
                            ),
                        ));
                    }
                };
                return Some(match res {
                    Ok(out) => mcp_tool_result(&id, &out, false),
                    Err(e) => mcp_tool_result(&id, &e, true),
                });
            }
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
                "zincos_sig" | "zincos_anchor" | "zincos_grep" | "zincos_find" => {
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
                    let concise = match opt_bool(args, "concise", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let delta = match opt_bool(args, "delta", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let plan = match opt_bool(args, "plan", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let prefetch = match opt_bool(args, "prefetch", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let exact = match opt_exact(args, q) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let mtime_before = file_mtime_ns(&target_idx);
                    if let Err(e) = ensure_mcp_idx(&target_idx) {
                        return Some(mcp_tool_result(&id, &e, true));
                    }
                    if let Some(r) = ram.active(&target_idx) {
                        if let Err(e) = r.check_reload() {
                            ram.drop_slot(&target_idx);
                            session.set_index_failed(format!("reload: {e}"));
                            session.mark_resync_required(&repo_key);
                            return Some(mcp_tool_result(
                                &id,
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
                    let current_gen = session.repo_generation(&repo_key);
                    let raw_res = if let Some(cached) = session.comp_cache.get_if_fresh(
                        &repo_key,
                        "brief",
                        &norm_key,
                        current_gen,
                        &repo_root,
                    ) {
                        Ok(cached)
                    } else {
                        let out = match ensure_ram_loaded(ram, session, &target_idx, &repo_key) {
                            Ok(true) => ram_loc_with_rebuild_opts(
                                ram,
                                session,
                                &target_idx,
                                &repo_key,
                                q,
                                n.max(1),
                                (false, false, exact),
                            )
                            .and_then(|loc_out| {
                                tools::cmd_brief_from_loc_opts(q, &loc_out, &repo_root, budget, concise)
                            }),
                            _ => {
                                let bytes_before = snapshot_idx_bytes(&target_idx);
                                let out = tools::cmd_brief(q, &target_idx, &repo_root, n, budget);
                                if let Err(e) = sync_session_after_cmd(
                                    ram,
                                    session,
                                    &target_idx,
                                    mtime_before,
                                    bytes_before,
                                ) {
                                    if out.is_ok() {
                                        return Some(mcp_tool_result(&id, &e, true));
                                    }
                                }
                                out
                            }
                        };
                        if let Ok(ref raw_out) = out {
                            if !raw_out.contains("0hit")
                                && !raw_out.contains("-- low conf (0 term match)")
                            {
                                let post_gen = session.repo_generation(&repo_key);
                                let file_mtimes =
                                    collect_output_mtimes("brief", raw_out, &repo_root);
                                session.comp_cache.insert(
                                    &repo_key,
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
                                apply_delta_brief(session, &repo_root, &repo_key, &raw_out)
                            } else {
                                raw_out.clone()
                            };
                            let top_prefetch = if prefetch && !envelope {
                                apply_prefetch(
                                    ram,
                                    session,
                                    &target_idx,
                                    &repo_root,
                                    &repo_key,
                                    "brief",
                                    &raw_out,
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
                    let delta = match opt_bool(args, "delta", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let plan = match opt_bool(args, "plan", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let prefetch = match opt_bool(args, "prefetch", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let exact = match opt_exact(args, q) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    if let Err(e) = ensure_mcp_idx(&target_idx) {
                        return Some(mcp_tool_result(&id, &e, true));
                    }
                    let existed = ram.active(&target_idx).is_some();
                    let initial_gen = session.repo_generation(&repo_key).max(1);
                    match ram.get_or_load(&target_idx, initial_gen) {
                        Ok(r) => {
                            if existed {
                                if let Err(e) = r.check_reload() {
                                    ram.drop_slot(&target_idx);
                                    session.set_index_failed(format!("reload: {e}"));
                                    session.mark_resync_required(&repo_key);
                                    return Some(mcp_tool_result(
                                        &id,
                                        &format!("Index reload failed: {e}"),
                                        true,
                                    ));
                                }
                            }
                            sync_session_from_ram(session, r);
                        }
                        Err(e) => {
                            session.set_index_failed(format!("load: {e}"));
                            session.mark_resync_required(&repo_key);
                            return Some(mcp_tool_result(
                                &id,
                                &format!("Index not ready at {} ({e}). Run `zincos b .` first.", target_idx.display()),
                                true,
                            ));
                        }
                    }
                    let loc_res = ram_loc_with_rebuild_opts(
                        ram,
                        session,
                        &target_idx,
                        &repo_key,
                        q,
                        n,
                        (coarse, plan, exact),
                    );
                    session.ledger.record_query();
                    match loc_res {
                        Ok(raw_out) => {
                            let mut out = if delta && !envelope {
                                apply_delta_loc(session, &repo_root, q, &raw_out)
                            } else {
                                raw_out.clone()
                            };
                            let top_prefetch = if prefetch && !envelope {
                                apply_prefetch(
                                    ram,
                                    session,
                                    &target_idx,
                                    &repo_root,
                                    &repo_key,
                                    "loc",
                                    &raw_out,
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
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let budget = match opt_usize(args, "budget", 2000) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let delta = match opt_bool(args, "delta", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let plan = match opt_bool(args, "plan", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    if let Err(e) = ensure_mcp_idx(&target_idx) {
                        return Some(mcp_tool_result(&id, &e, true));
                    }
                    if let Err(e) = ensure_ram_loaded(ram, session, &target_idx, &repo_key) {
                        return Some(mcp_tool_result(&id, &e, true));
                    }
                    let norm_key = format!("{budget}:{}", normalized_cache_key(task));
                    let current_gen = session.repo_generation(&repo_key);
                    let raw_res = if let Some(cached) = session.comp_cache.get_if_fresh(
                        &repo_key,
                        "ctx",
                        &norm_key,
                        current_gen,
                        &repo_root,
                    ) {
                        Ok(cached)
                    } else {
                        let out = if let Some(res) = ram.active(&target_idx).and_then(|r| {
                            r.idx_bytes()?;
                            r.queries += 1;
                            let idx_bytes = r.idx_bytes()?;
                            Some(crate::intel::cmd_ctx_from_bytes(
                                task,
                                idx_bytes,
                                r.hist_str(),
                                budget,
                            ))
                        }) {
                            res
                        } else {
                            let mtime_before = file_mtime_ns(&target_idx);
                            let bytes_before = snapshot_idx_bytes(&target_idx);
                            let out = crate::intel::cmd_ctx(task, &target_idx, budget);
                            if let Err(e) = sync_session_after_cmd(
                                ram,
                                session,
                                &target_idx,
                                mtime_before,
                                bytes_before,
                            ) {
                                if out.is_ok() {
                                    return Some(mcp_tool_result(&id, &e, true));
                                }
                            }
                            out
                        };
                        if let Ok(ref raw_out) = out {
                            if raw_out.trim() != "0hit" {
                                let post_gen = session.repo_generation(&repo_key);
                                let file_mtimes = collect_output_mtimes("ctx", raw_out, &repo_root);
                                session.comp_cache.insert(
                                    &repo_key,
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
                            apply_delta_ctx(session, &repo_root, &repo_key, &raw_out)
                        } else {
                            raw_out.clone()
                        };
                        if plan && !envelope {
                            append_plan_diagnostics(
                                session,
                                &mut out,
                                &raw_out,
                                task,
                                None,
                            );
                        }
                        out
                    })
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
                    let explicit_repo = match parse_explicit_repo_arg(args) {
                        Ok(r) => r,
                        Err((true, e)) => return Some(mcp_error(&id, -32602, &e)),
                        Err((false, e)) => return Some(mcp_tool_result(&id, &e, true)),
                    };
                    let (_, sig_root) = match resolve_mcp_repo_for_tool(
                        idx_path,
                        session,
                        explicit_repo.as_deref(),
                        &[PathBuf::from(p)],
                    ) {
                        Ok(pair) => pair,
                        Err(e) => return Some(mcp_tool_result(&id, &e, true)),
                    };
                    let sig_repo_key = repo_key_str(&sig_root);
                    let (abs, rel) = match crate::grep::resolve_contained_target(
                        &sig_root,
                        &sig_root,
                        Path::new(p),
                    ) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_tool_result(&id, &e, true)),
                    };
                    if !abs.is_file() {
                        return Some(mcp_tool_result(&id, &format!("not found: {p}"), true));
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
                    let delta = match opt_bool(args, "delta", false) {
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
                    let mtime_before = file_mtime_ns(&target_idx);
                    if let Err(e) = sync_session_after_cmd(ram, session, &target_idx, mtime_before, None) {
                        return Some(mcp_tool_result(&id, &e, true));
                    }
                    session.ledger.record_query();

                    let mut combined = String::new();
                    let mut ok_count = 0usize;
                    let mut errors: Vec<String> = Vec::new();
                    let mut stats = DeltaStats::default();
                    let mut pending: Vec<PendingEvidence> = Vec::new();
                    let legacy_delta = delta && !envelope;
                    for spec in &targets {
                        let (resolved_spec, parsed_sel) = parse_extract_selector(spec, &repo_root);
                        let mut staged_item: Option<PendingEvidence> = None;
                        let mut chunk_path: Option<String> = None;
                        let mut chunk_sym: Option<String> = None;
                        let mut chunk_range: Option<(usize, usize)> = None;
                        if let Some(ref sel) = parsed_sel {
                            let sym_key: Option<String> = match (sel.sym.as_deref(), slice_var, hint) {
                                (Some(s), None, None) => Some(s.to_string()),
                                (Some(s), sv, h) => Some(format!(
                                    "{s}|{}|{}",
                                    sv.unwrap_or(""),
                                    h.unwrap_or("")
                                )),
                                (None, Some(sv), h) => {
                                    Some(format!("|s={sv}|h={}", h.unwrap_or("")))
                                }
                                (None, None, Some(h)) => Some(format!("|h={h}")),
                                (None, None, None) => None,
                            };
                            chunk_path = Some(sel.file.clone());
                            chunk_range = sel.range;
                            if legacy_delta {
                                let (emit, item) = stage_delta_entry(
                                    session,
                                    &mut stats,
                                    &repo_root,
                                    &sel.file,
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
                        match tools::cmd_extract(&resolved_spec, &target_idx, lean, slice_var, hint) {
                            Ok(chunk) => {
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
                "zincos_anchor" => {
                    let target = match req_str(args, "target") {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let explicit_repo = match parse_explicit_repo_arg(args) {
                        Ok(r) => r,
                        Err((true, e)) => return Some(mcp_error(&id, -32602, &e)),
                        Err((false, e)) => return Some(mcp_tool_result(&id, &e, true)),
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
                        Err(e) => return Some(mcp_tool_result(&id, &e, true)),
                    };
                    let parsed = match tools::parse_target_spec(target, Some(&anch_root)) {
                        Ok(p) => p,
                        Err(e) => return Some(mcp_tool_result(&id, &e, true)),
                    };
                    let (abs, rel) = match crate::grep::resolve_contained_target(
                        &anch_root,
                        &anch_root,
                        Path::new(&parsed.path),
                    ) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_tool_result(&id, &e, true)),
                    };
                    session.ledger.record_query();
                    let escaped = tools::escape_target_spec(&abs.to_string_lossy(), &parsed.raw_selector);
                    crate::intel::cmd_anchor(&escaped)
                        .map(|s| normalize_output_header_path(s, &abs, &rel))
                }
                "zincos_impact" => {
                    let topo = match opt_bool(args, "topo", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    if let Err(e) = ensure_ram_loaded(ram, session, &target_idx, &repo_key) {
                        return Some(mcp_tool_result(&id, &e, true));
                    }
                    session.ledger.record_query();
                    if let Some(res) = ram.active(&target_idx).and_then(|r| {
                        r.idx_bytes()?;
                        r.queries += 1;
                        let idx_bytes = r.idx_bytes()?;
                        Some(tools::cmd_impact_from_bytes(
                            &target_idx,
                            idx_bytes,
                            r.hist_str(),
                            &[],
                            topo,
                        ))
                    }) {
                        res
                    } else {
                        tools::cmd_impact(&target_idx, &[], topo)
                    }
                }
                "zincos_grep" => {
                    let pat = match req_str(args, "pattern") {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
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
                                            return Some(mcp_error(
                                                &id,
                                                -32602,
                                                "invalid param 'paths': expected array of non-empty strings",
                                            ));
                                        }
                                    }
                                }
                            }
                            _ => {
                                return Some(mcp_error(
                                    &id,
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
                            Some(_) => return Some(mcp_error(&id, -32602, "invalid param 'path': expected string")),
                        };
                        roots.push(PathBuf::from(root));
                    }
                    let files_only = match opt_bool(args, "files_only", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let count_only = match opt_bool(args, "count", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    if files_only && count_only {
                        return Some(mcp_error(
                            &id,
                            -32602,
                            "mutually exclusive options: 'files_only' and 'count' cannot be combined",
                        ));
                    }
                    let explicit_repo = match parse_explicit_repo_arg(args) {
                        Ok(r) => r,
                        Err((true, e)) => return Some(mcp_error(&id, -32602, &e)),
                        Err((false, e)) => return Some(mcp_tool_result(&id, &e, true)),
                    };
                    let code_only = match opt_bool(args, "code_only", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let hidden = match opt_bool(args, "hidden", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let all_hits = match opt_bool(args, "all", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let rank = match opt_bool(args, "rank", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let per_file = match opt_usize(args, "per_file", 0) {
                        Ok(v) => v.min(100),
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let regex = match opt_bool(args, "regex", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let context = match opt_usize(args, "context", 0) {
                        Ok(v) => v.min(5),
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let word = match opt_bool(args, "whole_word", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let case_sensitive = match opt_bool(args, "case_sensitive", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let no_trunc = match opt_bool(args, "no_trunc", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let mut globs: Vec<String> = Vec::new();
                    if let Some(g) = match opt_str(args, "glob") {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    } {
                        globs.push(g.to_string());
                    }
                    if let Some(v) = args.get("globs") {
                        match v {
                            crate::json::Value::Null => {}
                            crate::json::Value::Arr(arr) => {
                                for item in arr {
                                    match item {
                                        crate::json::Value::Str(s) if !s.is_empty() => globs.push(s.clone()),
                                        _ => {
                                            return Some(mcp_error(
                                                &id,
                                                -32602,
                                                "invalid param 'globs': expected array of non-empty strings",
                                            ));
                                        }
                                    }
                                }
                            }
                            _ => {
                                return Some(mcp_error(
                                    &id,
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
                        Err(e) => return Some(mcp_tool_result(&id, &e, true)),
                    };
                    tools::cmd_grep_in_repo(&search_root, &search_root, pat, &roots, &opts)
                        .map(|g| g.out)
                }
                "zincos_find" => {
                    let pat = match req_str(args, "pattern") {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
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
                                            return Some(mcp_error(
                                                &id,
                                                -32602,
                                                "invalid param 'paths': expected array of non-empty strings",
                                            ));
                                        }
                                    }
                                }
                            }
                            _ => {
                                return Some(mcp_error(
                                    &id,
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
                            Some(_) => return Some(mcp_error(&id, -32602, "invalid param 'path': expected string")),
                        };
                        targets.push(PathBuf::from(root));
                    }
                    let hidden = match opt_bool(args, "hidden", false) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let explicit_repo = match parse_explicit_repo_arg(args) {
                        Ok(r) => r,
                        Err((true, e)) => return Some(mcp_error(&id, -32602, &e)),
                        Err((false, e)) => return Some(mcp_tool_result(&id, &e, true)),
                    };
                    session.ledger.record_query();
                    let (_, search_root) = match resolve_mcp_repo_for_tool(
                        idx_path,
                        session,
                        explicit_repo.as_deref(),
                        &targets,
                    ) {
                        Ok(pair) => pair,
                        Err(e) => return Some(mcp_tool_result(&id, &e, true)),
                    };
                    tools::cmd_find_in_repo_opts(&search_root, &search_root, pat, &targets, hidden)
                        .map(|g| g.out)
                }
                "zincos_memory" => {
                    let action = match req_str(args, "action") {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let persist_path = target_idx.parent().map(|p| p.join("task_mem.tsv"));
                    match action {
                        "add" => {
                            let goal = match req_str(args, "goal") {
                                Ok(s) => s,
                                Err(e) => return Some(mcp_error(&id, -32602, &e)),
                            };
                            let summary = match req_str(args, "summary") {
                                Ok(s) => s,
                                Err(e) => return Some(mcp_error(&id, -32602, &e)),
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
                                                    return Some(mcp_error(
                                                        &id,
                                                        -32602,
                                                        "invalid param 'paths': expected array of non-empty strings",
                                                    ));
                                                }
                                            }
                                        }
                                    }
                                    _ => {
                                        return Some(mcp_error(
                                            &id,
                                            -32602,
                                            "invalid param 'paths': expected array of strings",
                                        ));
                                    }
                                }
                            }
                            let index_gen = session.repo_generation(&repo_key);
                            session.ledger.record_query();
                            session
                                .memory
                                .add(
                                    &repo_key,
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
                                        entry.id,
                                        entry.repo,
                                        entry.index_gen,
                                        entry.goal,
                                        entry.summary,
                                        p
                                    )
                                })
                        }
                        "recall" => {
                            let query_opt = match opt_str(args, "query") {
                                Ok(v) => v,
                                Err(e) => return Some(mcp_error(&id, -32602, &e)),
                            };
                            let goal_opt = match opt_str(args, "goal") {
                                Ok(v) => v,
                                Err(e) => return Some(mcp_error(&id, -32602, &e)),
                            };
                            let limit = match opt_usize(args, "limit", 5) {
                                Ok(v) => v,
                                Err(e) => return Some(mcp_error(&id, -32602, &e)),
                            };
                            let q = query_opt
                                .filter(|s| !s.is_empty())
                                .or_else(|| goal_opt.filter(|s| !s.is_empty()))
                                .unwrap_or("");
                            session.ledger.record_query();
                            let entries = session.memory.recall(
                                &repo_key,
                                q,
                                limit,
                                persist_path.as_deref(),
                            );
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
                                .clear(&repo_key, persist_path.as_deref())
                                .map(|()| format!("MEM cleared repo={repo_key}\n"))
                        }
                        other => {
                            return Some(mcp_error(
                                &id,
                                -32602,
                                &format!(
                                    "invalid param 'action': expected 'add', 'recall', or 'clear', got '{other}'"
                                ),
                            ));
                        }
                    }
                }
                "zincos_counterfactual" => {
                    let target = match req_str(args, "target") {
                        Ok(s) => s,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let depth = match opt_usize(args, "depth", 2) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    if let Err(e) = ensure_mcp_idx(&target_idx) {
                        return Some(mcp_tool_result(&id, &e, true));
                    }
                    if let Err(e) = ensure_ram_loaded(ram, session, &target_idx, &repo_key) {
                        return Some(mcp_tool_result(&id, &e, true));
                    }
                    session.ledger.record_query();
                    if let Some(report) = ram.active(&target_idx).and_then(|r| {
                        r.fast_loc().map(|fg| {
                            crate::predict::simulate_counterfactual(
                                fg,
                                r.hist_str(),
                                target,
                                depth,
                            )
                            .format_report()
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
                                    Ok(crate::predict::simulate_counterfactual(
                                        &fg,
                                        hist.as_deref(),
                                        target,
                                        depth,
                                    )
                                    .format_report())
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
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    let limit = match opt_usize(args, "limit", 10) {
                        Ok(v) => v,
                        Err(e) => return Some(mcp_error(&id, -32602, &e)),
                    };
                    if let Err(e) = ensure_ram_loaded(ram, session, &target_idx, &repo_key) {
                        return Some(mcp_tool_result(&id, &e, true));
                    }
                    let hist_owned = ram
                        .active(&target_idx)
                        .and_then(|r| r.hist_str().map(str::to_owned))
                        .or_else(|| {
                            fs::read_to_string(format!("{}.hist", target_idx.display()))
                                .ok()
                                .filter(|s| !s.is_empty())
                        });
                    session.ledger.record_query();
                    Ok(crate::predict::temporal_profile(
                        &repo_root,
                        hist_owned.as_deref(),
                        path,
                        limit,
                    )
                    .format_profile())
                }
                other => Err(format!("unknown tool: {other}")),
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
        _ => Some(mcp_error(&id, -32601, &format!("Method not found: {method}"))),
    }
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
        if let Some(resp) = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            idx_path,
            &line,
        ) {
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
        let mut session = SessionState::new("mcp-test");
        let fake_idx = Path::new("/tmp/zincos_nonexistent_mcp_idx");
        let init = mcp_handle_line(
            &mut ram,
            &mut session,
            fake_idx,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        ).unwrap();
        assert!(init.contains("\"protocolVersion\":\"2024-11-05\"") && init.contains("\"statefulContext\"") && init.contains("\"id\":1"));
        assert!(mcp_handle_line(&mut ram, &mut session, fake_idx, r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        let list = mcp_handle_line(&mut ram, &mut session, fake_idx, r#"{"jsonrpc":"2.0","id":"abc","method":"tools/list"}"#).unwrap();
        assert!(list.contains("zincos_loc") && list.contains("zincos_sig") && list.contains("zincos_extract") && list.contains("\"delta\"") && list.contains("\"id\":\"abc\""));
        let ping = mcp_handle_line(&mut ram, &mut session, fake_idx, r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#).unwrap();
        assert!(ping.contains("\"result\":{}"));
        let unkn = mcp_handle_line(&mut ram, &mut session, fake_idx, r#"{"jsonrpc":"2.0","id":3,"method":"bogus"}"#).unwrap();
        assert!(unkn.contains("-32601"));
        // Parse error (-32700)
        let perr = mcp_handle_line(&mut ram, &mut session, fake_idx, r#"{"jsonrpc":"2.0", broken"#).unwrap();
        assert!(perr.contains("-32700"), "got: {perr}");
        // Invalid request (-32600)
        let ireq = mcp_handle_line(&mut ram, &mut session, fake_idx, r#"[1, 2, 3]"#).unwrap();
        assert!(ireq.contains("-32600"), "got: {ireq}");
        // Missing required param (-32602)
        let mparam = mcp_handle_line(
            &mut ram,
            &mut session,
            fake_idx,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_loc","arguments":{}}}"#,
        ).unwrap();
        assert!(mparam.contains("-32602"), "got: {mparam}");
        // Wrong param type (-32602)
        let btype = mcp_handle_line(
            &mut ram,
            &mut session,
            fake_idx,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"zincos_loc","arguments":{"query":"foo","n":"ten"}}}"#,
        ).unwrap();
        assert!(btype.contains("-32602"), "got: {btype}");
        // Colliding key names inside nested arguments + \uXXXX escape
        let nested = mcp_handle_line(
            &mut ram,
            &mut session,
            fake_idx,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"arguments":{"query":"{\"name\":\"fake\"} \u00e9","n":5},"name":"zincos_loc"}}"#,
        ).unwrap();
        assert!(nested.contains("\"isError\":true") && nested.contains("zincos b ."), "got: {nested}");

        // zincos_extract: missing spec (-32602) and valid file:symbol + file:a-b extraction
        let ex_missing = mcp_handle_line(
            &mut ram,
            &mut session,
            fake_idx,
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"zincos_extract","arguments":{}}}"#,
        ).unwrap();
        assert!(ex_missing.contains("-32602"), "got: {ex_missing}");
        let ex_tmp = std::env::temp_dir().join(format!("zincos_mcp_ex_{}.py", std::process::id()));
        fs::write(&ex_tmp, "def alpha():\n    return 1\n\ndef beta(x):\n    y = x + 2\n    return y\n").unwrap();
        let ex_sym = mcp_handle_line(
            &mut ram,
            &mut session,
            fake_idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"{}:beta","lean":true}}}}}}"#,
                ex_tmp.display()
            ),
        ).unwrap();
        assert!(ex_sym.contains("\"isError\":false") && ex_sym.contains("def beta") && !ex_sym.contains("def alpha"), "got: {ex_sym}");
        let ex_batch = mcp_handle_line(
            &mut ram,
            &mut session,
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
            &mut session,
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
        rebuild_mcp_idx(&stale_idx).unwrap();
        let mut live_ram = Some(RamIndex::load(&stale_idx).unwrap());
        let mut stale_session = SessionState::new("stale-test");
        fs::write(stale_tmp.join("src/new.rs"), "pub fn brand_new_mcp_symbol() -> u32 { 7 }\n").unwrap();
        let loc_fresh = mcp_handle_line(
            &mut live_ram,
            &mut stale_session,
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

    #[test]
    fn ram_index_generation_increments_on_reload_and_rebuild() {
        let tmp = std::env::temp_dir().join(format!("zincos_ram_gen_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/a.rs"), "pub fn first_token() -> u32 { 1 }\n").unwrap();
        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = RamIndex::load(&idx).unwrap();
        assert_eq!(ram.generation, 1);
        assert_eq!(ram.reloads, 1);

        // Touch bundle with new content after a short delay so mtime changes.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(tmp.join("src/b.rs"), "pub fn second_token() -> u32 { 2 }\n").unwrap();
        rebuild_mcp_idx(&idx).unwrap();
        assert!(ram.check_reload().unwrap());
        assert_eq!(ram.generation, 2);
        assert_eq!(ram.reloads, 2);

        // MCP auto-rebuild preserves monotonic generation (old_gen + 1 = 3).
        let mut opt_ram = Some(ram);
        let mut session = SessionState::new("gen-test");
        fs::write(tmp.join("src/c.rs"), "pub fn brand_new_gen_sym() -> u32 { 3 }\n").unwrap();
        let resp = mcp_handle_line(
            &mut opt_ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"brand_new_gen_sym","repo":"{}"}}}}}}"#,
                tmp.display()
            ),
        ).unwrap();
        assert!(resp.contains("\"isError\":false") && resp.contains("src/c.rs"), "got: {resp}");
        assert_eq!(opt_ram.as_ref().unwrap().generation, 3);
        assert_eq!(session.generation, 3);

        // Missing index on check_reload propagates Err instead of discarding silently.
        let _ = fs::remove_file(bundle_path_for(&idx));
        let _ = fs::remove_file(&idx);
        assert!(opt_ram.as_mut().unwrap().loc("first_token", 5, true, false).is_err());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_delta_loc_and_extract_multiturn_and_invalidation() {
        let tmp = std::env::temp_dir().join(format!("zincos_mcp_delta_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        let auth_file = tmp.join("src/auth.rs");
        fs::write(
            &auth_file,
            "pub fn verify_session_token(tok: &str) -> bool {\n    !tok.is_empty()\n}\n",
        )
        .unwrap();
        fs::write(tmp.join("src/db.rs"), "pub fn query_rows(sql: &str) -> usize { sql.len() }\n").unwrap();
        fs::write(tmp.join("src/router.rs"), "pub fn dispatch_route(path: &str) -> bool { !path.is_empty() }\n").unwrap();
        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = None;
        let mut session = SessionState::new("delta-multiturn");

        // Turn 0: delta=false preserves raw output without [delta: ...] and updates queries_count.
        let loc_raw = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}"}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(loc_raw.contains("src/auth.rs") && !loc_raw.contains("[delta:"), "got: {loc_raw}");
        assert_eq!(session.ledger.summary().queries_count, 1);

        // Turn 1: zincos_loc delta=true -> new > 0, cached = 0
        let loc_t1 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(loc_t1.contains("src/auth.rs") && loc_t1.contains("[delta: 1 new, 0 cached, 0 stale | gen=1 | saved=0B]"), "got: {loc_t1}");

        // Turn 2: zincos_loc delta=true -> new = 0, cached > 0, file line omitted
        let loc_t2 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(!loc_t2.contains("src/auth.rs") && loc_t2.contains("[delta: 0 new, 1 cached, 0 stale | gen=1 | saved="), "got: {loc_t2}");
        assert!(loc_t2.len() < loc_t1.len());

        // Turn 1: zincos_extract delta=true -> new > 0, cached = 0
        let ex_t1 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/auth.rs:verify_session_token","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(ex_t1.contains("verify_session_token") && ex_t1.contains("!tok.is_empty()") && ex_t1.contains("[delta: 1 new, 0 cached, 0 stale | gen=1 | saved=0B]"), "got: {ex_t1}");

        // Turn 2: zincos_extract delta=true -> new = 0, cached > 0, body omitted
        let ex_t2 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/auth.rs:verify_session_token","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(!ex_t2.contains("!tok.is_empty()") && ex_t2.contains("[delta: 0 new, 1 cached, 0 stale | gen=1 | saved="), "got: {ex_t2}");
        assert!(ex_t2.len() < ex_t1.len());

        // Modify file on disk -> invalidates both zincos_loc and zincos_extract (stale > 0) and delivers new content
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(
            &auth_file,
            "pub fn verify_session_token(tok: &str) -> bool {\n    tok.len() > 4\n}\n",
        )
        .unwrap();

        let loc_t3 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(loc_t3.contains("src/auth.rs") && loc_t3.contains("[delta: 0 new, 0 cached, 1 stale | gen="), "got: {loc_t3}");

        let ex_t3 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/auth.rs:verify_session_token","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(ex_t3.contains("tok.len() > 4") && ex_t3.contains("[delta: 0 new, 0 cached, 1 stale | gen="), "got: {ex_t3}");

        // Brief and ctx delta multi-turn check
        let br_t1 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(br_t1.contains("LOC:") && br_t1.contains("cached, 0 stale | gen="), "got: {br_t1}");
        let br_t2 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(!br_t2.contains("LOC:") && br_t2.contains("[delta: 0 new,") && br_t2.len() < br_t1.len(), "got: {br_t2}");

        let ctx_t1 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(ctx_t1.contains("@ src/auth.rs") && ctx_t1.contains("[delta: 3 new, 0 cached, 0 stale"), "got: {ctx_t1}");
        let ctx_t2 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"verify_session_token","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(!ctx_t2.contains("@ src/auth.rs") && ctx_t2.contains("[delta: 0 new, 3 cached, 0 stale"), "got: {ctx_t2}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_delta_loc_rebuild_bumps_generation_and_invalidates_cached() {
        let tmp = std::env::temp_dir().join(format!("zincos_mcp_delta_gen_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/a.rs"), "pub fn stable_alpha_fn() -> u32 { 1 }\n").unwrap();
        fs::write(tmp.join("src/db.rs"), "pub fn db_connect_pool() -> u32 { 2 }\n").unwrap();
        fs::write(tmp.join("src/net.rs"), "pub fn net_listen_tcp() -> u32 { 3 }\n").unwrap();
        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = Some(RamIndex::load(&idx).unwrap());
        let mut session = SessionState::new("delta-gen");
        sync_session_from_ram(&mut session, ram.as_ref().unwrap());
        assert_eq!(session.generation, 1);

        // Turn 1: cache src/a.rs at gen=1
        let r1 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"stable_alpha_fn","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(r1.contains("src/a.rs") && r1.contains("[delta: 1 new, 0 cached, 0 stale | gen=1 | saved=0B]"), "got: {r1}");

        // Turn 2: cached at gen=1
        let r2 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"stable_alpha_fn","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(!r2.contains("src/a.rs") && r2.contains("[delta: 0 new, 1 cached, 0 stale | gen=1 |"), "got: {r2}");

        // Add new file to repo and trigger auto-rebuild via 0hit query -> generation bumps to 2
        fs::write(tmp.join("src/b.rs"), "pub fn brand_new_delta_rebuild_sym() -> u32 { 2 }\n").unwrap();
        let r3 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"brand_new_delta_rebuild_sym","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(r3.contains("src/b.rs") && r3.contains("gen=2"), "got: {r3}");
        assert_eq!(session.generation, 2);
        assert_eq!(ram.as_ref().unwrap().generation, 2);

        // Re-query stable_alpha_fn -> previously Cached src/a.rs (gen=1) is now StaleIndexGen (stale > 0) at gen=2!
        let r4 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"stable_alpha_fn","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(r4.contains("src/a.rs") && r4.contains("[delta: 0 new, 0 cached, 1 stale | gen=2 | saved=0B]"), "got: {r4}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn infer_repo_root_handles_relative_paths() {
        assert_eq!(
            infer_repo_root(Path::new(".git/zincos/idx")).as_deref(),
            Some(Path::new("."))
        );
        assert_eq!(
            infer_repo_root(Path::new(".zincos/idx")).as_deref(),
            Some(Path::new("."))
        );
        assert_eq!(
            infer_repo_root(Path::new("/repo/.git/zincos/idx")).as_deref(),
            Some(Path::new("/repo"))
        );
        assert_eq!(
            infer_repo_root(Path::new("/repo/.zincos/idx")).as_deref(),
            Some(Path::new("/repo"))
        );
    }

    #[test]
    fn mcp_comp_cache_brief_reordered_recased_and_plan_diagnostics() {
        let tmp = std::env::temp_dir().join(format!("zincos_mcp_comp_plan_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        let auth_file = tmp.join("src/auth.rs");
        fs::write(
            &auth_file,
            "pub fn verify_session_token(tok: &str) -> bool {\n    !tok.is_empty()\n}\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/db.rs"),
            "pub fn query_rows(sql: &str) -> usize { sql.len() }\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/session_util.rs"),
            "pub fn check_session() -> bool { true }\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/token_util.rs"),
            "pub fn format_token() -> &'static str { \"\" }\n",
        )
        .unwrap();
        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = None;
        let mut session = SessionState::new("comp-plan-test");

        // tools/list validates as strict JSON and exposes plan, prefetch, memory, counterfactual, temporal, session.
        let parsed_tools = crate::json::parse(mcp_tools_list_json()).unwrap();
        let tools_arr = parsed_tools.get("tools").unwrap();
        assert!(matches!(tools_arr, crate::json::Value::Arr(a) if a.len() == 13));

        // Turn 1: zincos_brief with plan=true -> cache miss, populates CompositionalCache + appends [plan=...] and [conf=...].
        let br_1 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"verify session token","repo":"{}","n":3,"budget":1500,"plan":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(br_1.contains("\"isError\":false"), "got: {br_1}");
        assert!(br_1.contains("src/auth.rs"), "got: {br_1}");
        assert!(br_1.contains("[plan="), "missing [plan=...]: {br_1}");
        assert!(br_1.contains("[conf="), "missing [conf=...]: {br_1}");
        assert_eq!(session.comp_cache.stats().0, 1);
        assert_eq!(session.comp_cache.stats().2, 0);

        // Turn 2: reordered and re-cased query -> CompositionalCache HIT!
        let br_2 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"TOKEN, Verify SESSION!","repo":"{}","n":3,"budget":1500,"plan":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(br_2.contains("\"isError\":false"), "got: {br_2}");
        assert!(br_2.contains("src/auth.rs"), "got: {br_2}");
        assert!(br_2.contains("[plan="), "missing [plan=...]: {br_2}");
        assert!(br_2.contains("[conf="), "missing [conf=...]: {br_2}");
        assert_eq!(session.comp_cache.stats().2, 1);

        // File mtime modification invalidates cached brief and serves fresh content.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(
            &auth_file,
            "pub fn verify_session_token(tok: &str, min_token_len: usize) -> bool {\n    tok.len() >= min_token_len\n}\n",
        )
        .unwrap();
        let br_3 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"verify session token","repo":"{}","n":3,"budget":1500,"plan":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(br_3.contains("min_token_len"), "expected refreshed signature/slice: {br_3}");
        assert_eq!(session.comp_cache.stats().2, 1);

        // zincos_loc and zincos_ctx with plan=true emit [plan=...] and [conf=...] (and ctx caches on reordered task).
        let loc_plan = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}","plan":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(loc_plan.contains("\"isError\":false"), "got: {loc_plan}");
        assert!(loc_plan.contains("zconf="), "got: {loc_plan}");
        assert!(loc_plan.contains("[plan=ExactSymbol next=zincos_loc delta=false]"), "got: {loc_plan}");
        assert!(loc_plan.contains("[conf="), "got: {loc_plan}");

        let ctx_1 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"verify session token","repo":"{}","budget":2000,"plan":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(ctx_1.contains("\"isError\":false") && ctx_1.contains("[plan=") && ctx_1.contains("[conf="), "got: {ctx_1}");
        let ctx_2 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"TOKEN verify SESSION","repo":"{}","budget":2000,"plan":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(ctx_2.contains("\"isError\":false") && ctx_2.contains("[plan=") && ctx_2.contains("[conf="), "got: {ctx_2}");
        assert_eq!(session.comp_cache.stats().2, 2);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_memory_add_recall_clear_and_cross_repo_isolation() {
        let base = std::env::temp_dir().join(format!("zincos_mcp_mem_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo_a = base.join("repo_a");
        let repo_b = base.join("repo_b");
        fs::create_dir_all(repo_a.join(".git/zincos")).unwrap();
        fs::create_dir_all(repo_b.join(".git/zincos")).unwrap();
        let idx_a = repo_a.join(".git/zincos/idx");

        let mut ram = None;
        let mut session = SessionState::new("mem-test");

        // tools/list includes zincos_memory.
        let list = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        )
        .unwrap();
        assert!(list.contains("zincos_memory") && list.contains("\"plan\""), "got: {list}");

        // Validation errors (-32602).
        let bad_action = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_memory","arguments":{"action":"bogus"}}}"#,
        )
        .unwrap();
        assert!(bad_action.contains("-32602"), "got: {bad_action}");
        let missing_summary = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_memory","arguments":{"action":"add","goal":"auth"}}}"#,
        )
        .unwrap();
        assert!(missing_summary.contains("-32602"), "got: {missing_summary}");

        // Add isolated entries to repo_a and repo_b.
        let add_a = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"add","repo":"{}","goal":"fix auth token","summary":"alpha_secret_jwt_fix","paths":["src/auth.rs"]}}}}}}"#,
                repo_a.display()
            ),
        )
        .unwrap();
        assert!(add_a.contains("\"isError\":false") && add_a.contains("MEM+"), "got: {add_a}");
        assert!(repo_a.join(".git/zincos/task_mem.tsv").is_file());

        let add_b = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"add","repo":"{}","goal":"fix auth token","summary":"beta_secret_oauth_fix","paths":["src/oauth.rs"]}}}}}}"#,
                repo_b.display()
            ),
        )
        .unwrap();
        assert!(add_b.contains("\"isError\":false") && add_b.contains("MEM+"), "got: {add_b}");
        assert!(repo_b.join(".git/zincos/task_mem.tsv").is_file());

        // Recall on repo_a returns only repo_a's note.
        let recall_a = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"recall","repo":"{}","query":"auth token","limit":5}}}}}}"#,
                repo_a.display()
            ),
        )
        .unwrap();
        assert!(recall_a.contains("alpha_secret_jwt_fix"), "got: {recall_a}");
        assert!(!recall_a.contains("beta_secret_oauth_fix"), "cross-repo leak: {recall_a}");

        // Recall on repo_b (using goal fallback when query is omitted) returns only repo_b's note.
        let recall_b = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"recall","repo":"{}","goal":"auth token"}}}}}}"#,
                repo_b.display()
            ),
        )
        .unwrap();
        assert!(recall_b.contains("beta_secret_oauth_fix"), "got: {recall_b}");
        assert!(!recall_b.contains("alpha_secret_jwt_fix"), "cross-repo leak: {recall_b}");

        // Clear repo_a -> repo_a returns 0mem while repo_b remains intact.
        let clear_a = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"clear","repo":"{}"}}}}}}"#,
                repo_a.display()
            ),
        )
        .unwrap();
        assert!(clear_a.contains("\"isError\":false") && clear_a.contains("MEM cleared"), "got: {clear_a}");

        let recall_a_after = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"recall","repo":"{}","query":"auth token"}}}}}}"#,
                repo_a.display()
            ),
        )
        .unwrap();
        assert!(recall_a_after.contains("0mem"), "expected empty after clear: {recall_a_after}");

        let recall_b_after = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_memory","arguments":{{"action":"recall","repo":"{}","query":"auth token"}}}}}}"#,
                repo_b.display()
            ),
        )
        .unwrap();
        assert!(recall_b_after.contains("beta_secret_oauth_fix"), "repo_b should remain intact: {recall_b_after}");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_prefetch_on_loc_and_brief_emits_line_and_warms_comp_cache() {
        let tmp = std::env::temp_dir().join(format!("zincos_mcp_prefetch_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(
            tmp.join("src/core.rs"),
            "pub fn core_dispatch(x: usize) -> usize { crate::callee::callee_helper(x) }\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/caller.rs"),
            "pub fn api_entry(v: usize) -> usize { crate::core::core_dispatch(v) }\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/callee.rs"),
            "pub fn callee_helper(x: usize) -> usize { x + 1 }\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/peer.rs"),
            "pub fn peer_cochange_fn() -> bool { true }\n",
        )
        .unwrap();

        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();
        // Add .hist co-change peer and repack ZBND1 bundle so RamIndex serves it via mmap.
        fs::write(
            format!("{}.hist", idx.display()),
            "CO\tsrc/core.rs\tsrc/peer.rs\t2.500\n",
        )
        .unwrap();
        write_bundle(&idx).unwrap();

        let repo_key = repo_key_str(&tmp);

        // 1. zincos_loc with prefetch: true
        let mut ram = None;
        let mut session = SessionState::new("prefetch-loc-test");
        let loc_resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"core_dispatch","repo":"{}","n":1,"prefetch":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(loc_resp.contains("\"isError\":false"), "got: {loc_resp}");
        assert!(loc_resp.contains("[prefetch: "), "missing [prefetch: ...]: {loc_resp}");
        assert!(loc_resp.contains("src/peer.rs"), "expected hist cochange peer: {loc_resp}");
        let cur_gen = session.repo_generation(&repo_key);
        let warmed_sig = session
            .comp_cache
            .get_if_fresh(&repo_key, "sig", "src/peer.rs", cur_gen, &tmp);
        assert!(
            warmed_sig.as_deref().is_some_and(|s| s.contains("peer_cochange_fn")),
            "expected pre-warmed sig in comp_cache, got: {:?}",
            warmed_sig
        );

        // 2. zincos_brief with prefetch: true starting with ram=None
        let mut ram_b = None;
        let mut session_b = SessionState::new("prefetch-brief-test");
        let brief_resp = mcp_handle_line(
            &mut ram_b,
            &mut session_b,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"core_dispatch","repo":"{}","n":1,"budget":1500,"prefetch":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(brief_resp.contains("\"isError\":false"), "got: {brief_resp}");
        assert!(brief_resp.contains("[prefetch: "), "missing [prefetch: ...]: {brief_resp}");
        assert!(brief_resp.contains("src/peer.rs"), "expected cochange peer in brief prefetch: {brief_resp}");
        assert!(ram_b.is_some(), "expected RamIndex loaded for brief prefetch");
        let cur_gen_b = session_b.repo_generation(&repo_key);
        let warmed_brief_sig = session_b
            .comp_cache
            .get_if_fresh(&repo_key, "sig", "src/peer.rs", cur_gen_b, &tmp);
        assert!(
            warmed_brief_sig.as_deref().is_some_and(|s| s.contains("peer_cochange_fn")),
            "expected brief prefetch to warm sig in comp_cache, got: {:?}",
            warmed_brief_sig
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_counterfactual_and_temporal_via_handle_line() {
        let tmp = std::env::temp_dir().join(format!("zincos_mcp_cf_temp_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::create_dir_all(tmp.join("tests")).unwrap();
        fs::write(
            tmp.join("src/core.rs"),
            "pub fn cf_target_fn(x: usize) -> usize { x + 1 }\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/api.rs"),
            "pub fn handle_req(x: usize) -> usize { crate::core::cf_target_fn(x) }\n",
        )
        .unwrap();
        fs::write(
            tmp.join("tests/core_test.rs"),
            "pub fn test_cf() { let _ = crate::core::cf_target_fn(1); }\n",
        )
        .unwrap();

        let git_ok = std::process::Command::new("git")
            .args(["init"])
            .current_dir(&tmp)
            .output()
            .is_ok_and(|o| o.status.success());
        assert!(git_ok, "git init required for temporal test");
        let _ = std::process::Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(&tmp)
            .output();
        let _ = std::process::Command::new("git")
            .args(["config", "user.name", "Test User"])
            .current_dir(&tmp)
            .output();
        let _ = std::process::Command::new("git")
            .args(["add", "."])
            .current_dir(&tmp)
            .output();
        let _ = std::process::Command::new("git")
            .args(["commit", "-m", "feat: add cf_target_fn core module"])
            .current_dir(&tmp)
            .output();

        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();
        fs::write(
            format!("{}.hist", idx.display()),
            "CO\tsrc/core.rs\tsrc/api.rs\t1.500\nMSG\tsrc/core.rs\tcore target\n",
        )
        .unwrap();
        write_bundle(&idx).unwrap();

        let mut ram = None;
        let mut session = SessionState::new("cf-temp-test");

        // tools/list advertises both tools and prefetch parameter.
        let list = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        )
        .unwrap();
        assert!(
            list.contains("zincos_counterfactual")
                && list.contains("zincos_temporal")
                && list.contains("\"prefetch\""),
            "got: {list}"
        );

        // Missing required params -> -32602
        let cf_missing = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_counterfactual","arguments":{}}}"#,
        )
        .unwrap();
        assert!(cf_missing.contains("-32602"), "got: {cf_missing}");

        let temp_missing = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_temporal","arguments":{}}}"#,
        )
        .unwrap();
        assert!(temp_missing.contains("-32602"), "got: {temp_missing}");

        // Valid zincos_counterfactual call
        let cf_resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_counterfactual","arguments":{{"target":"cf_target_fn","depth":2,"repo":"{}"}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(cf_resp.contains("\"isError\":false"), "got: {cf_resp}");
        assert!(cf_resp.contains("CF_TARGET: cf_target_fn"), "got: {cf_resp}");
        assert!(cf_resp.contains("src/api.rs"), "expected direct caller: {cf_resp}");
        assert!(cf_resp.contains("tests/core_test.rs"), "expected test caller: {cf_resp}");
        assert!(cf_resp.contains("RISK:"), "got: {cf_resp}");

        // Valid zincos_temporal call
        let temp_resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_temporal","arguments":{{"path":"src/core.rs","limit":5,"repo":"{}"}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(temp_resp.contains("\"isError\":false"), "got: {temp_resp}");
        assert!(temp_resp.contains("TEMPORAL: src/core.rs"), "got: {temp_resp}");
        assert!(temp_resp.contains("src/api.rs:1.50"), "expected cochange peer: {temp_resp}");
        assert!(temp_resp.contains("HIST_TOKENS (2): core target"), "got: {temp_resp}");
        assert!(temp_resp.contains("RECENT_COMMITS (1):"), "expected git log commit: {temp_resp}");
        assert!(temp_resp.contains("feat: add cf_target_fn core module"), "got: {temp_resp}");

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_adaptive_low_conf_streak_shifts_plan_to_fallback_grep() {
        let tmp = std::env::temp_dir().join(format!("zincos_mcp_streak_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(
            tmp.join("src/auth.rs"),
            "pub fn verify_session_token(tok: &str) -> bool { !tok.is_empty() }\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/session_util.rs"),
            "pub fn check_session() -> bool { true }\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/token_util.rs"),
            "pub fn format_token() -> &'static str { \"\" }\n",
        )
        .unwrap();
        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = None;
        let mut session = SessionState::new("adaptive-streak-test");
        assert_eq!(session.low_conf_streak, 0);

        // Turn 1: 0hit query -> streak increments to 1
        let t1 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"nonexistent_alpha_symbol_xyz","repo":"{}","plan":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(t1.contains("\"isError\":false") && t1.contains("[conf=EMPTY"), "got: {t1}");
        assert_eq!(session.low_conf_streak, 1);

        // Turn 2: second 0hit query -> streak increments to 2 and plan reflects FallbackGrep
        let t2 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"nonexistent_beta_symbol_xyz","repo":"{}","plan":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(t2.contains("[plan=FallbackGrep next=zincos_grep delta=false]"), "got: {t2}");
        assert_eq!(session.low_conf_streak, 2);

        // Turn 3: exact-symbol query while low_conf_streak == 2 -> shifted to FallbackGrep, then resets streak to 0 on High conf!
        let t3 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}","plan":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(
            t3.contains("[plan=FallbackGrep next=zincos_grep delta=false]"),
            "expected adaptive FallbackGrep on streak>=2, got: {t3}"
        );
        assert!(t3.contains("[conf=HIGH"), "expected High conf on valid symbol: {t3}");
        assert_eq!(session.low_conf_streak, 0);

        // Turn 4: streak is now 0 -> exact-symbol query returns to ExactSymbol
        let t4 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"verify_session_token","repo":"{}","plan":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(
            t4.contains("[plan=ExactSymbol next=zincos_loc delta=false]"),
            "expected ExactSymbol after streak reset, got: {t4}"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_session_status_and_reset_work() {
        let base = std::env::temp_dir().join(format!("zincos_mcp_session_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo_a = base.join("repo_a");
        let repo_b = base.join("repo_b");
        fs::create_dir_all(repo_a.join(".git/zincos")).unwrap();
        fs::create_dir_all(repo_a.join("src")).unwrap();
        fs::create_dir_all(repo_b.join(".git/zincos")).unwrap();
        fs::create_dir_all(repo_b.join("src")).unwrap();

        fs::write(
            repo_a.join("src/alpha.rs"),
            "pub fn alpha_session_fn(x: usize) -> usize { x + 1 }\n",
        )
        .unwrap();
        fs::write(
            repo_b.join("src/beta.rs"),
            "pub fn beta_session_fn(x: usize) -> usize { x + 2 }\n",
        )
        .unwrap();

        let idx_a = repo_a.join(".git/zincos/idx");
        let idx_b = repo_b.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx_a).unwrap();
        rebuild_mcp_idx(&idx_b).unwrap();

        let key_a = repo_key_str(&repo_a);
        let key_b = repo_key_str(&repo_b);

        let mut ram = None;
        let mut session = SessionState::new("session-control-test");

        // tools/list includes zincos_session with action and repo params.
        let list = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        )
        .unwrap();
        assert!(list.contains("zincos_session"), "got: {list}");

        // Invalid action -> -32602
        let bad_action = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"bogus"}}}"#,
        )
        .unwrap();
        assert!(bad_action.contains("-32602"), "got: {bad_action}");

        // Populate ledger (delta=true) and comp_cache (brief) for both repos.
        let br_a = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_session_fn","repo":"{}","delta":true}}}}}}"#,
                repo_a.display()
            ),
        )
        .unwrap();
        assert!(br_a.contains("\"isError\":false"), "got: {br_a}");

        let br_b = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_b,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"beta_session_fn","repo":"{}","delta":true}}}}}}"#,
                repo_b.display()
            ),
        )
        .unwrap();
        assert!(br_b.contains("\"isError\":false"), "got: {br_b}");

        // Trigger a low_conf_streak > 0 using a 0hit plan query.
        let miss = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"nonexistent_session_sym_xyz","repo":"{}","plan":true}}}}}}"#,
                repo_a.display()
            ),
        )
        .unwrap();
        assert!(miss.contains("\"isError\":false"), "got: {miss}");
        assert_eq!(session.low_conf_streak, 1);

        // Default status (no action) reports version, protocol, generation, ledger, comp_cache, streak.
        let status_default = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"zincos_session","arguments":{}}}"#,
        )
        .unwrap();
        assert!(status_default.contains("\"isError\":false"), "got: {status_default}");
        assert!(
            status_default.contains(&format!("runtime_version={}", env!("CARGO_PKG_VERSION")))
                && status_default.contains("protocol_version=2024-11-05")
                && status_default.contains(&format!("generation={}", session.generation))
                && status_default.contains("queries=3")
                && status_default.contains("comp_cache(entries=2")
                && status_default.contains("low_conf_streak=1"),
            "unexpected status output: {status_default}"
        );

        // Per-repo status reports that repo's generation.
        let status_repo_a = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"status","repo":"{}"}}}}}}"#,
                repo_a.display()
            ),
        )
        .unwrap();
        assert!(
            status_repo_a.contains(&format!("generation={}", session.repo_generation(&key_a))),
            "got: {status_repo_a}"
        );

        // Repo-scoped reset invalidates only repo_a in ledger and comp_cache; keeps repo_b and streak.
        let reset_a = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"reset","repo":"{}"}}}}}}"#,
                repo_a.display()
            ),
        )
        .unwrap();
        assert!(reset_a.contains("\"isError\":false") && reset_a.contains("SESSION reset repo="), "got: {reset_a}");
        assert!(!session.ledger.has_path(&key_a, "src/alpha.rs"));
        assert!(session.ledger.has_path(&key_b, "src/beta.rs"));
        let gen_a = session.repo_generation(&key_a);
        let gen_b = session.repo_generation(&key_b);
        assert!(
            session
                .comp_cache
                .get_if_fresh(&key_a, "brief", "3:1500:exact:alpha_session_fn", gen_a, &repo_a)
                .is_none()
        );
        assert!(
            session
                .comp_cache
                .get_if_fresh(&key_b, "brief", "3:1500:exact:beta_session_fn", gen_b, &repo_b)
                .is_some()
        );
        assert_eq!(session.low_conf_streak, 1);

        // Full reset (no repo) clears ledger, comp_cache, and low_conf_streak.
        let reset_all = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"reset"}}}"#,
        )
        .unwrap();
        assert!(reset_all.contains("\"isError\":false") && reset_all.contains("SESSION reset all"), "got: {reset_all}");
        let ledger_after = session.ledger.summary();
        assert_eq!(ledger_after.entries, 0);
        assert_eq!(ledger_after.bytes_delivered, 0);
        assert_eq!(ledger_after.bytes_saved, 0);
        assert_eq!(ledger_after.queries_count, 0);
        assert_eq!(session.comp_cache.stats(), (0, 0, 0));
        assert_eq!(session.low_conf_streak, 0);

        let status_after = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx_a,
            r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"status"}}}"#,
        )
        .unwrap();
        assert!(
            status_after.contains("ledger(entries=0 bytes_delivered=0 bytes_saved=0 queries=0)")
                && status_after.contains("comp_cache(entries=0 bytes=0 hits=0)")
                && status_after.contains("low_conf_streak=0"),
            "got: {status_after}"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_zincos_sig_hits_compositional_cache_from_prefetch() {
        let tmp = std::env::temp_dir().join(format!("zincos_mcp_sig_cache_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        let peer_file = tmp.join("src/peer.rs");
        fs::write(
            tmp.join("src/core.rs"),
            "pub fn core_sig_dispatch(x: usize) -> usize { x + 1 }\n",
        )
        .unwrap();
        fs::write(
            &peer_file,
            "pub fn peer_sig_target(a: u32) -> u32 { a + 2 }\n",
        )
        .unwrap();

        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();
        fs::write(
            format!("{}.hist", idx.display()),
            "CO\tsrc/core.rs\tsrc/peer.rs\t2.500\n",
        )
        .unwrap();
        write_bundle(&idx).unwrap();

        let mut ram = None;
        let mut session = SessionState::new("sig-cache-test");

        // Pre-warm comp_cache via zincos_loc with prefetch: true
        let loc_resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"core_sig_dispatch","repo":"{}","n":1,"prefetch":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(loc_resp.contains("src/peer.rs"), "expected prefetch peer: {loc_resp}");
        assert_eq!(session.comp_cache.stats().2, 0);

        // Relative path hits the pre-warmed CompositionalCache entry
        let sig_rel = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_sig","arguments":{"path":"src/peer.rs"}}}"#,
        )
        .unwrap();
        assert!(
            sig_rel.contains("\"isError\":false") && sig_rel.contains("peer_sig_target"),
            "got: {sig_rel}"
        );
        assert_eq!(session.comp_cache.stats().2, 1);

        // Absolute path under repo_root normalizes to the same cache key and hits
        let sig_abs = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_sig","arguments":{{"path":"{}"}}}}}}"#,
                peer_file.display()
            ),
        )
        .unwrap();
        assert!(
            sig_abs.contains("\"isError\":false") && sig_abs.contains("peer_sig_target"),
            "got: {sig_abs}"
        );
        assert_eq!(session.comp_cache.stats().2, 2);

        // compact: false bypasses CompositionalCache
        let sig_full = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"zincos_sig","arguments":{"path":"src/peer.rs","compact":false}}}"#,
        )
        .unwrap();
        assert!(sig_full.contains("\"isError\":false"), "got: {sig_full}");
        assert_eq!(session.comp_cache.stats().2, 2);

        // File mtime modification invalidates cached sig and serves updated signature
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(
            &peer_file,
            "pub fn peer_sig_target_updated(a: u32) -> u32 { a + 3 }\n",
        )
        .unwrap();
        let sig_refreshed = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_sig","arguments":{"path":"src/peer.rs"}}}"#,
        )
        .unwrap();
        assert!(
            sig_refreshed.contains("peer_sig_target_updated"),
            "expected refreshed sig: {sig_refreshed}"
        );
        assert_eq!(session.comp_cache.stats().2, 2);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_zincos_brief_executes_via_ram_index() {
        let tmp = std::env::temp_dir().join(format!("zincos_mcp_brief_ram_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(
            tmp.join("src/auth.rs"),
            "pub fn brief_ram_verify(tok: &str) -> bool {\n    !tok.is_empty()\n}\n",
        )
        .unwrap();
        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = None;
        let mut session = SessionState::new("brief-ram-test");

        let resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"brief_ram_verify","repo":"{}"}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(resp.contains("\"isError\":false"), "got: {resp}");
        assert!(resp.contains("LOC:") && resp.contains("src/auth.rs") && resp.contains("brief_ram_verify"), "got: {resp}");
        assert!(ram.as_ref().is_some_and(|r| r.queries > 0), "expected RamIndex queries > 0 after zincos_brief");

        // Adding a new symbol triggers rebuild + RamIndex reload + retry in zincos_brief
        fs::write(
            tmp.join("src/extra.rs"),
            "pub fn brief_ram_brand_new_sym() -> usize { 99 }\n",
        )
        .unwrap();
        let resp_new = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"brief_ram_brand_new_sym","repo":"{}"}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(resp_new.contains("src/extra.rs") && resp_new.contains("brief_ram_brand_new_sym"), "got: {resp_new}");
        assert_eq!(ram.as_ref().unwrap().generation, 2);
        assert!(ram.as_ref().unwrap().queries > 0);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_zincos_brief_concise_vs_full_and_cache_isolation() {
        let tmp = std::env::temp_dir().join(format!("zincos_mcp_brief_concise_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(
            tmp.join("src/engine.rs"),
            concat!(
                "pub struct EngineConfig { pub limit: usize }\n",
                "pub fn helper_alpha(x: usize) -> usize { x + 1 }\n",
                "pub fn helper_beta(x: usize) -> usize { x + 2 }\n",
                "pub fn concise_target_dispatch(seed: usize) -> usize {\n",
                "    let a = helper_alpha(seed);\n",
                "    let b = helper_beta(a);\n",
                "    let c = a + b + 3;\n",
                "    let d = c + 4;\n",
                "    let e = d + 5;\n",
                "    let f = e + 6;\n",
                "    let g = f + 7;\n",
                "    let h = g + 8;\n",
                "    let i = h + 9;\n",
                "    let j = i + 10;\n",
                "    let k = j + 11;\n",
                "    let l = k + 12;\n",
                "    l\n",
                "}\n",
            ),
        )
        .unwrap();
        fs::write(
            tmp.join("src/secondary.rs"),
            "pub fn secondary_dispatch(x: usize) -> usize { x }\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/tertiary.rs"),
            "pub fn tertiary_dispatch(x: usize) -> usize { x }\n",
        )
        .unwrap();
        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = None;
        let mut session = SessionState::new("brief-concise-test");

        let list = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"zincos_session","arguments":{}}}"#,
        )
        .unwrap();
        assert!(list.contains("\"isError\":false"), "got: {list}");
        let tools_list = mcp_tools_list_json();
        assert!(tools_list.contains("\"concise\""), "missing concise schema");

        let full_resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"concise_target_dispatch","repo":"{}","concise":false}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(full_resp.contains("\"isError\":false"), "got: {full_resp}");
        assert!(full_resp.contains("SLICE (") && full_resp.contains("SIG ("), "expected full slice+sig: {full_resp}");

        let concise_resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"concise_target_dispatch","repo":"{}","concise":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(concise_resp.contains("\"isError\":false"), "got: {concise_resp}");
        assert!(concise_resp.contains("SLICE (") && !concise_resp.contains("SIG ("), "concise must skip SIG when slice emitted: {concise_resp}");
        assert!(concise_resp.len() < full_resp.len(), "expected concise < full");

        let key = repo_key_str(&tmp);
        let gen_now = session.repo_generation(&key);
        assert!(
            session
                .comp_cache
                .get_if_fresh(&key, "brief", "3:1500:exact:concise_target_dispatch", gen_now, &tmp)
                .is_some()
        );
        assert!(
            session
                .comp_cache
                .get_if_fresh(&key, "brief", "3:1500:exact:concise:concise_target_dispatch", gen_now, &tmp)
                .is_some()
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_auto_exact_activates_on_exact_symbol_query() {
        let tmp = std::env::temp_dir().join(format!("zincos_mcp_auto_exact_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::create_dir_all(tmp.join("tests")).unwrap();
        fs::write(tmp.join("src/core.rs"), "pub fn core_auto_entry() {}\n").unwrap();
        fs::write(
            tmp.join("tests/probe_suite.rs"),
            "pub fn obscure_auto_exact_probe() -> usize { 42 }\n",
        )
        .unwrap();
        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = None;
        let mut session = SessionState::new("auto-exact-test");

        // Omitting `exact` on snake_case ExactSymbol query auto-enables exact and surfaces test file.
        let loc_auto = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"obscure_auto_exact_probe","repo":"{}"}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(
            loc_auto.contains("\"isError\":false") && loc_auto.contains("tests/probe_suite.rs"),
            "auto-exact should surface test file: {loc_auto}"
        );

        // `exact: null` also triggers auto-exact.
        let loc_null = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"obscure_auto_exact_probe","repo":"{}","exact":null}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(loc_null.contains("tests/probe_suite.rs"), "null exact should auto-enable: {loc_null}");

        // Explicit `exact: false` overrides Planner and keeps default test-file filtering.
        let loc_false = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"obscure_auto_exact_probe","repo":"{}","exact":false}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(
            !loc_false.contains("tests/probe_suite.rs"),
            "explicit exact=false must filter test file: {loc_false}"
        );

        // zincos_brief also auto-activates exact on ExactSymbol query.
        let brief_auto = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"obscure_auto_exact_probe","repo":"{}"}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(
            brief_auto.contains("tests/probe_suite.rs") && brief_auto.contains("obscure_auto_exact_probe"),
            "brief auto-exact should surface test file: {brief_auto}"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ram_pool_retains_repo_a_across_repo_b_switch_without_reload() {
        let base = std::env::temp_dir().join(format!("zincos_mcp_rampool_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo_a = base.join("repo_a");
        let repo_b = base.join("repo_b");
        let repo_c = base.join("repo_c");
        for (repo, file, sym) in [
            (&repo_a, "src/a.rs", "pool_alpha_fn"),
            (&repo_b, "src/b.rs", "pool_beta_fn"),
            (&repo_c, "src/c.rs", "pool_gamma_fn"),
        ] {
            fs::create_dir_all(repo.join(".git/zincos")).unwrap();
            fs::create_dir_all(repo.join("src")).unwrap();
            fs::write(
                repo.join(file),
                format!("pub fn {sym}(x: usize) -> usize {{ x + 1 }}\n"),
            )
            .unwrap();
            rebuild_mcp_idx(&repo.join(".git/zincos/idx")).unwrap();
        }
        let idx_a = repo_a.join(".git/zincos/idx");
        let idx_b = repo_b.join(".git/zincos/idx");
        let idx_c = repo_c.join(".git/zincos/idx");

        let mut pool = RamPool::default();
        assert_eq!(pool.max_slots, 4);
        let mut session = SessionState::new("rampool-test");

        // Query A -> load 1
        let ra1 = mcp_handle_line_pooled(
            &mut pool,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"pool_alpha_fn","repo":"{}"}}}}}}"#,
                repo_a.display()
            ),
        )
        .unwrap();
        assert!(ra1.contains("src/a.rs"), "got: {ra1}");
        assert_eq!(pool.active(&idx_a).unwrap().reloads, 1);

        // Switch to B -> load 1, A stays resident
        let rb = mcp_handle_line_pooled(
            &mut pool,
            &mut session,
            &idx_b,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"pool_beta_fn","repo":"{}"}}}}}}"#,
                repo_b.display()
            ),
        )
        .unwrap();
        assert!(rb.contains("src/b.rs"), "got: {rb}");
        assert_eq!(pool.slots.len(), 2);
        assert_eq!(pool.active(&idx_b).unwrap().reloads, 1);

        // Switch back to A -> reloads stays 1 (zero reload!) and A moves to MRU back
        let ra2 = mcp_handle_line_pooled(
            &mut pool,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"pool_alpha_fn","repo":"{}"}}}}}}"#,
                repo_a.display()
            ),
        )
        .unwrap();
        assert!(ra2.contains("src/a.rs"), "got: {ra2}");
        assert_eq!(pool.active(&idx_a).unwrap().reloads, 1);
        assert_eq!(pool.active(&idx_a).unwrap().queries, 2);
        assert_eq!(pool.slots.last().unwrap().idx_path, idx_a);

        // LRU eviction check with max_slots = 2: A is MRU, B is LRU -> loading C evicts B, keeps A.
        let mut small_pool = RamPool {
            slots: Vec::new(),
            max_slots: 2,
        };
        assert_eq!(small_pool.get_or_load(&idx_a, 1).unwrap().reloads, 1);
        assert_eq!(small_pool.get_or_load(&idx_b, 1).unwrap().reloads, 1);
        assert_eq!(small_pool.get_or_load(&idx_a, 1).unwrap().reloads, 1); // touch A to MRU
        assert_eq!(small_pool.get_or_load(&idx_c, 1).unwrap().reloads, 1); // evicts B (front)
        assert!(small_pool.active(&idx_a).is_some());
        assert!(small_pool.active(&idx_b).is_none());
        assert!(small_pool.active(&idx_c).is_some());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_zincos_session_save_and_load_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("zincos_mcp_session_save_load_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(
            tmp.join("src/alpha.rs"),
            "pub fn session_persist_probe(x: usize) -> usize { x + 1 }\n",
        )
        .unwrap();
        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();
        let repo_key = repo_key_str(&tmp);

        let mut ram1 = None;
        let mut session1 = SessionState::new("save-session");

        // Populate session1 ledger via delta=true query.
        let loc1 = mcp_handle_line(
            &mut ram1,
            &mut session1,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"session_persist_probe","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(loc1.contains("src/alpha.rs") && loc1.contains("[delta: 1 new"), "got: {loc1}");
        assert_eq!(session1.ledger.summary().entries, 1);

        // Save with unsanitized session_id -> sanitized to `run_01.tsv` under `<idx_dir>/sessions/`.
        let save_resp = mcp_handle_line(
            &mut ram1,
            &mut session1,
            &idx,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"save","session_id":"../run_01!"}}}"#,
        )
        .unwrap();
        assert!(save_resp.contains("\"isError\":false") && save_resp.contains("SESSION saved id=run_01"), "got: {save_resp}");
        let expected_tsv = tmp.join(".git/zincos/sessions/run_01.tsv");
        assert!(expected_tsv.is_file(), "expected TSV at {}", expected_tsv.display());

        // Load into a brand-new session2 and verify ledger entries & delta cache hit.
        let mut ram2 = None;
        let mut session2 = SessionState::new("load-session");
        assert_eq!(session2.ledger.summary().entries, 0);

        let load_resp = mcp_handle_line(
            &mut ram2,
            &mut session2,
            &idx,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"load","session_id":"../run_01!"}}}"#,
        )
        .unwrap();
        assert!(load_resp.contains("\"isError\":false") && load_resp.contains("SESSION loaded id=run_01 loaded=1 entries=1"), "got: {load_resp}");
        assert!(session2.ledger.has_path(&repo_key, "src/alpha.rs"));

        let loc2 = mcp_handle_line(
            &mut ram2,
            &mut session2,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"session_persist_probe","repo":"{}","delta":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(
            !loc2.contains("src/alpha.rs") && loc2.contains("[delta: 0 new, 1 cached, 0 stale"),
            "expected restored ledger to cache src/alpha.rs: {loc2}"
        );

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn mcp_ctx_and_impact_execute_via_ram_index() {
        use std::process::Command;

        let tmp = std::env::temp_dir().join(format!("zincos_mcp_ctx_impact_ram_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::create_dir_all(tmp.join("tests")).unwrap();

        let git_ok = Command::new("git").arg("init").current_dir(&tmp).status().map(|s| s.success()).unwrap_or(false);
        assert!(git_ok, "git init failed");
        let _ = Command::new("git").args(["config", "user.email", "test@example.com"]).current_dir(&tmp).status();
        let _ = Command::new("git").args(["config", "user.name", "Test User"]).current_dir(&tmp).status();

        fs::write(
            tmp.join("src/core_auth.rs"),
            "pub fn ram_ctx_auth_check(tok: &str) -> bool {\n    !tok.is_empty()\n}\n",
        )
        .unwrap();
        fs::write(
            tmp.join("src/caller.rs"),
            "use crate::core_auth::ram_ctx_auth_check;\npub fn run_check(t: &str) -> bool { ram_ctx_auth_check(t) }\n",
        )
        .unwrap();
        fs::write(
            tmp.join("tests/test_caller.rs"),
            "fn test_run() { let _ = run_check(\"ok\"); }\n",
        )
        .unwrap();
        let _ = Command::new("git").args(["add", "."]).current_dir(&tmp).status();
        let committed = Command::new("git")
            .args(["commit", "-m", "init auth"])
            .current_dir(&tmp)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(committed, "git commit failed");

        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        // Dirty src/core_auth.rs so `git diff --name-only` reports it for zincos_impact.
        fs::write(
            tmp.join("src/core_auth.rs"),
            "pub fn ram_ctx_auth_check(tok: &str) -> bool {\n    tok.len() > 2\n}\n",
        )
        .unwrap();

        let mut ram: Option<RamIndex> = None;
        let mut session = SessionState::new("ctx-impact-ram");

        // Remove disk idx + hist after RamIndex loads on first call? First verify cold load + query count.
        let ctx_resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"ram_ctx_auth_check","repo":"{}","budget":2000}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(ctx_resp.contains("\"isError\":false") && ctx_resp.contains("src/core_auth.rs"), "got: {ctx_resp}");
        assert!(ram.as_ref().is_some_and(|r| r.idx_bytes().is_some() && r.queries == 1), "expected RamIndex loaded with queries=1 after zincos_ctx");

        let imp_resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_impact","arguments":{{"repo":"{}","topo":true}}}}}}"#,
                tmp.display()
            ),
        )
        .unwrap();
        assert!(imp_resp.contains("\"isError\":false") && imp_resp.contains("CHG:1 MATCH:1"), "got: {imp_resp}");
        assert!(imp_resp.contains("IMP[topo]:src/caller.rs"), "got: {imp_resp}");
        assert_eq!(ram.as_ref().unwrap().queries, 2);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ram_index_idempotent_reload_preserves_generation_and_cache() {
        let tmp = std::env::temp_dir().join(format!("zincos_idem_reload_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/a.rs"), "pub fn idem_alpha() -> u32 { 1 }\n").unwrap();
        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = RamIndex::load(&idx).unwrap();
        let gen_before = ram.generation;
        let fp_before = ram.fingerprint;
        let mtime_before = ram.mtime;
        assert_ne!(fp_before, 0);

        let out1 = ram.loc("idem_alpha", 5, true, false).unwrap();
        assert!(out1.contains("src/a.rs"), "got: {out1}");
        assert_eq!(ram.cache.len(), 1);
        assert_eq!(ram.cache_hits, 0);

        // Rewrite identical bundle with a newer mtime -> check_reload returns Ok(false) and preserves generation + cache.
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_bundle(&idx).unwrap();
        assert!(!ram.check_reload().unwrap());
        assert_eq!(ram.generation, gen_before);
        assert_eq!(ram.fingerprint, fp_before);
        assert_eq!(ram.reloads, 1);
        assert_ne!(ram.mtime, mtime_before);
        assert_eq!(ram.cache.len(), 1);

        let out2 = ram.loc("idem_alpha", 5, true, false).unwrap();
        assert_eq!(out2, out1);
        assert_eq!(ram.cache_hits, 1);

        // Fallback mode (no .bnd) with identical idx/inv bytes and newer mtime is also idempotent.
        let _ = fs::remove_file(bundle_path_for(&idx));
        let idx_bytes = fs::read(&idx).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&idx, &idx_bytes).unwrap();
        assert!(!ram.check_reload().unwrap());
        assert_eq!(ram.generation, gen_before);
        assert_eq!(ram.fingerprint, fp_before);
        assert_eq!(ram.reloads, 1);
        assert_eq!(ram.cache.len(), 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ram_index_failed_reload_preserves_previous_snapshot() {
        let tmp = std::env::temp_dir().join(format!("zincos_fail_reload_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join(".git/zincos")).unwrap();
        fs::create_dir_all(tmp.join("src")).unwrap();
        fs::write(tmp.join("src/a.rs"), "pub fn stable_token() -> u32 { 42 }\n").unwrap();
        let idx = tmp.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = RamIndex::load(&idx).unwrap();
        let out1 = ram.loc("stable_token", 5, true, false).unwrap();
        assert!(out1.contains("src/a.rs"), "got: {out1}");
        let gen_before = ram.generation;
        let fp_before = ram.fingerprint;
        let reloads_before = ram.reloads;
        let bnd_path = bundle_path_for(&idx);
        let orig_bnd = fs::read(&bnd_path).unwrap();

        // Corrupt bundle -> transactional reload rejects without mutating RamIndex.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&bnd_path, b"CORRUPT_ZBND1").unwrap();
        let err = ram.check_reload().unwrap_err();
        assert!(err.contains("corrupt index"), "got: {err}");
        assert_eq!(ram.generation, gen_before);
        assert_eq!(ram.fingerprint, fp_before);
        assert_eq!(ram.reloads, reloads_before);
        assert!(ram.bundle.is_some());
        assert!(ram.fast_loc().is_some());
        assert!(ram.ram_inv.is_some());
        assert_eq!(ram.cache.len(), 1);

        // Corrupt fallback idx (without .bnd) -> also rejects without mutating RamIndex.
        let _ = fs::remove_file(&bnd_path);
        let orig_idx = fs::read(&idx).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&idx, b"CORRUPT_Z2C").unwrap();
        let err_fb = ram.check_reload().unwrap_err();
        assert!(err_fb.contains("corrupt index"), "got: {err_fb}");
        assert_eq!(ram.generation, gen_before);
        assert_eq!(ram.fingerprint, fp_before);
        assert_eq!(ram.reloads, reloads_before);
        assert!(ram.bundle.is_some());
        assert!(ram.fast_loc().is_some());
        assert!(ram.ram_inv.is_some());
        assert_eq!(ram.cache.len(), 1);

        // Previous in-memory snapshot and query capability remain fully intact.
        {
            let fg = ram.fast_loc().unwrap();
            let inv = ram.ram_inv.as_ref().unwrap();
            let mut scratch = tools::RamScratch::new(fg.n_nodes(), fg.paths.len(), inv.n_files);
            let direct = tools::cmd_loc_ram("stable_token", fg, inv, None, None, &mut scratch, 5, true, false).unwrap();
            assert!(direct.contains("src/a.rs"), "got: {direct}");
        }
        fs::write(&idx, &orig_idx).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&bnd_path, &orig_bnd).unwrap();
        let out2 = ram.loc("stable_token", 5, true, false).unwrap();
        assert_eq!(out2, out1);
        assert_eq!(ram.cache_hits, 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ram_pool_cross_repo_index_identity_isolation() {
        let base = std::env::temp_dir().join(format!("zincos_pool_identity_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo_a = base.join("repo_a");
        let repo_b = base.join("repo_b");
        for (repo, file, sym) in [
            (&repo_a, "src/alpha.rs", "identity_alpha_fn"),
            (&repo_b, "src/beta.rs", "identity_beta_fn"),
        ] {
            fs::create_dir_all(repo.join(".git/zincos")).unwrap();
            fs::create_dir_all(repo.join("src")).unwrap();
            fs::write(repo.join(file), format!("pub fn {sym}() -> u32 {{ 1 }}\n")).unwrap();
            rebuild_mcp_idx(&repo.join(".git/zincos/idx")).unwrap();
        }
        let idx_a = repo_a.join(".git/zincos/idx");
        let idx_b = repo_b.join(".git/zincos/idx");
        let key_a = repo_key_str(&repo_a);
        let key_b = repo_key_str(&repo_b);

        let mut pool = RamPool::default();
        let mut session = SessionState::new("pool-identity-test");

        let ra = mcp_handle_line_pooled(
            &mut pool,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"identity_alpha_fn","repo":"{}"}}}}}}"#,
                repo_a.display()
            ),
        )
        .unwrap();
        assert!(ra.contains("src/alpha.rs"), "got: {ra}");

        let rb = mcp_handle_line_pooled(
            &mut pool,
            &mut session,
            &idx_b,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"identity_beta_fn","repo":"{}"}}}}}}"#,
                repo_b.display()
            ),
        )
        .unwrap();
        assert!(rb.contains("src/beta.rs"), "got: {rb}");

        let fp_a1 = pool.active(&idx_a).unwrap().fingerprint;
        let fp_b1 = pool.active(&idx_b).unwrap().fingerprint;
        assert_ne!(fp_a1, 0);
        assert_ne!(fp_b1, 0);
        assert_ne!(fp_a1, fp_b1);

        let id_a1 = session.repo_identity(&key_a).unwrap().clone();
        let id_b1 = session.repo_identity(&key_b).unwrap().clone();
        assert_eq!(id_a1.repo_key, key_a);
        assert_eq!(id_a1.generation, crate::session::IndexGeneration(1));
        assert_eq!(id_a1.content_fingerprint, fp_a1);
        assert_eq!(id_b1.repo_key, key_b);
        assert_eq!(id_b1.generation, crate::session::IndexGeneration(1));
        assert_eq!(id_b1.content_fingerprint, fp_b1);

        // Mutate repo_a only -> repo_a identity bumps to gen 2 + new fingerprint; repo_b stays unchanged.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(repo_a.join("src/alpha2.rs"), "pub fn identity_alpha2_fn() -> u32 { 2 }\n").unwrap();
        rebuild_mcp_idx(&idx_a).unwrap();
        let ra2 = mcp_handle_line_pooled(
            &mut pool,
            &mut session,
            &idx_a,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"identity_alpha2_fn","repo":"{}"}}}}}}"#,
                repo_a.display()
            ),
        )
        .unwrap();
        assert!(ra2.contains("src/alpha2.rs"), "got: {ra2}");

        let fp_a2 = pool.active(&idx_a).unwrap().fingerprint;
        assert_ne!(fp_a2, fp_a1);
        let id_a2 = session.repo_identity(&key_a).unwrap();
        assert_eq!(id_a2.generation, crate::session::IndexGeneration(2));
        assert_eq!(id_a2.content_fingerprint, fp_a2);

        let id_b2 = session.repo_identity(&key_b).unwrap();
        assert_eq!(id_b2, &id_b1);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_managed_session_lifecycle_isolates_delta_and_seq() {
        let base = std::env::temp_dir().join(format!("zincos_mcp_managed_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("repo");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(
            repo.join("src/alpha.rs"),
            "pub fn managed_alpha_probe(x: u32) -> u32 {\n    x + 7\n}\n",
        )
        .unwrap();
        let idx = repo.join(".zincos/idx");
        fs::create_dir_all(idx.parent().unwrap()).unwrap();
        let inv = PathBuf::from(format!("{}.inv", idx.display()));
        let g = crate::scan::scan_dir_with_inv(&repo, Some(&inv));
        g.save(&idx).unwrap();

        let mut pool = RamPool::default();
        let mut mgr = SessionManager::default();
        let mut default_session = SessionState::new("managed-default");

        // tools/list advertises open/close/sid/ttl_secs and sid on loc/brief/ctx/extract.
        let parsed_tools = crate::json::parse(mcp_tools_list_json()).unwrap();
        let tools_arr = match parsed_tools.get("tools") {
            Some(crate::json::Value::Arr(a)) => a,
            other => panic!("expected tools array, got: {other:?}"),
        };
        for name in ["zincos_brief", "zincos_loc", "zincos_ctx", "zincos_extract"] {
            let tool_obj = tools_arr
                .iter()
                .find(|t| t.get("name").and_then(crate::json::Value::as_str) == Some(name))
                .unwrap_or_else(|| panic!("missing tool {name}"));
            assert!(
                tool_obj
                    .get("inputSchema")
                    .and_then(|s| s.get("properties"))
                    .and_then(|p| p.get("sid"))
                    .is_some(),
                "expected sid property on {name}"
            );
        }
        let sess_tool = tools_arr
            .iter()
            .find(|t| t.get("name").and_then(crate::json::Value::as_str) == Some("zincos_session"))
            .unwrap();
        let sess_props = sess_tool
            .get("inputSchema")
            .and_then(|s| s.get("properties"))
            .unwrap();
        assert!(sess_props.get("sid").is_some());
        assert!(sess_props.get("ttl_secs").is_some());

        // Validation errors for open/close.
        let bad_ttl = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open","ttl_secs":0}}}"#,
        )
        .unwrap();
        assert!(bad_ttl.contains("-32602"), "got: {bad_ttl}");

        let missing_close_sid = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"close"}}}"#,
        )
        .unwrap();
        assert!(missing_close_sid.contains("-32602"), "got: {missing_close_sid}");

        let zero_close_sid = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"close","sid":0}}}"#,
        )
        .unwrap();
        assert!(zero_close_sid.contains("-32602"), "got: {zero_close_sid}");

        // Open sid=1 (default TTL) and sid=2 (custom TTL).
        let open1 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
        )
        .unwrap();
        assert!(
            open1.contains("\"isError\":false")
                && open1.contains(&format!(
                    "sid=1 ttl_secs={} seq=0 active_sessions=1",
                    DEFAULT_SESSION_TTL_SECS
                )),
            "got: {open1}"
        );

        let open2 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open","ttl_secs":120}}}"#,
        )
        .unwrap();
        assert!(
            open2.contains("\"isError\":false")
                && open2.contains("sid=2 ttl_secs=120 seq=0 active_sessions=2"),
            "got: {open2}"
        );

        // sid=1 first delta loc -> full hit, seq=1; second delta loc -> cached, seq=2.
        let loc1_a = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"managed_alpha_probe","repo":"{}","delta":true,"sid":1}}}}}}"#,
                repo.display()
            ),
        )
        .unwrap();
        assert!(
            loc1_a.contains("\"isError\":false")
                && loc1_a.contains("src/alpha.rs")
                && !loc1_a.contains("1 cached"),
            "got: {loc1_a}"
        );

        let loc1_b = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"managed_alpha_probe","repo":"{}","delta":true,"sid":1}}}}}}"#,
                repo.display()
            ),
        )
        .unwrap();
        assert!(
            loc1_b.contains("\"isError\":false") && loc1_b.contains("1 cached"),
            "got: {loc1_b}"
        );

        // sid=2 has isolated delta ledger: first delta loc returns full result (not cached from sid=1).
        let loc2_a = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"managed_alpha_probe","repo":"{}","delta":true,"sid":2}}}}}}"#,
                repo.display()
            ),
        )
        .unwrap();
        assert!(
            loc2_a.contains("\"isError\":false")
                && loc2_a.contains("src/alpha.rs")
                && !loc2_a.contains("1 cached"),
            "got: {loc2_a}"
        );

        // brief, ctx, extract advance sid=2 seq on Ok, but not on Err.
        let brief2 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"managed_alpha_probe","repo":"{}","sid":2}}}}}}"#,
                repo.display()
            ),
        )
        .unwrap();
        assert!(brief2.contains("\"isError\":false"), "got: {brief2}");

        let ctx2 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"managed_alpha_probe","repo":"{}","sid":2}}}}}}"#,
                repo.display()
            ),
        )
        .unwrap();
        assert!(ctx2.contains("\"isError\":false"), "got: {ctx2}");

        let ext2_ok = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/alpha.rs:managed_alpha_probe","repo":"{}","sid":2}}}}}}"#,
                repo.display()
            ),
        )
        .unwrap();
        assert!(ext2_ok.contains("\"isError\":false"), "got: {ext2_ok}");

        let ext2_err = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/alpha.rs:missing_symbol_xyz","repo":"{}","sid":2}}}}}}"#,
                repo.display()
            ),
        )
        .unwrap();
        assert!(ext2_err.contains("\"isError\":true"), "got: {ext2_err}");

        // Status reports isolated seq per session.
        let st1 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"status","sid":1}}}"#,
        )
        .unwrap();
        assert!(st1.contains("\"isError\":false") && st1.contains("seq=2 "), "got: {st1}");

        let st2 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"status","sid":2}}}"#,
        )
        .unwrap();
        assert!(st2.contains("\"isError\":false") && st2.contains("seq=4 "), "got: {st2}");

        // Close sid=1 -> subsequent loc/status with sid=1 returns unknown session: 1.
        let close1 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":15,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"close","sid":1}}}"#,
        )
        .unwrap();
        assert!(close1.contains("\"isError\":false") && close1.contains("closed sid=1"), "got: {close1}");

        let loc1_after_close = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":16,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"managed_alpha_probe","repo":"{}","sid":1}}}}}}"#,
                repo.display()
            ),
        )
        .unwrap();
        assert!(
            loc1_after_close.contains("\"isError\":true")
                && loc1_after_close.contains("unknown session: 1"),
            "got: {loc1_after_close}"
        );

        let st1_after_close = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":17,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"status","sid":1}}}"#,
        )
        .unwrap();
        assert!(
            st1_after_close.contains("\"isError\":true")
                && st1_after_close.contains("unknown session: 1"),
            "got: {st1_after_close}"
        );

        // sid=2 and legacy calls without sid still succeed.
        let loc2_b = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":18,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"managed_alpha_probe","repo":"{}","delta":true,"sid":2}}}}}}"#,
                repo.display()
            ),
        )
        .unwrap();
        assert!(
            loc2_b.contains("\"isError\":false") && loc2_b.contains("1 cached"),
            "got: {loc2_b}"
        );

        let legacy_loc = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":19,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"managed_alpha_probe","repo":"{}","delta":true}}}}}}"#,
                repo.display()
            ),
        )
        .unwrap();
        assert!(
            legacy_loc.contains("\"isError\":false")
                && legacy_loc.contains("src/alpha.rs")
                && !legacy_loc.contains("1 cached"),
            "got: {legacy_loc}"
        );
        assert_eq!(default_session.next_seq.0, 0);

        // Re-opening after close issues sid=3 (never reuses 1).
        let open3 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":20,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
        )
        .unwrap();
        assert!(
            open3.contains("\"isError\":false")
                && open3.contains(&format!(
                    "sid=3 ttl_secs={} seq=0 active_sessions=2",
                    DEFAULT_SESSION_TTL_SECS
                )),
            "got: {open3}"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_zincos_extract_failure_commits_nothing_and_status_reports_accounted_bytes() {
        let base = std::env::temp_dir().join(format!(
            "zincos_mcp_extract_atomic_ledger_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join(".git/zincos")).unwrap();
        fs::create_dir_all(base.join("src")).unwrap();
        fs::write(
            base.join("src/lib.rs"),
            "pub fn valid_extract_target(x: usize) -> usize {\n    x + 1\n}\n",
        )
        .unwrap();

        let idx = base.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = None;
        let mut session = SessionState::new("extract-atomic-ledger");

        // Bad selector on an existing file (ok_count == 0) must not commit to session.ledger.
        let bad_sel = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/lib.rs:nonexistent_symbol","repo":"{}","delta":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(bad_sel.contains("\"isError\":true"), "got: {bad_sel}");
        assert_eq!(session.ledger.summary().entries, 0);
        assert_eq!(session.ledger.summary().accounted_bytes, 0);

        // Missing file (ok_count == 0) must not commit to session.ledger.
        let missing_file = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/missing.rs:foo","repo":"{}","delta":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(missing_file.contains("\"isError\":true"), "got: {missing_file}");
        assert_eq!(session.ledger.summary().entries, 0);
        assert_eq!(session.ledger.summary().accounted_bytes, 0);

        let status_before = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"status"}}}"#,
        )
        .unwrap();
        assert!(
            status_before.contains("accounted_bytes=0") && status_before.contains("evictions=0"),
            "got: {status_before}"
        );

        // Valid extract commits to session.ledger and status reports accounted_bytes > 0.
        let ok_extract = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/lib.rs:valid_extract_target","repo":"{}","delta":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(
            ok_extract.contains("\"isError\":false") && ok_extract.contains("x + 1"),
            "got: {ok_extract}"
        );
        let summary = session.ledger.summary();
        assert_eq!(summary.entries, 1);
        assert!(summary.accounted_bytes > 0);

        let status_after = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"status"}}}"#,
        )
        .unwrap();
        assert!(
            status_after.contains(&format!("accounted_bytes={}", summary.accounted_bytes))
                && status_after.contains(&format!("evictions={}", summary.evictions)),
            "got: {status_after}"
        );

        let _ = fs::remove_dir_all(&base);
    }

    fn parse_envelope_from_mcp(resp: &str) -> crate::json::Value {
        let top = crate::json::parse(resp).expect("valid mcp json");
        let res = top.get("result").expect("result field");
        assert_eq!(
            res.get("isError").and_then(|v| v.as_bool()),
            Some(false),
            "expected isError=false in {resp}"
        );
        let crate::json::Value::Arr(content) = res.get("content").expect("content array") else {
            panic!("expected content array");
        };
        let text = content[0]
            .get("text")
            .and_then(|v| v.as_str())
            .expect("text str");
        crate::json::parse(text).expect("valid envelope json")
    }

    #[test]
    fn mcp_context_delta_envelope_turns_resync_and_failed_extract() {

        let base = std::env::temp_dir().join(format!(
            "zincos_mcp_context_delta_envelope_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join(".git/zincos")).unwrap();
        fs::create_dir_all(base.join("src")).unwrap();
        fs::write(
            base.join("src/alpha.rs"),
            "pub fn alpha_delta_probe() -> usize {\n    42\n}\n",
        )
        .unwrap();
        fs::write(
            base.join("src/beta.rs"),
            "pub fn beta_delta_probe() -> usize {\n    alpha_delta_probe() + 1\n}\n",
        )
        .unwrap();

        let idx = base.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = None;
        let mut session = SessionState::new("envelope-test");

        // Verify tools/list exposes envelope, ack_seq, mode, scope on all 4 delta-capable tools.
        let list_raw = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            r#"{"jsonrpc":"2.0","id":0,"method":"tools/list"}"#,
        )
        .unwrap();
        let list_json = crate::json::parse(&list_raw).unwrap();
        let crate::json::Value::Arr(tools) = list_json
            .get("result")
            .and_then(|r| r.get("tools"))
            .expect("tools array")
        else {
            panic!("expected tools array");
        };
        for name in ["zincos_loc", "zincos_brief", "zincos_ctx", "zincos_extract"] {
            let tool_obj = tools
                .iter()
                .find(|t| t.get("name").and_then(|v| v.as_str()) == Some(name))
                .unwrap_or_else(|| panic!("missing tool {name}"));
            let props = tool_obj
                .get("inputSchema")
                .and_then(|s| s.get("properties"))
                .expect("properties");
            for prop in ["envelope", "ack_seq", "mode", "scope"] {
                assert!(
                    props.get(prop).is_some(),
                    "tool {name} missing property {prop}"
                );
            }
        }

        // Turn 1 (envelope: true) -> protocol_version:1, mode:"full", sequence:1, added:[...]
        let turn1_resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"alpha_delta_probe","repo":"{}","envelope":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env1 = parse_envelope_from_mcp(&turn1_resp);
        assert_eq!(
            env1.get("protocol_version").and_then(|v| v.as_usize()),
            Some(1)
        );
        assert_eq!(env1.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(env1.get("sequence").and_then(|v| v.as_usize()), Some(1));
        assert_eq!(
            env1.get("requires_resync").and_then(|v| v.as_bool()),
            Some(false)
        );
        let crate::json::Value::Arr(added1) = env1.get("added").expect("added") else {
            panic!("expected added array");
        };
        assert!(!added1.is_empty(), "expected non-empty added in {env1:?}");
        assert_eq!(session.next_seq.0, 1);

        // Turn 2 (envelope: true, ack_seq: 1) -> mode:"delta", added:[], unchanged_count > 0, sequence:2
        let turn2_resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"alpha_delta_probe","repo":"{}","envelope":true,"ack_seq":1}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env2 = parse_envelope_from_mcp(&turn2_resp);
        assert_eq!(env2.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(env2.get("sequence").and_then(|v| v.as_usize()), Some(2));
        assert_eq!(
            env2.get("requires_resync").and_then(|v| v.as_bool()),
            Some(false)
        );
        let crate::json::Value::Arr(added2) = env2.get("added").expect("added") else {
            panic!("expected added array");
        };
        assert!(added2.is_empty(), "expected empty added in {env2:?}");
        let unchanged2 = env2
            .get("unchanged_count")
            .and_then(|v| v.as_usize())
            .unwrap_or(0);
        assert!(unchanged2 > 0, "expected unchanged_count > 0 in {env2:?}");
        assert_eq!(session.next_seq.0, 2);

        // Turn 3 (replay/loss: ack_seq: 0 when next_seq == 2) -> mode:"full", requires_resync:true, sequence:3
        let turn3_resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"alpha_delta_probe","repo":"{}","envelope":true,"ack_seq":0}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env3 = parse_envelope_from_mcp(&turn3_resp);
        assert_eq!(env3.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(
            env3.get("requires_resync").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(env3.get("sequence").and_then(|v| v.as_usize()), Some(3));
        assert_eq!(session.next_seq.0, 3);

        // Turn 4 (failed tool call: zincos_extract on missing file with envelope: true) does NOT advance sequence.
        let failed_resp = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/missing.rs:nope","repo":"{}","envelope":true,"ack_seq":3}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(
            failed_resp.contains("\"isError\":true"),
            "got: {failed_resp}"
        );
        assert_eq!(session.next_seq.0, 3);

        // Verify brief, ctx, and extract also produce valid envelopes with scoped inputs and no double-seq advance in managed sessions.
        let mut pool = RamPool::default();
        let mut mgr = SessionManager::default();
        let mut default_session = SessionState::new("default-env");
        let open = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
        )
        .unwrap();
        assert!(open.contains("sid=1"));

        let brief_resp = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_delta_probe","repo":"{}","envelope":true,"sid":1,"scope":"task1"}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let brief_env = parse_envelope_from_mcp(&brief_resp);
        assert_eq!(brief_env.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(brief_env.get("sequence").and_then(|v| v.as_usize()), Some(1));
        assert_eq!(
            brief_env.get("scope").and_then(|v| v.as_str()),
            Some("task1")
        );

        let ctx_resp = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_ctx","arguments":{{"task":"alpha_delta_probe","repo":"{}","envelope":true,"ack_seq":1,"sid":1}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let ctx_env = parse_envelope_from_mcp(&ctx_resp);
        assert_eq!(ctx_env.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(ctx_env.get("sequence").and_then(|v| v.as_usize()), Some(2));
        let crate::json::Value::Arr(ctx_added) = ctx_env.get("added").expect("added") else {
            panic!("expected added array");
        };
        assert!(!ctx_added.is_empty(), "expected ctx added in {ctx_env:?}");

        let ext_resp = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/alpha.rs:alpha_delta_probe","repo":"{}","envelope":true,"ack_seq":2,"sid":1}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let ext_env = parse_envelope_from_mcp(&ext_resp);
        assert_eq!(ext_env.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(ext_env.get("sequence").and_then(|v| v.as_usize()), Some(3));
        let crate::json::Value::Arr(ext_added) = ext_env.get("added").expect("added") else {
            panic!("expected added array");
        };
        assert_eq!(ext_added.len(), 1);

        let ext_repeat = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/alpha.rs:alpha_delta_probe","repo":"{}","envelope":true,"ack_seq":3,"sid":1}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let ext_repeat_env = parse_envelope_from_mcp(&ext_repeat);
        assert_eq!(
            ext_repeat_env.get("sequence").and_then(|v| v.as_usize()),
            Some(4)
        );
        let crate::json::Value::Arr(ext_repeat_added) =
            ext_repeat_env.get("added").expect("added")
        else {
            panic!("expected added array");
        };
        assert!(ext_repeat_added.is_empty());
        assert_eq!(
            ext_repeat_env
                .get("unchanged_count")
                .and_then(|v| v.as_usize()),
            Some(1)
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_reload_generation_bump_forces_full_resync_even_with_valid_ack_seq() {
        let base = std::env::temp_dir().join(format!(
            "zincos_mcp_reload_resync_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join(".git/zincos")).unwrap();
        fs::create_dir_all(base.join("src")).unwrap();
        fs::write(
            base.join("src/alpha.rs"),
            "pub fn reload_alpha_probe(x: u32) -> u32 {\n    x + 1\n}\n",
        )
        .unwrap();
        let idx = base.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = None;
        let mut session = SessionState::new("reload-resync");

        let turn1 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"reload_alpha_probe","repo":"{}","envelope":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env1 = parse_envelope_from_mcp(&turn1);
        assert_eq!(env1.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(
            env1.get("requires_resync").and_then(|v| v.as_bool()),
            Some(false)
        );
        assert_eq!(env1.get("sequence").and_then(|v| v.as_usize()), Some(1));
        assert_eq!(env1.get("generation").and_then(|v| v.as_usize()), Some(1));

        let turn2 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"reload_alpha_probe","repo":"{}","envelope":true,"ack_seq":1}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env2 = parse_envelope_from_mcp(&turn2);
        assert_eq!(env2.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(
            env2.get("requires_resync").and_then(|v| v.as_bool()),
            Some(false)
        );
        assert_eq!(env2.get("sequence").and_then(|v| v.as_usize()), Some(2));

        // Rebuild index after adding a new file -> check_reload bumps generation and fingerprint.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(
            base.join("src/beta.rs"),
            "pub fn reload_beta_probe(x: u32) -> u32 {\n    x + 2\n}\n",
        )
        .unwrap();
        rebuild_mcp_idx(&idx).unwrap();

        // Even with valid ack_seq == 2, next envelope:true query emits mode:"full" and requires_resync:true.
        let turn3 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"reload_alpha_probe","repo":"{}","envelope":true,"ack_seq":2}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env3 = parse_envelope_from_mcp(&turn3);
        assert_eq!(env3.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(
            env3.get("requires_resync").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(env3.get("sequence").and_then(|v| v.as_usize()), Some(3));
        assert_eq!(env3.get("generation").and_then(|v| v.as_usize()), Some(2));

        // Subsequent query with ack_seq == 3 resumes normal delta mode.
        let turn4 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"reload_alpha_probe","repo":"{}","envelope":true,"ack_seq":3}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env4 = parse_envelope_from_mcp(&turn4);
        assert_eq!(env4.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(
            env4.get("requires_resync").and_then(|v| v.as_bool()),
            Some(false)
        );
        assert_eq!(env4.get("sequence").and_then(|v| v.as_usize()), Some(4));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_corrupt_bundle_reload_marks_resync_without_advancing_seq_and_recovers() {
        let base = std::env::temp_dir().join(format!(
            "zincos_mcp_corrupt_resync_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join(".git/zincos")).unwrap();
        fs::create_dir_all(base.join("src")).unwrap();
        fs::write(
            base.join("src/alpha.rs"),
            "pub fn corrupt_resync_probe(x: u32) -> u32 {\n    x + 3\n}\n",
        )
        .unwrap();
        let idx = base.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();
        let bnd = bundle_path_for(&idx);
        let orig_bnd = fs::read(&bnd).unwrap();
        let repo_key = repo_key_str(&base);

        let mut ram = None;
        let mut session = SessionState::new("corrupt-resync");

        let turn1 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"corrupt_resync_probe","repo":"{}","envelope":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env1 = parse_envelope_from_mcp(&turn1);
        assert_eq!(env1.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(env1.get("sequence").and_then(|v| v.as_usize()), Some(1));
        assert_eq!(session.next_seq.0, 1);

        // Corrupt .bnd on disk -> reload fails, marks resync required, does NOT advance sequence.
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&bnd, b"CORRUPT_ZBND1").unwrap();
        let failed = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"corrupt_resync_probe","repo":"{}","envelope":true,"ack_seq":1}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(failed.contains("\"isError\":true"), "got: {failed}");
        assert_eq!(session.next_seq.0, 1);
        assert!(session.is_resync_required(&repo_key));

        // Restore valid .bnd -> next envelope:true query emits requires_resync:true + mode:"full".
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&bnd, &orig_bnd).unwrap();
        let recovered = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"corrupt_resync_probe","repo":"{}","envelope":true,"ack_seq":1}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env3 = parse_envelope_from_mcp(&recovered);
        assert_eq!(env3.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(
            env3.get("requires_resync").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(env3.get("sequence").and_then(|v| v.as_usize()), Some(2));
        assert!(!session.is_resync_required(&repo_key));

        // Follow-up query with ack_seq == 2 returns to normal delta mode.
        let turn4 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"corrupt_resync_probe","repo":"{}","envelope":true,"ack_seq":2}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env4 = parse_envelope_from_mcp(&turn4);
        assert_eq!(env4.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(
            env4.get("requires_resync").and_then(|v| v.as_bool()),
            Some(false)
        );
        assert_eq!(env4.get("sequence").and_then(|v| v.as_usize()), Some(3));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_file_modification_and_deletion_invalidates_cached_evidence_deterministically() {
        let base = std::env::temp_dir().join(format!(
            "zincos_mcp_file_invalidation_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join(".git/zincos")).unwrap();
        fs::create_dir_all(base.join("src")).unwrap();
        let alpha_path = base.join("src/alpha.rs");
        fs::write(
            &alpha_path,
            "pub fn disk_inv_probe(x: u32) -> u32 {\n    x + 10\n}\n",
        )
        .unwrap();
        let idx = base.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut ram = None;
        let mut session = SessionState::new("file-invalidation");

        // Turn 1: initial full delivery.
        let turn1 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","envelope":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env1 = parse_envelope_from_mcp(&turn1);
        assert_eq!(env1.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(env1.get("sequence").and_then(|v| v.as_usize()), Some(1));

        // Turn 2: unchanged -> Cached.
        let turn2 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","envelope":true,"ack_seq":1}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env2 = parse_envelope_from_mcp(&turn2);
        assert_eq!(env2.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(
            env2.get("unchanged_count").and_then(|v| v.as_usize()),
            Some(1)
        );
        let crate::json::Value::Arr(upd2) = env2.get("updated").expect("updated") else {
            panic!("expected updated array");
        };
        assert!(upd2.is_empty());

        // Immediate modification on disk (potentially same-second) -> invalidates Cached via content_revision.
        fs::write(
            &alpha_path,
            "pub fn disk_inv_probe(x: u32) -> u32 {\n    x + 99\n}\n",
        )
        .unwrap();
        let turn3 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","envelope":true,"ack_seq":2}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env3 = parse_envelope_from_mcp(&turn3);
        assert_eq!(env3.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(
            env3.get("unchanged_count").and_then(|v| v.as_usize()),
            Some(0)
        );
        let crate::json::Value::Arr(upd3) = env3.get("updated").expect("updated") else {
            panic!("expected updated array");
        };
        assert_eq!(upd3.len(), 1);

        // Turn 4: re-cached after Turn 3 commit.
        let turn4 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","envelope":true,"ack_seq":3}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env4 = parse_envelope_from_mcp(&turn4);
        assert_eq!(
            env4.get("unchanged_count").and_then(|v| v.as_usize()),
            Some(1)
        );

        // Delete file on disk -> file_mtime_ns=None & file_content_revision=None -> never Cached.
        fs::remove_file(&alpha_path).unwrap();
        let turn5 = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","envelope":true,"ack_seq":4}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env5 = parse_envelope_from_mcp(&turn5);
        assert_eq!(env5.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(
            env5.get("unchanged_count").and_then(|v| v.as_usize()),
            Some(0)
        );
        let crate::json::Value::Arr(upd5) = env5.get("updated").expect("updated") else {
            panic!("expected updated array");
        };
        assert_eq!(upd5.len(), 1);

        // Text delta=true mode: prime -> cached -> delete -> stale (0 cached, 1 stale).
        fs::write(
            &alpha_path,
            "pub fn disk_inv_probe(x: u32) -> u32 {\n    x + 99\n}\n",
        )
        .unwrap();
        let text_prime = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","delta":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(text_prime.contains("1 new, 0 cached"), "got: {text_prime}");

        let text_cached = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","delta":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(text_cached.contains("0 new, 1 cached, 0 stale"), "got: {text_cached}");

        fs::remove_file(&alpha_path).unwrap();
        let text_deleted = mcp_handle_line(
            &mut ram,
            &mut session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"disk_inv_probe","repo":"{}","delta":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(text_deleted.contains("0 cached, 1 stale"), "got: {text_deleted}");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_session_metrics_are_aggregate_only_and_track_saturation() {
        let base = std::env::temp_dir().join(format!(
            "zincos_secret_metrics_repo_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join(".git/zincos")).unwrap();
        fs::create_dir_all(base.join("src")).unwrap();
        let secret_file = "src/confidential_vault.rs";
        let secret_sym = "ultra_secret_vault_token_991";
        fs::write(
            base.join(secret_file),
            format!("pub fn {secret_sym}(input: &str) -> bool {{\n    !input.is_empty()\n}}\n"),
        )
        .unwrap();
        let idx = base.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut pool = RamPool::default();
        let mut mgr = SessionManager::with_limits(crate::session::SessionLimits {
            max_sessions: 2,
            max_ledger_entries: 1,
            max_ledger_bytes: 16 * 1024,
            default_ttl_secs: 300,
        });
        let mut default_session = SessionState::new("metrics-default");

        let parse_metrics = |resp: &str| -> crate::json::Value {
            let outer = crate::json::parse(resp).expect("valid rpc json");
            let text = outer
                .get("result")
                .and_then(|r| r.get("content"))
                .and_then(|c| match c {
                    crate::json::Value::Arr(a) => a.first(),
                    _ => None,
                })
                .and_then(|item| item.get("text"))
                .and_then(crate::json::Value::as_str)
                .expect("metrics text payload");
            crate::json::parse(text).expect("metrics json")
        };

        // tools/list includes "metrics" in zincos_session action enum.
        let list = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        )
        .unwrap();
        assert!(list.contains(r#""metrics""#), "got: {list}");

        // Initial metrics reflect zero activity and configured limits.
        let m0_resp = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"metrics"}}}"#,
        )
        .unwrap();
        let m0 = parse_metrics(&m0_resp);
        assert_eq!(m0.get("active_sessions").and_then(|v| v.as_usize()), Some(0));
        assert_eq!(m0.get("total_opened").and_then(|v| v.as_usize()), Some(0));
        assert_eq!(m0.get("total_closed").and_then(|v| v.as_usize()), Some(0));
        assert_eq!(m0.get("total_queries").and_then(|v| v.as_usize()), Some(0));
        assert_eq!(m0.get("ram_pool_slots").and_then(|v| v.as_usize()), Some(0));
        assert_eq!(m0.get("max_sessions").and_then(|v| v.as_usize()), Some(2));
        assert_eq!(m0.get("max_ledger_entries").and_then(|v| v.as_usize()), Some(1));
        assert_eq!(m0.get("max_ledger_bytes").and_then(|v| v.as_usize()), Some(16 * 1024));
        assert_eq!(m0.get("default_ttl_secs").and_then(|v| v.as_usize()), Some(300));

        // Open sid=1 and sid=2.
        for (req_id, expected_active) in [(3, 1usize), (4, 2usize)] {
            let open_resp = mcp_handle_line_managed(
                &mut pool,
                &mut mgr,
                &mut default_session,
                &idx,
                &format!(
                    r#"{{"jsonrpc":"2.0","id":{req_id},"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"open"}}}}}}"#
                ),
            )
            .unwrap();
            assert!(
                open_resp.contains(&format!("active_sessions={expected_active}")),
                "got: {open_resp}"
            );
        }

        // Run sensitive queries on sid=1 and sid=2 (exceeding max_ledger_entries=1 on sid=1).
        let q1 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"{secret_sym}","repo":"{}","envelope":true,"sid":1}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(q1.contains("\"isError\":false"), "got: {q1}");

        let q2 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"{}/{secret_file}:{secret_sym}","envelope":true,"sid":1}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(q2.contains("\"isError\":false"), "got: {q2}");

        let q3 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"{secret_sym}","repo":"{}","envelope":true,"sid":2}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(q3.contains("\"isError\":false"), "got: {q3}");

        // Metrics reflect active sessions, queries, accounted bytes, ledger evictions, and pool slots,
        // without leaking any repo path, file name, or symbol name.
        let m1_resp = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"metrics"}}}"#,
        )
        .unwrap();
        let m1 = parse_metrics(&m1_resp);
        assert_eq!(m1.get("active_sessions").and_then(|v| v.as_usize()), Some(2));
        assert_eq!(m1.get("total_opened").and_then(|v| v.as_usize()), Some(2));
        assert_eq!(m1.get("total_closed").and_then(|v| v.as_usize()), Some(0));
        assert_eq!(m1.get("total_queries").and_then(|v| v.as_usize()), Some(3));
        assert!(
            m1.get("total_accounted_bytes")
                .and_then(|v| v.as_usize())
                .is_some_and(|b| b > 0),
            "expected positive total_accounted_bytes: {m1_resp}"
        );
        assert_eq!(
            m1.get("total_ledger_evictions").and_then(|v| v.as_usize()),
            Some(1)
        );
        assert_eq!(m1.get("ram_pool_slots").and_then(|v| v.as_usize()), Some(1));

        let repo_str = base.display().to_string();
        for forbidden in [
            repo_str.as_str(),
            "zincos_secret_metrics_repo",
            secret_file,
            "confidential_vault",
            secret_sym,
            "pub fn",
        ] {
            assert!(
                !m1_resp.contains(forbidden),
                "metrics response leaked sensitive token '{forbidden}': {m1_resp}"
            );
        }

        // Open sid=3 at max_sessions=2 -> evicts oldest active session; then close sid=3.
        let open3 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
        )
        .unwrap();
        assert!(open3.contains("sid=3"), "got: {open3}");

        let close3 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"close","sid":3}}}"#,
        )
        .unwrap();
        assert!(close3.contains("closed sid=3"), "got: {close3}");

        let m2_resp = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"metrics"}}}"#,
        )
        .unwrap();
        let m2 = parse_metrics(&m2_resp);
        assert_eq!(m2.get("active_sessions").and_then(|v| v.as_usize()), Some(1));
        assert_eq!(m2.get("total_opened").and_then(|v| v.as_usize()), Some(3));
        assert_eq!(m2.get("total_closed").and_then(|v| v.as_usize()), Some(1));
        assert_eq!(m2.get("total_evicted").and_then(|v| v.as_usize()), Some(1));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_stateful_end_to_end_lifecycle_and_stateless_compat() {
        let base = std::env::temp_dir().join(format!(
            "zincos_mcp_e2e_lifecycle_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join(".git/zincos")).unwrap();
        fs::create_dir_all(base.join("src")).unwrap();
        fs::write(
            base.join("src/alpha.rs"),
            "pub fn alpha_lifecycle_probe(x: usize) -> usize {\n    x + 7\n}\n",
        )
        .unwrap();
        fs::write(
            base.join("src/beta.rs"),
            "pub fn beta_lifecycle_caller() -> usize {\n    crate::alpha::alpha_lifecycle_probe(3)\n}\n",
        )
        .unwrap();

        let idx = base.join(".git/zincos/idx");
        rebuild_mcp_idx(&idx).unwrap();

        let mut pool = RamPool::default();
        let mut mgr = SessionManager::default();
        let mut default_session = SessionState::new("stateless-compat");

        // 1. Open explicit managed session.
        let open_resp = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
        )
        .unwrap();
        assert!(
            open_resp.contains("\"isError\":false")
                && open_resp.contains("sid=1")
                && open_resp.contains("seq=0"),
            "got: {open_resp}"
        );

        // 2. zincos_brief(sid: 1, envelope: true, mode: "full") -> sequence 1, mode "full".
        let brief_full = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_lifecycle_probe","repo":"{}","sid":1,"envelope":true,"mode":"full"}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env1 = parse_envelope_from_mcp(&brief_full);
        assert_eq!(env1.get("protocol_version").and_then(|v| v.as_usize()), Some(1));
        assert_eq!(env1.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(env1.get("sequence").and_then(|v| v.as_usize()), Some(1));
        assert_eq!(env1.get("requires_resync").and_then(|v| v.as_bool()), Some(false));
        let crate::json::Value::Arr(added1) = env1.get("added").expect("added") else {
            panic!("expected added array");
        };
        assert!(!added1.is_empty(), "expected non-empty added in {env1:?}");

        // 3. zincos_brief(sid: 1, envelope: true, mode: "delta", ack_seq: 1) -> delta, unchanged_count > 0.
        let brief_delta = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_lifecycle_probe","repo":"{}","sid":1,"envelope":true,"mode":"delta","ack_seq":1}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env2 = parse_envelope_from_mcp(&brief_delta);
        assert_eq!(env2.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(env2.get("sequence").and_then(|v| v.as_usize()), Some(2));
        assert_eq!(env2.get("requires_resync").and_then(|v| v.as_bool()), Some(false));
        let crate::json::Value::Arr(added2) = env2.get("added").expect("added") else {
            panic!("expected added array");
        };
        assert!(added2.is_empty(), "expected empty added on delta repeat: {env2:?}");
        assert!(
            env2.get("unchanged_count")
                .and_then(|v| v.as_usize())
                .is_some_and(|c| c > 0),
            "expected positive unchanged_count in {env2:?}"
        );

        // 4. Stale ack_seq: 0 triggers resync (requires_resync: true, mode: "full").
        let brief_resync = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_lifecycle_probe","repo":"{}","sid":1,"envelope":true,"mode":"delta","ack_seq":0}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env3 = parse_envelope_from_mcp(&brief_resync);
        assert_eq!(env3.get("requires_resync").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(env3.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(env3.get("sequence").and_then(|v| v.as_usize()), Some(3));
        let crate::json::Value::Arr(added3) = env3.get("added").expect("added") else {
            panic!("expected added array");
        };
        assert!(!added3.is_empty(), "expected full payload on resync in {env3:?}");

        // 5. Concurrent stateless call (no sid, no envelope) succeeds unchanged.
        let stateless_before = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_lifecycle_probe","repo":"{}"}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(
            stateless_before.contains("\"isError\":false")
                && stateless_before.contains("LOC:")
                && !stateless_before.contains("protocol_version"),
            "got: {stateless_before}"
        );
        assert_eq!(default_session.next_seq.0, 0);

        // 6. zincos_session metrics reports session activity before close.
        let metrics_resp = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"metrics"}}}"#,
        )
        .unwrap();
        let metrics = parse_envelope_from_mcp(&metrics_resp);
        assert_eq!(metrics.get("active_sessions").and_then(|v| v.as_usize()), Some(1));
        assert_eq!(metrics.get("total_opened").and_then(|v| v.as_usize()), Some(1));
        assert_eq!(metrics.get("total_closed").and_then(|v| v.as_usize()), Some(0));
        assert_eq!(metrics.get("total_queries").and_then(|v| v.as_usize()), Some(3));
        assert_eq!(metrics.get("ram_pool_slots").and_then(|v| v.as_usize()), Some(1));

        // 7. Close sid=1 -> subsequent call with sid=1 returns "unknown session".
        let close_resp = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"close","sid":1}}}"#,
        )
        .unwrap();
        assert!(
            close_resp.contains("\"isError\":false") && close_resp.contains("closed sid=1"),
            "got: {close_resp}"
        );

        let after_close = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_lifecycle_probe","repo":"{}","sid":1,"envelope":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(
            after_close.contains("\"isError\":true") && after_close.contains("unknown session"),
            "got: {after_close}"
        );

        // 8. Stateless call still succeeds unchanged after managed session closes.
        let stateless_after = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_brief","arguments":{{"query":"alpha_lifecycle_probe","repo":"{}"}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(
            stateless_after.contains("\"isError\":false")
                && stateless_after.contains("LOC:")
                && !stateless_after.contains("protocol_version"),
            "got: {stateless_after}"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn gate2_adversarial_auto_rebuild_failure_and_ack_variants() {
        let base = std::env::temp_dir().join(format!(
            "zincos_gate2_adv_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join(".zincos")).unwrap();
        fs::create_dir_all(base.join("src")).unwrap();
        fs::write(
            base.join("src/alpha.rs"),
            "pub fn gate2_alpha_probe(x: usize) -> usize {\n    x + 11\n}\n",
        )
        .unwrap();

        // Build valid index under .zincos/idx WITHOUT .git so rebuild_mcp_idx fails.
        let idx = base.join(".zincos/idx");
        let inv = PathBuf::from(format!("{}.inv", idx.display()));
        let g = crate::scan::scan_dir_with_inv(&base, Some(&inv));
        g.save(&idx).unwrap();
        let hist = PathBuf::from(format!("{}.hist", idx.display()));
        crate::intel::build_hist_index(&base, &hist);
        write_bundle(&idx).unwrap();
        assert!(!base.join(".git").exists());

        let mut pool = RamPool::default();
        let mut mgr = SessionManager::default();
        let mut default_session = SessionState::new("gate2-stateless");

        // 1. Load valid RamIndex via valid query, then trigger 0hit auto-rebuild failure.
        let valid_resp1 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}"}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(
            valid_resp1.contains("\"isError\":false") && valid_resp1.contains("src/alpha.rs"),
            "got: {valid_resp1}"
        );
        let (orig_gen, orig_fp) = {
            let r = pool.active(&idx).expect("RamIndex should be loaded");
            (r.generation, r.fingerprint)
        };
        assert!(orig_gen >= 1);

        // 0hit query invokes rebuild_mcp_idx, which fails because .git does not exist.
        let miss_resp = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"zzzzqqqqnonexistent","repo":"{}"}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(
            miss_resp.contains("\"isError\":false") && miss_resp.contains("0hit"),
            "got: {miss_resp}"
        );

        let after_fail = pool
            .active(&idx)
            .expect("RamIndex snapshot must be preserved on rebuild failure");
        assert_eq!(after_fail.generation, orig_gen);
        assert_eq!(after_fail.fingerprint, orig_fp);

        // Subsequent valid query still succeeds using the preserved snapshot.
        let valid_resp2 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}"}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        assert!(
            valid_resp2.contains("\"isError\":false") && valid_resp2.contains("src/alpha.rs"),
            "got: {valid_resp2}"
        );

        // 2. ACK absent / delayed / future / replay in MCP envelope: true.
        let open_resp = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}"#,
        )
        .unwrap();
        assert!(
            open_resp.contains("\"isError\":false") && open_resp.contains("sid=1"),
            "got: {open_resp}"
        );

        // Turn 1: initial full delivery -> sequence: 1
        let turn1 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}","sid":1,"envelope":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env1 = parse_envelope_from_mcp(&turn1);
        assert_eq!(env1.get("sequence").and_then(|v| v.as_usize()), Some(1));
        assert_eq!(env1.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(env1.get("requires_resync").and_then(|v| v.as_bool()), Some(false));

        // Turn 2: valid ack_seq: 1 -> sequence: 2, mode: "delta"
        let turn2 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}","sid":1,"envelope":true,"ack_seq":1}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env2 = parse_envelope_from_mcp(&turn2);
        assert_eq!(env2.get("sequence").and_then(|v| v.as_usize()), Some(2));
        assert_eq!(env2.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(env2.get("requires_resync").and_then(|v| v.as_bool()), Some(false));

        // Turn 3: absent ack_seq -> requires_resync: true, mode: "full", sequence: 3
        let turn3 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}","sid":1,"envelope":true}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env3 = parse_envelope_from_mcp(&turn3);
        assert_eq!(env3.get("requires_resync").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(env3.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(env3.get("sequence").and_then(|v| v.as_usize()), Some(3));

        // Turn 4: future ack_seq: 99 -> requires_resync: true, mode: "full", sequence: 4
        let turn4 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}","sid":1,"envelope":true,"ack_seq":99}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env4 = parse_envelope_from_mcp(&turn4);
        assert_eq!(env4.get("requires_resync").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(env4.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(env4.get("sequence").and_then(|v| v.as_usize()), Some(4));

        // Turn 5: delayed/replay ack_seq: 3 -> requires_resync: true, mode: "full", sequence: 5
        let turn5 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}","sid":1,"envelope":true,"ack_seq":3}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env5 = parse_envelope_from_mcp(&turn5);
        assert_eq!(env5.get("requires_resync").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(env5.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(env5.get("sequence").and_then(|v| v.as_usize()), Some(5));

        // Turn 6: valid ack_seq: 5 -> requires_resync: false, mode: "delta", sequence: 6
        let turn6 = mcp_handle_line_managed(
            &mut pool,
            &mut mgr,
            &mut default_session,
            &idx,
            &format!(
                r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_loc","arguments":{{"query":"gate2_alpha_probe","repo":"{}","sid":1,"envelope":true,"ack_seq":5}}}}}}"#,
                base.display()
            ),
        )
        .unwrap();
        let env6 = parse_envelope_from_mcp(&turn6);
        assert_eq!(env6.get("requires_resync").and_then(|v| v.as_bool()), Some(false));
        assert_eq!(env6.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(env6.get("sequence").and_then(|v| v.as_usize()), Some(6));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_grep_supports_regex_paths_glob_context_and_no_trunc() {
        let base = std::env::temp_dir().join(format!("zincos_mcp_grep_v16_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("a")).unwrap();
        fs::create_dir_all(base.join("b")).unwrap();
        let long_line = format!("pub fn match_42_target() {{ /* {} */ }}\n", "x".repeat(160));
        fs::write(base.join("a/one.rs"), format!("// pre\n{long_line}// post\n")).unwrap();
        fs::write(base.join("b/two.rs"), "pub fn match_99_target() {}\n").unwrap();
        fs::write(base.join("b/skip.txt"), "match_77_target\n").unwrap();

        let idx = base.join(".zincos/idx");
        let mut pool = RamPool::default();
        let mut mgr = SessionManager::default();
        let mut sess = SessionState::new("mcp-grep-test");
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"match_\\d+_target","paths":["{}","{}"],"regex":true,"glob":"*.rs","context":1,"no_trunc":true}}}}}}"#,
            base.join("a").display(),
            base.join("b").display()
        );
        let resp = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req).unwrap();
        assert!(resp.contains("a/one.rs"), "missing repo-relative prefix a/one.rs: {resp}");
        assert!(resp.contains("b/two.rs"), "missing repo-relative prefix b/two.rs: {resp}");
        assert!(resp.contains("match_42_target"), "missing a/one.rs hit: {resp}");
        assert!(resp.contains("match_99_target"), "missing b/two.rs hit: {resp}");
        assert!(!resp.contains("match_77_target"), "glob *.rs should exclude skip.txt: {resp}");
        assert!(resp.contains("// pre"), "context=1 missing before-line: {resp}");
        assert!(resp.contains(&"x".repeat(150)), "no_trunc must preserve >120 char line: {resp}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn mcp_r01_find_and_grep_repo_relative_roundtrip_and_root_escape() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let parent = std::env::temp_dir().join(format!("zincos_mcp_r01_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&parent);
        let repo = parent.join("repo");
        let outside = parent.join("outside");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("Core/Inc")).unwrap();
        fs::create_dir_all(repo.join("Drivers/Src")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(repo.join("Core/Inc/bmp280.h"), "int bmp280_init(void);\n").unwrap();
        fs::write(repo.join("Drivers/Src/spi.c"), "int HAL_SPI_Transmit(void) { return 0; }\n").unwrap();
        fs::write(outside.join("leak.c"), "int HAL_SPI_Transmit(void) { return 1; }\n").unwrap();

        let idx = parent.join(".zincos/idx"); // simulate server started outside `repo`
        let mut pool = RamPool::default();
        let mut mgr = SessionManager::default();
        let mut sess = SessionState::new("mcp-r01");

        // 1. zincos_find on subdir returns Core/Inc/bmp280.h
        let req_find = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_find","arguments":{{"pattern":".h","path":"{}"}}}}}}"#,
            repo.join("Core").display()
        );
        let resp_find = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_find).unwrap();
        assert!(resp_find.contains("Core/Inc/bmp280.h"), "got: {resp_find}");

        // 2. Round-trip emitted path directly into zincos_sig with explicit repo
        let req_sig = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_sig","arguments":{{"path":"Core/Inc/bmp280.h","repo":"{}"}}}}}}"#,
            repo.display()
        );
        let resp_sig = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_sig).unwrap();
        assert!(resp_sig.contains("bmp280_init"), "round-trip sig failed: {resp_sig}");

        // 3. zincos_grep with multiple subdirs preserves prefixes
        let req_grep = format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"bmp280_init|HAL_SPI_Transmit","paths":["{}","{}"]}}}}}}"#,
            repo.join("Core").display(),
            repo.join("Drivers").display()
        );
        let resp_grep = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_grep).unwrap();
        assert!(resp_grep.contains("Core/Inc/bmp280.h"), "got: {resp_grep}");
        assert!(resp_grep.contains("Drivers/Src/spi.c"), "got: {resp_grep}");

        // 4. Root mismatch / escape rejected cleanly
        let req_escape = format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"HAL_SPI_Transmit","path":"../outside","repo":"{}"}}}}}}"#,
            repo.display()
        );
        let resp_escape = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_escape).unwrap();
        assert!(resp_escape.contains("escapes repository root") && resp_escape.contains("\"isError\":true"), "got: {resp_escape}");

        let _ = fs::remove_dir_all(&parent);
    }

    #[test]
    fn mcp_r02_r03_extract_qualified_and_ambiguous_symbols() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let repo = std::env::temp_dir().join(format!("zincos_mcp_r02_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&repo);
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::write(
            repo.join("src/player.rs"),
            "pub struct A;\nimpl A { pub fn new() -> Self { Self } }\n\
             pub struct MpvPlayer;\nimpl MpvPlayer { pub fn new() -> Self { Self } }\n",
        )
        .unwrap();

        let idx = repo.join(".git/zincos/idx");
        let mut pool = RamPool::default();
        let mut mgr = SessionManager::default();
        let mut sess = SessionState::new("mcp-r02");

        // 1. Qualified Rust symbol via MCP zincos_extract
        let req_q = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/player.rs:MpvPlayer::new","repo":"{}"}}}}}}"#,
            repo.display()
        );
        let resp_q = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_q).unwrap();
        assert!(resp_q.contains("MpvPlayer::new") && !resp_q.contains("\"isError\":true"), "got: {resp_q}");

        // 2. Ambiguous unqualified symbol returns explicit ambiguity error with candidates
        let req_amb = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/player.rs:new","repo":"{}"}}}}}}"#,
            repo.display()
        );
        let resp_amb = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_amb).unwrap();
        assert!(
            resp_amb.contains("ambiguous symbol 'new'")
                && resp_amb.contains("A::new")
                && resp_amb.contains("MpvPlayer::new")
                && resp_amb.contains("\"isError\":true"),
            "got: {resp_amb}"
        );

        // 3. Disambiguation via #2 succeeds
        let req_occ = format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_extract","arguments":{{"spec":"src/player.rs:new#2","repo":"{}"}}}}}}"#,
            repo.display()
        );
        let resp_occ = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_occ).unwrap();
        assert!(resp_occ.contains("MpvPlayer::new") && !resp_occ.contains("\"isError\":true"), "got: {resp_occ}");

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn mcp_r07_r08_schemas_expose_repo_files_only_count() {
        let parsed = crate::json::parse(mcp_tools_list_json()).expect("tools/list must be valid JSON");
        let tools = parsed
            .get("tools")
            .and_then(|v| match v {
                crate::json::Value::Arr(a) => Some(a),
                _ => None,
            })
            .expect("tools array");
        let find_props = |tool_name: &str| {
            tools
                .iter()
                .find(|t| t.get("name").and_then(|n| n.as_str()) == Some(tool_name))
                .and_then(|t| t.get("inputSchema"))
                .and_then(|s| s.get("properties"))
                .expect(tool_name)
        };
        for name in ["zincos_sig", "zincos_anchor", "zincos_find", "zincos_grep"] {
            let props = find_props(name);
            assert!(props.get("repo").is_some(), "{name} schema missing 'repo'");
            assert!(props.get("sid").is_some(), "{name} schema missing 'sid'");
        }
        let grep_props = find_props("zincos_grep");
        assert!(grep_props.get("files_only").is_some(), "zincos_grep schema missing 'files_only'");
        assert!(grep_props.get("count").is_some(), "zincos_grep schema missing 'count'");
        let find_props_obj = find_props("zincos_find");
        assert!(find_props_obj.get("paths").is_some(), "zincos_find schema missing 'paths'");
    }

    #[test]
    fn mcp_r07_r08_dual_repo_homonymous_parity_and_precedence() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let parent = std::env::temp_dir().join(format!("zincos_mcp_r07_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&parent);
        let repo_a = parent.join("repo_a");
        let repo_b = parent.join("repo_b");
        fs::create_dir_all(repo_a.join(".git")).unwrap();
        fs::create_dir_all(repo_a.join("src")).unwrap();
        fs::create_dir_all(repo_b.join(".git")).unwrap();
        fs::create_dir_all(repo_b.join("src")).unwrap();

        fs::write(
            repo_a.join("src/app.rs"),
            "pub fn run() -> &'static str {\n    \"TOKEN_SHARED FROM_REPO_A\"\n}\n",
        )
        .unwrap();
        fs::write(
            repo_b.join("src/app.rs"),
            "pub fn run() -> &'static str {\n    let x = \"TOKEN_SHARED\";\n    \"TOKEN_SHARED FROM_REPO_B\"\n}\n",
        )
        .unwrap();

        // Helper to extract MCP result text content
        let extract_text = |resp: &str| -> String {
            let v = crate::json::parse(resp).expect("valid mcp json");
            v.get("result")
                .and_then(|r| r.get("content"))
                .and_then(|c| match c {
                    crate::json::Value::Arr(a) => a.first(),
                    _ => None,
                })
                .and_then(|item| item.get("text"))
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string()
        };

        let idx = parent.join(".zincos/idx"); // server started in parent workspace containing 2 git repos
        let mut pool = RamPool::default();
        let mut mgr = SessionManager::default();
        let mut sess = SessionState::new("mcp-r07-parent");

        // 1. Without explicit repo or bound session, parent workspace MUST return explicit error (never pick wrong repo)
        for (tool, args_json) in [
            ("zincos_grep", r#"{"pattern":"TOKEN_SHARED","path":"src"}"#),
            ("zincos_find", r#"{"pattern":".rs","path":"src"}"#),
            ("zincos_sig", r#"{"path":"src/app.rs"}"#),
            ("zincos_anchor", r#"{"target":"src/app.rs:run"}"#),
        ] {
            let req = format!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{tool}","arguments":{args_json}}}}}"#
            );
            let resp = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req).unwrap();
            assert!(
                resp.contains("missing repository context") && resp.contains("\"isError\":true"),
                "{tool} should fail without repo in parent workspace: {resp}"
            );
        }

        // 2. Explicit repo_a vs repo_b: CLI <-> MCP exact parity for grep (normal, files_only, count), find, sig, anchor
        let req_grep_a = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"TOKEN_SHARED","path":"src","repo":"{}"}}}}}}"#,
            repo_a.display()
        );
        let mcp_grep_a = extract_text(&mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_grep_a).unwrap());
        let cli_grep_a = tools::cmd_grep_in_repo(&repo_a, &repo_a, "TOKEN_SHARED", &[PathBuf::from("src")], &tools::GrepOpts::default()).unwrap().out;
        assert_eq!(mcp_grep_a, cli_grep_a, "CLI/MCP grep mismatch for repo_a");
        assert!(mcp_grep_a.contains("FROM_REPO_A") && !mcp_grep_a.contains("FROM_REPO_B"));

        // files_only (-l) parity (literal & regex)
        let req_l = format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"TOKEN_SHARED","path":"src","files_only":true,"repo":"{}"}}}}}}"#,
            repo_b.display()
        );
        let mcp_l = extract_text(&mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_l).unwrap());
        let cli_l = tools::cmd_grep_in_repo(&repo_b, &repo_b, "TOKEN_SHARED", &[PathBuf::from("src")], &tools::GrepOpts { files_only: true, ..Default::default() }).unwrap().out;
        assert_eq!(mcp_l, cli_l, "CLI/MCP files_only mismatch");
        assert!(mcp_l.starts_with("src/app.rs\n-- 2 hits"));

        // count (-c) parity
        let req_c = format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"TOKEN_SHARED","path":"src","count":true,"repo":"{}"}}}}}}"#,
            repo_b.display()
        );
        let mcp_c = extract_text(&mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_c).unwrap());
        let cli_c = tools::cmd_grep_in_repo(&repo_b, &repo_b, "TOKEN_SHARED", &[PathBuf::from("src")], &tools::GrepOpts { count_only: true, ..Default::default() }).unwrap().out;
        assert_eq!(mcp_c, cli_c, "CLI/MCP count mismatch");
        assert!(mcp_c.contains("src/app.rs: 2"));

        // files_only && count mutually exclusive -> -32602 error
        let req_bad_combo = format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"TOKEN_SHARED","files_only":true,"count":true,"repo":"{}"}}}}}}"#,
            repo_a.display()
        );
        let resp_bad = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_bad_combo).unwrap();
        assert!(resp_bad.contains("-32602") && resp_bad.contains("mutually exclusive"), "got: {resp_bad}");

        // find parity
        let req_find_b = format!(
            r#"{{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{{"name":"zincos_find","arguments":{{"pattern":".rs","path":"src","repo":"{}"}}}}}}"#,
            repo_b.display()
        );
        let mcp_find_b = extract_text(&mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_find_b).unwrap());
        let cli_find_b = tools::cmd_find_in_repo(&repo_b, &repo_b, ".rs", &[PathBuf::from("src")]).unwrap().out;
        assert_eq!(mcp_find_b, cli_find_b, "CLI/MCP find mismatch");

        // sig parity + isolation across homonymous files in repo_a vs repo_b
        let req_sig_a = format!(
            r#"{{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{{"name":"zincos_sig","arguments":{{"path":"src/app.rs","repo":"{}"}}}}}}"#,
            repo_a.display()
        );
        let req_sig_b = format!(
            r#"{{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{{"name":"zincos_sig","arguments":{{"path":"src/app.rs","repo":"{}"}}}}}}"#,
            repo_b.display()
        );
        let mcp_sig_a = extract_text(&mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_sig_a).unwrap());
        let mcp_sig_b = extract_text(&mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_sig_b).unwrap());
        assert!(mcp_sig_a.starts_with("src/app.rs 3L [sig]\n"), "got:\n{mcp_sig_a}");
        assert!(mcp_sig_b.starts_with("src/app.rs 4L [sig]\n"), "got:\n{mcp_sig_b}");

        // anchor parity + repo isolation
        let req_anch_b = format!(
            r#"{{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{{"name":"zincos_anchor","arguments":{{"target":"src/app.rs:run","repo":"{}"}}}}}}"#,
            repo_b.display()
        );
        let mcp_anch_b = extract_text(&mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_anch_b).unwrap());
        assert!(mcp_anch_b.starts_with("src/app.rs#1-1 [unique]\n"), "got:\n{mcp_anch_b}");

        // 3. Session precedence: open session bound to repo_a, verify fallback to session, then explicit repo_b overrides session
        let req_open = format!(
            r#"{{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{{"name":"zincos_session","arguments":{{"action":"open","repo":"{}"}}}}}}"#,
            repo_a.display()
        );
        let open_txt = extract_text(&mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_open).unwrap());
        let sid_val: u64 = open_txt
            .split_whitespace()
            .find_map(|tok| tok.strip_prefix("sid="))
            .unwrap()
            .parse()
            .unwrap();

        let req_sess_grep = format!(
            r#"{{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"TOKEN_SHARED","path":"src","sid":{sid_val}}}}}}}"#
        );
        let txt_sess = extract_text(&mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_sess_grep).unwrap());
        assert!(txt_sess.contains("FROM_REPO_A") && !txt_sess.contains("FROM_REPO_B"), "session repo_a failed: {txt_sess}");

        let req_override = format!(
            r#"{{"jsonrpc":"2.0","id":12,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"TOKEN_SHARED","path":"src","sid":{sid_val},"repo":"{}"}}}}}}"#,
            repo_b.display()
        );
        let txt_override = extract_text(&mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_override).unwrap());
        assert!(txt_override.contains("FROM_REPO_B") && !txt_override.contains("FROM_REPO_A"), "explicit repo must override session: {txt_override}");

        // 4. Cross-repo escape rejected in sig & anchor
        let req_sig_esc = format!(
            r#"{{"jsonrpc":"2.0","id":13,"method":"tools/call","params":{{"name":"zincos_sig","arguments":{{"path":"../repo_b/src/app.rs","repo":"{}"}}}}}}"#,
            repo_a.display()
        );
        let resp_sig_esc = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_sig_esc).unwrap();
        assert!(resp_sig_esc.contains("escapes repository root") && resp_sig_esc.contains("\"isError\":true"), "got: {resp_sig_esc}");

        let req_anch_esc = format!(
            r#"{{"jsonrpc":"2.0","id":14,"method":"tools/call","params":{{"name":"zincos_anchor","arguments":{{"target":"../repo_b/src/app.rs:run","repo":"{}"}}}}}}"#,
            repo_a.display()
        );
        let resp_anch_esc = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_anch_esc).unwrap();
        assert!(resp_anch_esc.contains("escapes repository root") && resp_anch_esc.contains("\"isError\":true"), "got: {resp_anch_esc}");

        let _ = fs::remove_dir_all(&parent);
    }

    #[test]
    fn mcp_r06_r09_hidden_and_regex_grouping_parity() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let repo = std::env::temp_dir().join(format!("zincos_mcp_r06_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&repo);
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        fs::create_dir_all(repo.join(".custom_hidden")).unwrap();
        fs::create_dir_all(repo.join("Core/Src")).unwrap();

        fs::write(repo.join(".github/workflows/ci.yml"), "run: pytest\n").unwrap();
        fs::write(repo.join(".custom_hidden/cfg.yml"), "run: pytest\n").unwrap();
        fs::write(repo.join(".env"), "SECRET=pytest\n").unwrap();
        fs::write(repo.join("Core/Src/init.c"), "void BMP280_Init(void) {}\nvoid HAL_Init(void) {}\n").unwrap();

        let idx = repo.join(".git/zincos/idx");
        let mut pool = RamPool::default();
        let mut mgr = SessionManager::default();
        let mut sess = SessionState::new("mcp-r06-r09");

        // 1. Default MCP grep finds .github/workflows/ci.yml, excludes .custom_hidden and .env
        let req_def = format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"pytest","repo":"{}"}}}}}}"#,
            repo.display()
        );
        let resp_def = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_def).unwrap();
        assert!(resp_def.contains(".github/workflows/ci.yml"), "got: {resp_def}");
        assert!(!resp_def.contains(".custom_hidden") && !resp_def.contains(".env"), "got: {resp_def}");

        // 2. hidden: true finds .custom_hidden/cfg.yml while still excluding .env
        let req_hid = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"pytest","hidden":true,"repo":"{}"}}}}}}"#,
            repo.display()
        );
        let resp_hid = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_hid).unwrap();
        assert!(resp_hid.contains(".custom_hidden/cfg.yml"), "got: {resp_hid}");
        assert!(!resp_hid.contains(".env"), "secret .env leaked: {resp_hid}");

        // 3. Regex grouping (BMP280|HAL)_Init works via MCP
        let req_rx = format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"(BMP280|HAL)_Init","regex":true,"repo":"{}"}}}}}}"#,
            repo.display()
        );
        let resp_rx = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_rx).unwrap();
        assert!(resp_rx.contains("BMP280_Init") && resp_rx.contains("HAL_Init"), "got: {resp_rx}");

        // 4. Invalid regex returns explicit error via MCP
        let req_bad_rx = format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"zincos_grep","arguments":{{"pattern":"(unclosed","regex":true,"repo":"{}"}}}}}}"#,
            repo.display()
        );
        let resp_bad_rx = mcp_handle_line_managed(&mut pool, &mut mgr, &mut sess, &idx, &req_bad_rx).unwrap();
        assert!(resp_bad_rx.contains("unclosed group") && resp_bad_rx.contains("\"isError\":true"), "got: {resp_bad_rx}");

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn mcp_ensure_idx_auto_upgrades_legacy_index_without_bnd() {
        let base = std::env::temp_dir().join(format!("zincos_legacy_upgrade_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join(".git/zincos")).unwrap();
        fs::create_dir_all(base.join("src")).unwrap();
        fs::write(base.join("src/engine.rs"), "pub fn legacy_upgrade_probe() -> u32 { 7 }\n").unwrap();
        let idx = base.join(".git/zincos/idx");
        // Simulate legacy pre-ZINV3 index without .bnd
        fs::write(&idx, b"Z2C\0LEGACY").unwrap();
        fs::write(base.join(".git/zincos/idx.inv"), b"ZINV2_OLD").unwrap();

        ensure_mcp_idx(&idx).unwrap();
        assert!(bundle_path_for(&idx).is_file(), "must build ZBND1 bundle on legacy upgrade");
        let mut ram = RamIndex::load(&idx).unwrap();
        let out = ram.loc("legacy_upgrade_probe", 5, true, false).unwrap();
        assert!(out.contains("src/engine.rs"), "got: {out}");
        let _ = fs::remove_dir_all(&base);
    }
}
