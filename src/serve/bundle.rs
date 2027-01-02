use crate::graph::FxHashMap;
use crate::tools::{self, LocOpts};
use std::fs;
#[cfg(unix)]
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const BND_MAGIC: &[u8; 6] = b"ZBND1\0";
const BND_VER: u16 = 1;
const BND_HDR: usize = 40;

pub fn bundle_path_for(idx_path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.bnd", idx_path.display()))
}

#[cfg(unix)]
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
    Mmap {
        ptr: *mut u8,
        len: usize,
    },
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
    pub(super) idx_path: PathBuf,
    pub(super) bnd_path: PathBuf,
    pub(super) mtime: Option<SystemTime>,
    pub(super) bundle: Option<(MappedBuf, BundleSpans)>,
    pub(super) ram_fg: Option<crate::graph::OwnedFastLoc>,
    pub(super) ram_inv: Option<crate::intel::FlatInv3>,
    pub(super) ram_scratch: Option<tools::RamScratch>,
    pub(super) idx_fallback: Vec<u8>,
    pub(super) inv_fallback: Vec<u8>,
    pub(super) ninv_fallback: Vec<u8>,
    pub(super) hist_fallback: String,
    pub(super) cache: FxHashMap<String, String>,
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
        let norm_idx = crate::security::normalize_path_key(idx_path);
        let mut s = Self {
            idx_path: norm_idx.clone(),
            bnd_path: bundle_path_for(&norm_idx),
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

    pub(super) fn current_mtime(&self) -> Option<SystemTime> {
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
        let idx_fallback = fs::read(&self.idx_path)
            .map_err(|e| crate::tools::index_load_error(&self.idx_path, &e))?;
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
        let ninv_fallback =
            fs::read(format!("{}.ninv", self.idx_path.display())).unwrap_or_default();
        let hist_fallback =
            fs::read_to_string(format!("{}.hist", self.idx_path.display())).unwrap_or_default();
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

    /// Convenience wrapper for tests, which do not care about the other opts.
    /// The daemon calls `loc_with_opts` so `--scores` reaches the engine.
    #[cfg(test)]
    pub fn loc(
        &mut self,
        goal: &str,
        limit: usize,
        coarse: bool,
        conf: bool,
    ) -> Result<String, String> {
        let opts = LocOpts {
            conf,
            ..Default::default()
        };
        self.loc_with_opts(goal, limit, coarse, &opts)
    }

    pub fn loc_with_opts(
        &mut self,
        goal: &str,
        limit: usize,
        coarse: bool,
        opts: &LocOpts,
    ) -> Result<String, String> {
        self.check_reload()?;
        self.queries += 1;
        let conf = opts.conf;
        let cache_key = format!(
            "{limit}:{coarse}:{conf}:{}:{}:{goal}",
            opts.exact, opts.scores
        );
        if let Some(hit) = self.cache.get(&cache_key) {
            self.cache_hits += 1;
            return Ok(hit.clone());
        }
        let res = if !opts.exact {
            if let (Some(ref fg), Some(ref inv), Some(ref mut sc)) =
                (&self.ram_fg, &self.ram_inv, &mut self.ram_scratch)
            {
                let (ninv_opt, hist_opt) = if let Some((ref mb, sp)) = self.bundle {
                    let all = mb.as_slice();
                    let n = &all[sp.ninv.0..sp.ninv.1];
                    let h = std::str::from_utf8(&all[sp.hist.0..sp.hist.1]).unwrap_or("");
                    (
                        if n.is_empty() { None } else { Some(n) },
                        if h.is_empty() { None } else { Some(h) },
                    )
                } else {
                    (
                        if self.ninv_fallback.is_empty() {
                            None
                        } else {
                            Some(self.ninv_fallback.as_slice())
                        },
                        if self.hist_fallback.is_empty() {
                            None
                        } else {
                            Some(self.hist_fallback.as_str())
                        },
                    )
                };
                tools::cmd_loc_ram(
                    goal,
                    fg,
                    inv,
                    ninv_opt,
                    hist_opt,
                    sc,
                    limit,
                    coarse,
                    conf,
                    opts.scores,
                )?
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
                    if hist_s.is_empty() {
                        None
                    } else {
                        Some(hist_s)
                    },
                    limit,
                    coarse,
                    opts,
                )?
            } else {
                tools::cmd_loc_mem(
                    goal,
                    &self.idx_fallback,
                    if self.inv_fallback.is_empty() {
                        None
                    } else {
                        Some(self.inv_fallback.as_slice())
                    },
                    if self.ninv_fallback.is_empty() {
                        None
                    } else {
                        Some(self.ninv_fallback.as_slice())
                    },
                    if self.hist_fallback.is_empty() {
                        None
                    } else {
                        Some(self.hist_fallback.as_str())
                    },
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
                if hist_s.is_empty() {
                    None
                } else {
                    Some(hist_s)
                },
                limit,
                coarse,
                opts,
            )?
        } else {
            tools::cmd_loc_mem(
                goal,
                &self.idx_fallback,
                if self.inv_fallback.is_empty() {
                    None
                } else {
                    Some(self.inv_fallback.as_slice())
                },
                if self.ninv_fallback.is_empty() {
                    None
                } else {
                    Some(self.ninv_fallback.as_slice())
                },
                if self.hist_fallback.is_empty() {
                    None
                } else {
                    Some(self.hist_fallback.as_str())
                },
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
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        } else if self.idx_fallback.is_empty() {
            None
        } else {
            Some(self.idx_fallback.as_slice())
        }
    }

    pub(crate) fn hist_str(&self) -> Option<&str> {
        if let Some((ref mb, sp)) = self.bundle {
            let h = std::str::from_utf8(&mb.as_slice()[sp.hist.0..sp.hist.1]).unwrap_or("");
            if h.is_empty() {
                None
            } else {
                Some(h)
            }
        } else if self.hist_fallback.is_empty() {
            None
        } else {
            Some(self.hist_fallback.as_str())
        }
    }

    pub fn stats_json(&self) -> String {
        let mode = if self.bundle.is_some() {
            "zbnd1_mmap"
        } else {
            "ram_sidecars"
        };
        let bytes = match &self.bundle {
            Some((mb, _)) => mb.as_slice().len(),
            None => {
                self.idx_fallback.len()
                    + self.inv_fallback.len()
                    + self.ninv_fallback.len()
                    + self.hist_fallback.len()
            }
        };
        format!(
            "{{\"ok\":true,\"mode\":\"{mode}\",\"bytes\":{bytes},\"queries\":{},\"cache_hits\":{},\"reloads\":{},\"generation\":{}}}",
            self.queries, self.cache_hits, self.reloads, self.generation
        )
    }
}

pub(super) struct RamPool {
    pub(super) slots: Vec<RamIndex>,
    pub(super) max_slots: usize,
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
    pub(super) fn active(&mut self, idx_path: &Path) -> Option<&mut RamIndex> {
        let key = crate::security::normalize_path_key(idx_path);
        self.slots.iter_mut().find(|r| r.idx_path == key)
    }

    pub(super) fn get_or_load(
        &mut self,
        idx_path: &Path,
        initial_gen: u64,
    ) -> Result<&mut RamIndex, String> {
        let key = crate::security::normalize_path_key(idx_path);
        if let Some(pos) = self.slots.iter().position(|r| r.idx_path == key) {
            if pos + 1 < self.slots.len() {
                let item = self.slots.remove(pos);
                self.slots.push(item);
            }
            return Ok(self.slots.last_mut().unwrap());
        }
        let fresh = RamIndex::load_with_generation(&key, initial_gen)?;
        if self.max_slots > 0 && self.slots.len() >= self.max_slots {
            self.slots.remove(0);
        }
        self.slots.push(fresh);
        Ok(self.slots.last_mut().unwrap())
    }
}

pub(super) trait RamStore {
    fn active(&mut self, idx_path: &Path) -> Option<&mut RamIndex>;
    fn get_or_load(&mut self, idx_path: &Path, initial_gen: u64) -> Result<&mut RamIndex, String>;
    fn replace_slot(&mut self, idx_path: &Path, fresh: RamIndex);
    fn drop_slot(&mut self, idx_path: &Path);
    fn slot_count(&self) -> usize;
}

impl RamStore for Option<RamIndex> {
    fn active(&mut self, idx_path: &Path) -> Option<&mut RamIndex> {
        let key = crate::security::normalize_path_key(idx_path);
        self.as_mut().filter(|r| r.idx_path == key)
    }

    fn get_or_load(&mut self, idx_path: &Path, initial_gen: u64) -> Result<&mut RamIndex, String> {
        let key = crate::security::normalize_path_key(idx_path);
        if self.as_ref().is_some_and(|r| r.idx_path == key) {
            return Ok(self.as_mut().unwrap());
        }
        let fresh = RamIndex::load_with_generation(&key, initial_gen)?;
        *self = Some(fresh);
        Ok(self.as_mut().unwrap())
    }

    fn replace_slot(&mut self, _idx_path: &Path, fresh: RamIndex) {
        *self = Some(fresh);
    }

    fn drop_slot(&mut self, idx_path: &Path) {
        let key = crate::security::normalize_path_key(idx_path);
        if self.as_ref().is_some_and(|r| r.idx_path == key) {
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
        let key = crate::security::normalize_path_key(idx_path);
        if let Some(pos) = self.slots.iter().position(|r| r.idx_path == key) {
            self.slots.remove(pos);
        } else if self.max_slots > 0 && self.slots.len() >= self.max_slots {
            self.slots.remove(0);
        }
        self.slots.push(fresh);
    }

    fn drop_slot(&mut self, idx_path: &Path) {
        let key = crate::security::normalize_path_key(idx_path);
        self.slots.retain(|r| r.idx_path != key);
    }

    fn slot_count(&self) -> usize {
        self.slots.len()
    }
}
