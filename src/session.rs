//! Session state, index lifecycle tracking, and delta-evidence context ledger.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::dsl::split_ident_tokens;
use crate::graph::{FxHashMap, FxHashSet};

/// Maximum number of evidence records retained in a [`ContextLedger`].
pub const MAX_LEDGER_ENTRIES: usize = 4096;

/// Maximum number of cached fragments retained in a [`CompositionalCache`].
#[allow(dead_code)]
pub const MAX_COMP_CACHE_ENTRIES: usize = 512;

/// Maximum total payload bytes retained in a [`CompositionalCache`].
#[allow(dead_code)]
pub const MAX_COMP_CACHE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of episodic memory entries retained per repository.
#[allow(dead_code)]
pub const MAX_MEMORY_ENTRIES: usize = 256;

/// Lifecycle state of the session's active code index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IndexState {
    Empty,
    Ready { generation: u64, idx_path: PathBuf },
    Failed(String),
}

/// Cache freshness status for a piece of context evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaStatus {
    New,
    Cached,
    StaleIndexGen,
    StaleFileMtime,
}

/// Recorded delivery metadata for a single evidence item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceRecord {
    pub id: String,
    pub repo: String,
    pub path: String,
    pub symbol: Option<String>,
    pub line_range: Option<(usize, usize)>,
    pub file_mtime_ns: Option<u128>,
    pub index_gen: u64,
    pub bytes_delivered: usize,
    pub hits: u64,
}

/// Aggregate byte and query accounting for a [`ContextLedger`].
#[allow(dead_code)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerSummary {
    pub entries: usize,
    pub bytes_delivered: usize,
    pub bytes_saved: usize,
    pub queries_count: u64,
}

type EvidenceKey = (String, String, Option<String>, Option<(usize, usize)>);

fn format_evidence_id(
    repo: &str,
    path: &str,
    symbol: Option<&str>,
    line_range: Option<(usize, usize)>,
) -> String {
    let mut id = String::with_capacity(repo.len() + path.len() + 24);
    id.push_str(repo);
    id.push_str("::");
    id.push_str(path);
    if let Some(sym) = symbol {
        id.push('#');
        id.push_str(sym);
    }
    if let Some((start, end)) = line_range {
        id.push('@');
        id.push_str(&start.to_string());
        id.push('-');
        id.push_str(&end.to_string());
    }
    id
}

/// Tracks delivered context slices across a session to enable delta responses.
#[derive(Debug, Default)]
pub struct ContextLedger {
    records: FxHashMap<EvidenceKey, EvidenceRecord>,
    bytes_delivered: usize,
    bytes_saved: usize,
    queries_count: u64,
}

impl ContextLedger {
    /// Checks whether an evidence slice is fresh, stale, or unseen, updating ledger accounting.
    #[allow(clippy::too_many_arguments)]
    pub fn check_and_record(
        &mut self,
        repo: &str,
        path: &str,
        symbol: Option<&str>,
        line_range: Option<(usize, usize)>,
        file_mtime_ns: Option<u128>,
        index_gen: u64,
        bytes: usize,
    ) -> DeltaStatus {
        let key: EvidenceKey = (
            repo.to_owned(),
            path.to_owned(),
            symbol.map(str::to_owned),
            line_range,
        );

        if let Some(rec) = self.records.get_mut(&key) {
            if rec.index_gen == index_gen && rec.file_mtime_ns == file_mtime_ns {
                rec.hits = rec.hits.saturating_add(1);
                self.bytes_saved = self.bytes_saved.saturating_add(bytes);
                return DeltaStatus::Cached;
            }

            let status = if rec.index_gen != index_gen {
                DeltaStatus::StaleIndexGen
            } else {
                DeltaStatus::StaleFileMtime
            };

            rec.index_gen = index_gen;
            rec.file_mtime_ns = file_mtime_ns;
            rec.bytes_delivered = rec.bytes_delivered.saturating_add(bytes);
            self.bytes_delivered = self.bytes_delivered.saturating_add(bytes);
            return status;
        }

        if self.records.len() >= MAX_LEDGER_ENTRIES {
            if let Some(evict_key) = self
                .records
                .iter()
                .min_by_key(|(_, rec)| rec.hits)
                .map(|(k, _)| k.clone())
            {
                self.records.remove(&evict_key);
            }
        }

        let id = format_evidence_id(repo, path, symbol, line_range);
        self.records.insert(
            key,
            EvidenceRecord {
                id,
                repo: repo.to_owned(),
                path: path.to_owned(),
                symbol: symbol.map(str::to_owned),
                line_range,
                file_mtime_ns,
                index_gen,
                bytes_delivered: bytes,
                hits: 0,
            },
        );
        self.bytes_delivered = self.bytes_delivered.saturating_add(bytes);
        DeltaStatus::New
    }

    /// Removes all recorded evidence entries belonging to `repo`.
    pub fn invalidate_repo(&mut self, repo: &str) {
        self.records.retain(|k, _| k.0 != repo);
    }

    /// Increments the session query counter.
    pub fn record_query(&mut self) {
        self.queries_count = self.queries_count.saturating_add(1);
    }

    /// Returns `true` if any recorded [`EvidenceRecord`] matches `(repo, path)`.
    #[allow(dead_code)]
    pub fn has_path(&self, repo: &str, path: &str) -> bool {
        self.records
            .values()
            .any(|rec| rec.repo == repo && rec.path == path)
    }

    /// Returns a snapshot of ledger counts and byte savings.
    #[allow(dead_code)]
    pub fn summary(&self) -> LedgerSummary {
        LedgerSummary {
            entries: self.records.len(),
            bytes_delivered: self.bytes_delivered,
            bytes_saved: self.bytes_saved,
            queries_count: self.queries_count,
        }
    }

    /// Atomically persists all ledger records to a TSV file.
    #[allow(dead_code)]
    pub fn save_to_tsv(&self, path: &Path) -> Result<(), String> {
        let mut records: Vec<&EvidenceRecord> = self.records.values().collect();
        records.sort_by(|a, b| {
            a.repo
                .cmp(&b.repo)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.symbol.cmp(&b.symbol))
                .then_with(|| a.line_range.cmp(&b.line_range))
        });

        let mut out = String::new();
        for rec in records {
            format_ledger_tsv_row(rec, &mut out);
        }
        atomic_write_tsv(path, out.as_bytes())
    }

    /// Loads ledger records from a TSV file, respecting [`MAX_LEDGER_ENTRIES`].
    #[allow(dead_code)]
    pub fn load_from_tsv(&mut self, path: &Path) -> Result<usize, String> {
        let raw = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(format!("ledger read: {e}")),
        };

        let mut loaded = 0usize;
        for line in raw.lines() {
            let Some((key, rec)) = parse_ledger_tsv_row(line) else {
                continue;
            };
            if !self.records.contains_key(&key) && self.records.len() >= MAX_LEDGER_ENTRIES {
                continue;
            }
            if let Some(prev) = self.records.insert(key, rec.clone()) {
                self.bytes_delivered = self.bytes_delivered.saturating_sub(prev.bytes_delivered);
            }
            self.bytes_delivered = self.bytes_delivered.saturating_add(rec.bytes_delivered);
            loaded += 1;
        }
        Ok(loaded)
    }
}

fn format_ledger_tsv_row(rec: &EvidenceRecord, out: &mut String) {
    out.push_str(&sanitize_tsv_field(&rec.repo));
    out.push('\t');
    out.push_str(&sanitize_tsv_field(&rec.path));
    out.push('\t');
    match rec.symbol.as_deref() {
        Some(sym) if !sym.is_empty() => out.push_str(&sanitize_tsv_field(sym)),
        _ => out.push('-'),
    }
    out.push('\t');
    match rec.line_range {
        Some((a, b)) => {
            out.push_str(&a.to_string());
            out.push('-');
            out.push_str(&b.to_string());
        }
        None => out.push('-'),
    }
    out.push('\t');
    match rec.file_mtime_ns {
        Some(ns) => out.push_str(&ns.to_string()),
        None => out.push('-'),
    }
    out.push('\t');
    out.push_str(&rec.index_gen.to_string());
    out.push('\t');
    out.push_str(&rec.bytes_delivered.to_string());
    out.push('\t');
    out.push_str(&rec.hits.to_string());
    out.push('\n');
}

fn parse_ledger_tsv_row(line: &str) -> Option<(EvidenceKey, EvidenceRecord)> {
    if line.trim().is_empty() {
        return None;
    }
    let mut parts = line.split('\t');
    let repo = parts.next()?.to_owned();
    let path = parts.next()?.to_owned();
    let sym_raw = parts.next()?;
    let range_raw = parts.next()?;
    let mtime_raw = parts.next()?;
    let index_gen = parts.next()?.parse::<u64>().ok()?;
    let bytes_delivered = parts.next()?.parse::<usize>().ok()?;
    let hits = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }

    let symbol = match sym_raw {
        "" | "-" => None,
        s => Some(s.to_owned()),
    };
    let line_range = if range_raw == "-" || range_raw.is_empty() {
        None
    } else {
        let (a_str, b_str) = range_raw.split_once('-')?;
        let a = a_str.parse::<usize>().ok()?;
        let b = b_str.parse::<usize>().ok()?;
        Some((a, b))
    };
    let file_mtime_ns = if mtime_raw == "-" || mtime_raw.is_empty() {
        None
    } else {
        Some(mtime_raw.parse::<u128>().ok()?)
    };

    let id = format_evidence_id(&repo, &path, symbol.as_deref(), line_range);
    let key: EvidenceKey = (repo.clone(), path.clone(), symbol.clone(), line_range);
    let record = EvidenceRecord {
        id,
        repo,
        path,
        symbol,
        line_range,
        file_mtime_ns,
        index_gen,
        bytes_delivered,
        hits,
    };
    Some((key, record))
}

/// Cached tool output fragment validated against index generation and source file mtimes.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct CachedFragment {
    pub payload: String,
    pub index_gen: u64,
    pub file_mtimes: Vec<(String, Option<u128>)>,
    pub hits: u64,
}

type CompCacheKey = (String, &'static str, String);

/// Per-repo compositional cache keyed by `(repo_key, tool_kind, normalized_query_key)`.
#[allow(dead_code)]
#[derive(Debug, Default)]
pub struct CompositionalCache {
    entries: FxHashMap<CompCacheKey, CachedFragment>,
    total_bytes: usize,
    cache_hits: u64,
}

impl CompositionalCache {
    /// Returns the cached payload if `index_gen` and all recorded file mtimes still match.
    /// Stale entries are evicted immediately and `None` is returned.
    #[allow(dead_code)]
    pub fn get_if_fresh(
        &mut self,
        repo: &str,
        tool: &'static str,
        norm_key: &str,
        current_gen: u64,
        repo_root: &Path,
    ) -> Option<String> {
        let key: CompCacheKey = (repo.to_owned(), tool, norm_key.to_owned());
        let is_fresh = {
            let entry = self.entries.get(&key)?;
            entry.index_gen == current_gen
                && entry.file_mtimes.iter().all(|(rel_path, recorded)| {
                    file_mtime_ns(&repo_root.join(rel_path)) == *recorded
                })
        };

        if !is_fresh {
            if let Some(removed) = self.entries.remove(&key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.payload.len());
            }
            return None;
        }

        let entry = self.entries.get_mut(&key)?;
        entry.hits = entry.hits.saturating_add(1);
        self.cache_hits = self.cache_hits.saturating_add(1);
        Some(entry.payload.clone())
    }

    /// Inserts a fragment while enforcing `MAX_COMP_CACHE_ENTRIES` and `MAX_COMP_CACHE_BYTES`.
    #[allow(dead_code)]
    pub fn insert(
        &mut self,
        repo: &str,
        tool: &'static str,
        norm_key: String,
        payload: String,
        index_gen: u64,
        file_mtimes: Vec<(String, Option<u128>)>,
    ) {
        let key: CompCacheKey = (repo.to_owned(), tool, norm_key);
        if let Some(old) = self.entries.remove(&key) {
            self.total_bytes = self.total_bytes.saturating_sub(old.payload.len());
        }

        if payload.len() > MAX_COMP_CACHE_BYTES {
            return;
        }

        while self.entries.len() >= MAX_COMP_CACHE_ENTRIES
            || self.total_bytes.saturating_add(payload.len()) > MAX_COMP_CACHE_BYTES
        {
            let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, frag)| frag.hits)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = self.entries.remove(&evict_key) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.payload.len());
            }
        }

        self.total_bytes = self.total_bytes.saturating_add(payload.len());
        self.entries.insert(
            key,
            CachedFragment {
                payload,
                index_gen,
                file_mtimes,
                hits: 0,
            },
        );
    }

    /// Drops all cached fragments belonging to `repo`.
    #[allow(dead_code)]
    pub fn invalidate_repo(&mut self, repo: &str) {
        self.entries.retain(|(r, _, _), frag| {
            if r == repo {
                self.total_bytes = self.total_bytes.saturating_sub(frag.payload.len());
                false
            } else {
                true
            }
        });
    }

    /// Returns `(entries, bytes, cache_hits)`.
    #[allow(dead_code)]
    pub fn stats(&self) -> (usize, usize, u64) {
        (self.entries.len(), self.total_bytes, self.cache_hits)
    }
}

/// Single isolated cross-task episodic memory record for a repository.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryEntry {
    pub id: String,
    pub repo: String,
    pub goal: String,
    pub summary: String,
    pub paths: Vec<String>,
    pub index_gen: u64,
    pub hits: u64,
}

fn sanitize_tsv_field(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\t' | '\n' | '\r' => ' ',
            _ => c,
        })
        .collect()
}

fn sanitize_tsv_path(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\t' | '\n' | '\r' | '|' => ' ',
            _ => c,
        })
        .collect()
}

fn parse_tsv_entry(line: &str) -> Option<MemoryEntry> {
    if line.trim().is_empty() {
        return None;
    }
    let mut parts = line.split('\t');
    let id = parts.next()?.to_owned();
    let repo = parts.next()?.to_owned();
    let index_gen = parts.next()?.parse::<u64>().ok()?;
    let hits = parts.next()?.parse::<u64>().ok()?;
    let goal = parts.next()?.to_owned();
    let summary = parts.next()?.to_owned();
    let paths_raw = parts.next()?;
    let paths = if paths_raw.is_empty() {
        Vec::new()
    } else {
        paths_raw
            .split('|')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    };
    Some(MemoryEntry {
        id,
        repo,
        goal,
        summary,
        paths,
        index_gen,
        hits,
    })
}

fn format_tsv_entry(entry: &MemoryEntry, out: &mut String) {
    out.push_str(&sanitize_tsv_field(&entry.id));
    out.push('\t');
    out.push_str(&sanitize_tsv_field(&entry.repo));
    out.push('\t');
    out.push_str(&entry.index_gen.to_string());
    out.push('\t');
    out.push_str(&entry.hits.to_string());
    out.push('\t');
    out.push_str(&sanitize_tsv_field(&entry.goal));
    out.push('\t');
    out.push_str(&sanitize_tsv_field(&entry.summary));
    out.push('\t');
    for (idx, p) in entry.paths.iter().enumerate() {
        if idx > 0 {
            out.push('|');
        }
        out.push_str(&sanitize_tsv_path(p));
    }
    out.push('\n');
}

fn atomic_write_tsv(path: &Path, data: &[u8]) -> Result<(), String> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("memory mkdir: {e}"))?;
        }
    }
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let (tmp, mut file) = {
        let mut attempt = 0u64;
        loop {
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = if seq == 0 {
                PathBuf::from(format!("{}.tmp.{pid}.{nanos}", path.display()))
            } else {
                PathBuf::from(format!("{}.tmp.{pid}.{nanos}.{seq}", path.display()))
            };
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&candidate)
            {
                Ok(f) => break (candidate, f),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && attempt < 64 => {
                    attempt += 1;
                }
                Err(e) => return Err(format!("memory create tmp: {e}")),
            }
        }
    };

    if let Err(e) = file.write_all(data).and_then(|()| file.flush()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(format!("memory write: {e}"));
    }
    drop(file);
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("memory rename: {e}"));
    }
    Ok(())
}

/// Per-repository isolated episodic memory store with optional atomic TSV persistence.
#[allow(dead_code)]
#[derive(Debug, Default)]
pub struct TaskMemoryStore {
    entries: FxHashMap<String, Vec<MemoryEntry>>,
    loaded_repos: FxHashSet<String>,
    next_seq: u64,
}

impl TaskMemoryStore {
    fn ensure_repo_loaded(&mut self, repo: &str, persist_path: Option<&Path>) {
        if self.loaded_repos.contains(repo) {
            return;
        }
        let Some(path) = persist_path else {
            return;
        };
        if let Ok(raw) = fs::read_to_string(path) {
            let bucket = self.entries.entry(repo.to_owned()).or_default();
            for line in raw.lines() {
                let Some(entry) = parse_tsv_entry(line) else {
                    continue;
                };
                if entry.repo != repo {
                    continue;
                }
                if bucket.iter().any(|existing| existing.id == entry.id) {
                    continue;
                }
                if bucket.len() >= MAX_MEMORY_ENTRIES {
                    if let Some(evict_idx) = bucket
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, e)| e.hits)
                        .map(|(i, _)| i)
                    {
                        bucket.remove(evict_idx);
                    }
                }
                bucket.push(entry);
            }
        }
        self.loaded_repos.insert(repo.to_owned());
    }

    fn persist_all(&self, path: &Path) -> Result<(), String> {
        let mut out = String::new();

        // Preserve persisted entries for repositories not yet loaded into this store instance.
        if let Ok(raw) = fs::read_to_string(path) {
            for line in raw.lines() {
                let Some(entry) = parse_tsv_entry(line) else {
                    continue;
                };
                if !self.loaded_repos.contains(&entry.repo)
                    && !self.entries.contains_key(&entry.repo)
                {
                    format_tsv_entry(&entry, &mut out);
                }
            }
        }

        let mut repos: Vec<&String> = self.entries.keys().collect();
        repos.sort();
        for repo in repos {
            if let Some(bucket) = self.entries.get(repo) {
                for entry in bucket {
                    format_tsv_entry(entry, &mut out);
                }
            }
        }

        atomic_write_tsv(path, out.as_bytes())
    }

    /// Records a sanitized memory entry for `repo`, capping at `MAX_MEMORY_ENTRIES`.
    #[allow(dead_code)]
    pub fn add(
        &mut self,
        repo: &str,
        goal: &str,
        summary: &str,
        paths: Vec<String>,
        index_gen: u64,
        persist_path: Option<&Path>,
    ) -> Result<MemoryEntry, String> {
        let clean_repo = sanitize_tsv_field(repo);
        self.ensure_repo_loaded(&clean_repo, persist_path);

        self.next_seq = self.next_seq.saturating_add(1);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let id = format!("mem-{index_gen}-{nanos}-{}", self.next_seq);

        let entry = MemoryEntry {
            id,
            repo: clean_repo.clone(),
            goal: sanitize_tsv_field(goal),
            summary: sanitize_tsv_field(summary),
            paths: paths.into_iter().map(|p| sanitize_tsv_path(&p)).collect(),
            index_gen,
            hits: 0,
        };

        let bucket = self.entries.entry(clean_repo.clone()).or_default();
        if bucket.len() >= MAX_MEMORY_ENTRIES {
            if let Some(evict_idx) = bucket
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| e.hits)
                .map(|(i, _)| i)
            {
                bucket.remove(evict_idx);
            }
        }
        bucket.push(entry.clone());
        if persist_path.is_some() {
            self.loaded_repos.insert(clean_repo);
        }

        if let Some(path) = persist_path {
            self.persist_all(path)?;
        }

        Ok(entry)
    }

    /// Recalls up to `limit` entries strictly for `repo`, ranked by normalized token overlap.
    #[allow(dead_code)]
    pub fn recall(
        &mut self,
        repo: &str,
        query: &str,
        limit: usize,
        persist_path: Option<&Path>,
    ) -> Vec<MemoryEntry> {
        self.ensure_repo_loaded(repo, persist_path);
        if limit == 0 {
            return Vec::new();
        }
        let Some(bucket) = self.entries.get_mut(repo) else {
            return Vec::new();
        };
        if bucket.is_empty() {
            return Vec::new();
        }

        let q_tokens: FxHashSet<String> = split_ident_tokens(query).into_iter().collect();
        let mut scored: Vec<(usize, u64, usize)> = Vec::new();

        for (idx, entry) in bucket.iter().enumerate() {
            debug_assert_eq!(entry.repo, repo);
            if q_tokens.is_empty() {
                scored.push((1, 10_000, idx));
                continue;
            }
            let mut doc_tokens: FxHashSet<String> = FxHashSet::default();
            for tok in split_ident_tokens(&entry.goal) {
                doc_tokens.insert(tok);
            }
            for tok in split_ident_tokens(&entry.summary) {
                doc_tokens.insert(tok);
            }
            for path in &entry.paths {
                for tok in split_ident_tokens(path) {
                    doc_tokens.insert(tok);
                }
            }
            let overlap = q_tokens.iter().filter(|t| doc_tokens.contains(*t)).count();
            if overlap == 0 {
                continue;
            }
            // Fixed-point score: normalized query coverage * 10_000 + normalized precision * 1_000.
            let coverage = (overlap as u64 * 10_000) / (q_tokens.len() as u64);
            let precision = (overlap as u64 * 1_000) / (doc_tokens.len().max(1) as u64);
            scored.push((overlap, coverage + precision, idx));
        }

        scored.sort_by(|a, b| {
            b.1.cmp(&a.1)
                .then_with(|| b.0.cmp(&a.0))
                .then_with(|| bucket[b.2].hits.cmp(&bucket[a.2].hits))
                .then_with(|| b.2.cmp(&a.2))
        });
        scored.truncate(limit);

        let mut results = Vec::with_capacity(scored.len());
        for (_, _, idx) in scored {
            let entry = &mut bucket[idx];
            entry.hits = entry.hits.saturating_add(1);
            results.push(entry.clone());
        }
        results
    }

    /// Clears all episodic memory entries for `repo`, updating `persist_path` if provided.
    #[allow(dead_code)]
    pub fn clear(&mut self, repo: &str, persist_path: Option<&Path>) -> Result<(), String> {
        self.entries.remove(repo);
        self.loaded_repos.insert(repo.to_owned());
        if let Some(path) = persist_path {
            if path.exists() {
                self.persist_all(path)?;
            }
        }
        Ok(())
    }
}

/// Top-level per-session state combining index generation, lifecycle, and evidence ledger.
#[derive(Debug)]
pub struct SessionState {
    #[allow(dead_code)]
    pub session_id: String,
    pub generation: u64,
    pub index_state: IndexState,
    pub ledger: ContextLedger,
    pub repo_gens: FxHashMap<String, u64>,
    #[allow(dead_code)]
    pub comp_cache: CompositionalCache,
    #[allow(dead_code)]
    pub memory: TaskMemoryStore,
    #[allow(dead_code)]
    pub low_conf_streak: u32,
}

impl SessionState {
    /// Creates a new session in [`IndexState::Empty`] with generation `0`.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            session_id: session_id.into(),
            generation: 0,
            index_state: IndexState::Empty,
            ledger: ContextLedger::default(),
            repo_gens: FxHashMap::default(),
            comp_cache: CompositionalCache::default(),
            memory: TaskMemoryStore::default(),
            low_conf_streak: 0,
        }
    }

    /// Updates the consecutive low-confidence streak, saturating on increment or resetting on `false`.
    #[allow(dead_code)]
    pub fn record_confidence(&mut self, is_low_conf: bool) {
        if is_low_conf {
            self.low_conf_streak = self.low_conf_streak.saturating_add(1);
        } else {
            self.low_conf_streak = 0;
        }
    }

    /// Increments and returns the session generation counter.
    #[cfg(test)]
    pub fn bump_generation(&mut self) -> u64 {
        self.generation = self.generation.saturating_add(1);
        self.generation
    }

    /// Returns the recorded index generation for `repo`, defaulting to `0`.
    pub fn repo_generation(&self, repo: &str) -> u64 {
        self.repo_gens.get(repo).copied().unwrap_or(0)
    }

    /// Updates the recorded index generation for `repo`.
    pub fn set_repo_generation(&mut self, repo: &str, generation: u64) {
        self.repo_gens.insert(repo.to_owned(), generation);
    }

    /// Transitions [`Self::index_state`] to [`IndexState::Ready`] at the current generation.
    pub fn set_index_ready(&mut self, idx_path: impl Into<PathBuf>) {
        self.index_state = IndexState::Ready {
            generation: self.generation,
            idx_path: idx_path.into(),
        };
    }

    /// Transitions [`Self::index_state`] to [`IndexState::Failed`] with an error reason.
    pub fn set_index_failed(&mut self, err: impl Into<String>) {
        self.index_state = IndexState::Failed(err.into());
    }
}

/// Reads the file modification timestamp in nanoseconds since `UNIX_EPOCH`.
pub fn file_mtime_ns(path: &Path) -> Option<u128> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    modified
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn ledger_new_and_cached_tracks_bytes_saved() {
        let mut ledger = ContextLedger::default();

        let s1 = ledger.check_and_record(
            "repo-a",
            "src/lib.rs",
            Some("foo"),
            Some((10, 25)),
            Some(1000),
            1,
            512,
        );
        assert_eq!(s1, DeltaStatus::New);

        let s2 = ledger.check_and_record(
            "repo-a",
            "src/lib.rs",
            Some("foo"),
            Some((10, 25)),
            Some(1000),
            1,
            512,
        );
        assert_eq!(s2, DeltaStatus::Cached);

        let s3 = ledger.check_and_record(
            "repo-a",
            "src/lib.rs",
            Some("foo"),
            Some((10, 25)),
            Some(1000),
            1,
            512,
        );
        assert_eq!(s3, DeltaStatus::Cached);

        ledger.record_query();
        ledger.record_query();

        let summary = ledger.summary();
        assert_eq!(summary.entries, 1);
        assert_eq!(summary.bytes_delivered, 512);
        assert_eq!(summary.bytes_saved, 1024);
        assert_eq!(summary.queries_count, 2);

        let rec = ledger.records.values().next().unwrap();
        assert_eq!(rec.hits, 2);
        assert_eq!(rec.bytes_delivered, 512);
        assert_eq!(rec.id, "repo-a::src/lib.rs#foo@10-25");
    }

    #[test]
    fn ledger_stale_file_mtime_and_stale_index_gen() {
        let mut ledger = ContextLedger::default();

        assert_eq!(
            ledger.check_and_record("r", "a.rs", None, None, Some(100), 1, 200),
            DeltaStatus::New
        );
        assert_eq!(
            ledger.check_and_record("r", "a.rs", None, None, Some(100), 1, 200),
            DeltaStatus::Cached
        );
        assert_eq!(
            ledger.check_and_record("r", "a.rs", None, None, Some(101), 1, 250),
            DeltaStatus::StaleFileMtime
        );
        assert_eq!(
            ledger.check_and_record("r", "a.rs", None, None, Some(101), 1, 250),
            DeltaStatus::Cached
        );
        assert_eq!(
            ledger.check_and_record("r", "a.rs", None, None, Some(101), 2, 300),
            DeltaStatus::StaleIndexGen
        );
        // Changing both index_gen and file_mtime_ns prioritizes StaleIndexGen.
        assert_eq!(
            ledger.check_and_record("r", "a.rs", None, None, Some(102), 3, 150),
            DeltaStatus::StaleIndexGen
        );

        let summary = ledger.summary();
        assert_eq!(summary.entries, 1);
        assert_eq!(summary.bytes_delivered, 200 + 250 + 300 + 150);
        assert_eq!(summary.bytes_saved, 200 + 250);
    }

    #[test]
    fn ledger_evicts_lowest_hit_when_at_max_entries() {
        let mut ledger = ContextLedger::default();

        assert_eq!(
            ledger.check_and_record("r", "hot.rs", None, None, Some(1), 1, 64),
            DeltaStatus::New
        );
        assert_eq!(
            ledger.check_and_record("r", "hot.rs", None, None, Some(1), 1, 64),
            DeltaStatus::Cached
        );
        assert_eq!(
            ledger.check_and_record("r", "hot.rs", None, None, Some(1), 1, 64),
            DeltaStatus::Cached
        );

        for i in 1..MAX_LEDGER_ENTRIES {
            let path = format!("f_{i}.rs");
            assert_eq!(
                ledger.check_and_record("r", &path, None, None, Some(1), 1, 32),
                DeltaStatus::New
            );
        }
        assert_eq!(ledger.summary().entries, MAX_LEDGER_ENTRIES);

        assert_eq!(
            ledger.check_and_record("r", "overflow.rs", None, None, Some(1), 1, 32),
            DeltaStatus::New
        );
        assert_eq!(ledger.summary().entries, MAX_LEDGER_ENTRIES);

        // Hot entry (hits == 2) must survive eviction of a zero-hit entry.
        assert_eq!(
            ledger.check_and_record("r", "hot.rs", None, None, Some(1), 1, 64),
            DeltaStatus::Cached
        );
        assert_eq!(
            ledger.check_and_record("r", "overflow.rs", None, None, Some(1), 1, 32),
            DeltaStatus::Cached
        );
    }

    #[test]
    fn session_state_index_transitions_and_generation() {
        let mut session = SessionState::new("sess-1");
        assert_eq!(session.session_id, "sess-1");
        assert_eq!(session.generation, 0);
        assert_eq!(session.index_state, IndexState::Empty);
        assert_eq!(session.ledger.summary(), LedgerSummary::default());

        let gen1 = session.bump_generation();
        assert_eq!(gen1, 1);
        session.set_index_ready(PathBuf::from(".zincos/idx"));
        assert_eq!(
            session.index_state,
            IndexState::Ready {
                generation: 1,
                idx_path: PathBuf::from(".zincos/idx"),
            }
        );

        session.set_index_failed("corrupt header");
        assert_eq!(
            session.index_state,
            IndexState::Failed("corrupt header".to_string())
        );

        let gen2 = session.bump_generation();
        assert_eq!(gen2, 2);
        session.set_index_ready(".git/zincos/idx");
        assert_eq!(
            session.index_state,
            IndexState::Ready {
                generation: 2,
                idx_path: PathBuf::from(".git/zincos/idx"),
            }
        );
    }

    #[test]
    fn session_state_per_repo_generation_isolation() {
        let mut session = SessionState::new("sess-repo-iso");
        assert_eq!(session.repo_generation("repo-a"), 0);
        assert_eq!(session.repo_generation("repo-b"), 0);

        session.bump_generation();
        assert_eq!(session.generation, 1);
        assert_eq!(session.repo_generation("repo-a"), 0);
        assert_eq!(session.repo_generation("repo-b"), 0);

        session.set_repo_generation("repo-a", 3);
        assert_eq!(session.repo_generation("repo-a"), 3);
        assert_eq!(session.repo_generation("repo-b"), 0);
        assert_eq!(session.generation, 1);

        session.set_repo_generation("repo-b", 7);
        assert_eq!(session.repo_generation("repo-a"), 3);
        assert_eq!(session.repo_generation("repo-b"), 7);
    }

    #[test]
    fn file_mtime_ns_reads_existing_and_missing_files() {
        let missing = Path::new("/nonexistent_zincos_session_test_file_12345");
        assert_eq!(file_mtime_ns(missing), None);

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp_path = std::env::temp_dir().join(format!("zincos_session_test_{nanos}.tmp"));
        fs::write(&tmp_path, b"probe").unwrap();

        let mtime = file_mtime_ns(&tmp_path);
        assert!(mtime.is_some());
        assert!(mtime.unwrap() > 0);

        let _ = fs::remove_file(&tmp_path);
    }

    fn make_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "zincos_session_{tag}_{}_{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn comp_cache_hit_and_index_gen_invalidation() {
        let root = make_temp_dir("comp_gen");
        let file_path = root.join("src_a.rs");
        fs::write(&file_path, b"fn a() {}\n").unwrap();
        let mtime = file_mtime_ns(&file_path);

        let mut cache = CompositionalCache::default();
        cache.insert(
            "repo-a",
            "zincos_brief",
            "auth".to_string(),
            "payload-1".to_string(),
            1,
            vec![("src_a.rs".to_string(), mtime)],
        );
        assert_eq!(cache.stats(), (1, 9, 0));

        assert_eq!(
            cache.get_if_fresh("repo-a", "zincos_brief", "auth", 1, &root),
            Some("payload-1".to_string())
        );
        assert_eq!(cache.stats(), (1, 9, 1));

        // Bumping index_gen invalidates and removes the stale entry.
        assert_eq!(
            cache.get_if_fresh("repo-a", "zincos_brief", "auth", 2, &root),
            None
        );
        assert_eq!(cache.stats(), (0, 0, 1));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn comp_cache_file_mtime_invalidation_and_invalidate_repo() {
        let root = make_temp_dir("comp_mtime");
        let file_path = root.join("lib.rs");
        fs::write(&file_path, b"v1").unwrap();
        let mtime_v1 = file_mtime_ns(&file_path);

        let mut cache = CompositionalCache::default();
        cache.insert(
            "repo-a",
            "zincos_ctx",
            "session".to_string(),
            "ctx-a".to_string(),
            5,
            vec![("lib.rs".to_string(), mtime_v1)],
        );
        cache.insert(
            "repo-b",
            "zincos_ctx",
            "session".to_string(),
            "ctx-b".to_string(),
            5,
            vec![],
        );

        assert_eq!(
            cache.get_if_fresh("repo-a", "zincos_ctx", "session", 5, &root),
            Some("ctx-a".to_string())
        );

        // Ensure mtime advances before rewriting.
        std::thread::sleep(std::time::Duration::from_millis(15));
        fs::write(&file_path, b"v2_modified").unwrap();
        assert_ne!(file_mtime_ns(&file_path), mtime_v1);

        assert_eq!(
            cache.get_if_fresh("repo-a", "zincos_ctx", "session", 5, &root),
            None
        );
        assert_eq!(cache.stats(), (1, 5, 1));

        cache.invalidate_repo("repo-b");
        assert_eq!(cache.stats(), (0, 0, 1));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn comp_cache_evicts_lowest_hit_on_entry_and_byte_caps() {
        let root = make_temp_dir("comp_evict");
        let mut cache = CompositionalCache::default();

        // Entry cap eviction: keep hot entry (hits == 2), evict zero-hit entry.
        cache.insert(
            "r",
            "tool",
            "hot".to_string(),
            "hot-payload".to_string(),
            1,
            vec![],
        );
        assert!(cache.get_if_fresh("r", "tool", "hot", 1, &root).is_some());
        assert!(cache.get_if_fresh("r", "tool", "hot", 1, &root).is_some());

        for i in 1..MAX_COMP_CACHE_ENTRIES {
            cache.insert("r", "tool", format!("k_{i}"), "x".to_string(), 1, vec![]);
        }
        assert_eq!(cache.stats().0, MAX_COMP_CACHE_ENTRIES);

        cache.insert(
            "r",
            "tool",
            "overflow".to_string(),
            "y".to_string(),
            1,
            vec![],
        );
        assert_eq!(cache.stats().0, MAX_COMP_CACHE_ENTRIES);
        assert!(cache.get_if_fresh("r", "tool", "hot", 1, &root).is_some());

        // Byte cap eviction: 1 MiB hot chunk + four 1 MiB chunks exceeds 4 MiB cap.
        let mut byte_cache = CompositionalCache::default();
        let one_mb = "a".repeat(1024 * 1024);
        byte_cache.insert("r", "t", "hot_mb".to_string(), one_mb.clone(), 1, vec![]);
        assert!(byte_cache
            .get_if_fresh("r", "t", "hot_mb", 1, &root)
            .is_some());

        for i in 0..4 {
            byte_cache.insert("r", "t", format!("mb_{i}"), one_mb.clone(), 1, vec![]);
        }
        let (entries, bytes, _) = byte_cache.stats();
        assert!(bytes <= MAX_COMP_CACHE_BYTES);
        assert_eq!(entries, 4);
        assert!(byte_cache
            .get_if_fresh("r", "t", "hot_mb", 1, &root)
            .is_some());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn task_memory_strict_cross_repo_isolation_and_overlap_recall() {
        let mut mem = TaskMemoryStore::default();
        let e_a1 = mem
            .add(
                "repo_a",
                "fix\tauth\ntoken",
                "verify jwt\nexpiry",
                vec!["src/auth.rs".to_string(), "src/jwt.rs".to_string()],
                1,
                None,
            )
            .unwrap();
        assert!(!e_a1.goal.contains('\t') && !e_a1.goal.contains('\n'));
        assert!(!e_a1.summary.contains('\n'));

        mem.add(
            "repo_a",
            "optimize graph scan",
            "fast mmap reader",
            vec!["src/graph.rs".to_string()],
            1,
            None,
        )
        .unwrap();

        mem.add(
            "repo_b",
            "fix auth token in repo_b",
            "jwt expiry repo_b",
            vec!["src/auth.rs".to_string()],
            2,
            None,
        )
        .unwrap();

        let hits_a = mem.recall("repo_a", "auth jwt token", 5, None);
        assert_eq!(hits_a.len(), 1);
        assert_eq!(hits_a[0].repo, "repo_a");
        assert_eq!(hits_a[0].id, e_a1.id);

        let hits_b = mem.recall("repo_b", "auth jwt token", 5, None);
        assert_eq!(hits_b.len(), 1);
        assert_eq!(hits_b[0].repo, "repo_b");

        let hits_empty = mem.recall("repo_c", "auth jwt token", 5, None);
        assert!(hits_empty.is_empty());
    }

    #[test]
    fn task_memory_tsv_persistence_roundtrip_and_clear() {
        let dir = make_temp_dir("task_mem");
        let tsv = dir.join("task_mem.tsv");

        {
            let mut store = TaskMemoryStore::default();
            store
                .add(
                    "repo_a",
                    "session cache",
                    "added compositional cache",
                    vec!["src/session.rs".to_string(), "src/serve.rs".to_string()],
                    3,
                    Some(&tsv),
                )
                .unwrap();
            store
                .add(
                    "repo_b",
                    "session cache",
                    "repo_b isolated note",
                    vec!["src/other.rs".to_string()],
                    7,
                    Some(&tsv),
                )
                .unwrap();
        }

        // Reload in a fresh store instance.
        let mut reloaded = TaskMemoryStore::default();
        let recalled_a = reloaded.recall("repo_a", "compositional cache", 4, Some(&tsv));
        assert_eq!(recalled_a.len(), 1);
        assert_eq!(recalled_a[0].repo, "repo_a");
        assert_eq!(recalled_a[0].index_gen, 3);
        assert_eq!(
            recalled_a[0].paths,
            vec!["src/session.rs".to_string(), "src/serve.rs".to_string()]
        );

        // Clear repo_a while preserving repo_b on disk and in memory.
        reloaded.clear("repo_a", Some(&tsv)).unwrap();
        assert!(reloaded
            .recall("repo_a", "compositional cache", 4, Some(&tsv))
            .is_empty());

        let mut verify_b = TaskMemoryStore::default();
        assert!(verify_b
            .recall("repo_a", "compositional cache", 4, Some(&tsv))
            .is_empty());
        let recalled_b = verify_b.recall("repo_b", "session cache", 4, Some(&tsv));
        assert_eq!(recalled_b.len(), 1);
        assert_eq!(recalled_b[0].repo, "repo_b");
        assert_eq!(recalled_b[0].summary, "repo_b isolated note");

        // Ensure no leftover .tmp files remain.
        let entries: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(!entries.iter().any(|n| n.contains(".tmp.")));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_state_initializes_comp_cache_and_memory() {
        let session = SessionState::new("sess-2b");
        assert_eq!(session.comp_cache.stats(), (0, 0, 0));
        let mut s = session;
        assert!(s.memory.recall("repo_x", "anything", 3, None).is_empty());
    }

    #[test]
    fn session_record_confidence_and_ledger_has_path() {
        let mut session = SessionState::new("sess-3");
        assert_eq!(session.low_conf_streak, 0);

        session.record_confidence(true);
        assert_eq!(session.low_conf_streak, 1);
        session.record_confidence(true);
        assert_eq!(session.low_conf_streak, 2);
        session.record_confidence(false);
        assert_eq!(session.low_conf_streak, 0);

        session.low_conf_streak = u32::MAX;
        session.record_confidence(true);
        assert_eq!(session.low_conf_streak, u32::MAX);

        assert!(!session.ledger.has_path("repo-a", "src/lib.rs"));
        session.ledger.check_and_record(
            "repo-a",
            "src/lib.rs",
            Some("helper"),
            Some((1, 20)),
            Some(42),
            1,
            128,
        );
        assert!(session.ledger.has_path("repo-a", "src/lib.rs"));
        assert!(!session.ledger.has_path("repo-b", "src/lib.rs"));
        assert!(!session.ledger.has_path("repo-a", "src/main.rs"));
    }

    #[test]
    fn ledger_tsv_save_and_load_roundtrip_preserves_cached() {
        let dir = make_temp_dir("ledger_tsv");
        let tsv = dir.join("nested").join("ledger.tsv");

        let mut ledger = ContextLedger::default();
        assert_eq!(
            ledger.check_and_record(
                "repo-a",
                "src/lib.rs",
                Some("parse_token"),
                Some((12, 48)),
                Some(1_700_000_000_123),
                3,
                512,
            ),
            DeltaStatus::New
        );
        assert_eq!(
            ledger.check_and_record(
                "repo-a",
                "src/lib.rs",
                Some("parse_token"),
                Some((12, 48)),
                Some(1_700_000_000_123),
                3,
                512,
            ),
            DeltaStatus::Cached
        );
        assert_eq!(
            ledger.check_and_record("repo-b", "src/main.rs", None, None, None, 1, 128),
            DeltaStatus::New
        );

        ledger.save_to_tsv(&tsv).unwrap();

        let leftover_tmp = fs::read_dir(tsv.parent().unwrap())
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().contains(".tmp."));
        assert!(!leftover_tmp);

        let mut fresh = ContextLedger::default();
        assert_eq!(
            fresh.load_from_tsv(&dir.join("missing.tsv")).unwrap(),
            0
        );
        let loaded = fresh.load_from_tsv(&tsv).unwrap();
        assert_eq!(loaded, 2);
        assert_eq!(fresh.summary().entries, 2);
        assert_eq!(fresh.summary().bytes_delivered, 640);

        assert_eq!(
            fresh.check_and_record(
                "repo-a",
                "src/lib.rs",
                Some("parse_token"),
                Some((12, 48)),
                Some(1_700_000_000_123),
                3,
                512,
            ),
            DeltaStatus::Cached
        );
        assert_eq!(
            fresh.check_and_record("repo-b", "src/main.rs", None, None, None, 1, 128),
            DeltaStatus::Cached
        );
        assert_eq!(
            fresh.check_and_record(
                "repo-a",
                "src/lib.rs",
                Some("parse_token"),
                Some((12, 48)),
                Some(1_700_000_000_999),
                3,
                512,
            ),
            DeltaStatus::StaleFileMtime
        );
        assert_eq!(
            fresh.check_and_record("repo-b", "src/main.rs", None, None, None, 2, 128),
            DeltaStatus::StaleIndexGen
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ledger_tsv_load_respects_max_entries_and_skips_malformed() {
        let dir = make_temp_dir("ledger_cap");
        let tsv = dir.join("cap.tsv");

        let mut raw = String::from("malformed\trow\n\n");
        for i in 0..(MAX_LEDGER_ENTRIES + 5) {
            raw.push_str(&format!("r\tf_{i}.rs\t-\t-\t10\t1\t64\t0\n"));
        }
        fs::write(&tsv, raw).unwrap();

        let mut ledger = ContextLedger::default();
        let loaded = ledger.load_from_tsv(&tsv).unwrap();
        assert_eq!(loaded, MAX_LEDGER_ENTRIES);
        assert_eq!(ledger.summary().entries, MAX_LEDGER_ENTRIES);

        let _ = fs::remove_dir_all(&dir);
    }
}
