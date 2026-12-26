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

/// Maximum accounted payload bytes retained across [`ContextLedger`] records.
#[allow(dead_code)]
pub const MAX_LEDGER_BYTES: usize = 16 * 1024 * 1024;

/// Maximum number of cached fragments retained in a [`CompositionalCache`].
#[allow(dead_code)]
pub const MAX_COMP_CACHE_ENTRIES: usize = 512;

/// Maximum total payload bytes retained in a [`CompositionalCache`].
#[allow(dead_code)]
pub const MAX_COMP_CACHE_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of episodic memory entries retained per repository.
#[allow(dead_code)]
pub const MAX_MEMORY_ENTRIES: usize = 256;

/// Default session time-to-live in seconds.
#[allow(dead_code)]
pub const DEFAULT_SESSION_TTL_SECS: u64 = 3600;

/// Default maximum number of concurrent sessions retained by [`SessionManager`].
#[allow(dead_code)]
pub const DEFAULT_MAX_SESSIONS: usize = 64;

/// Computes a deterministic 64-bit FNV-1a hash over byte slices separated by `0xff`.
#[allow(dead_code)]
pub fn fnv1a64_bytes(parts: &[&[u8]]) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV_OFFSET_BASIS;
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            hash ^= 0xff;
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        for &b in *part {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
    }
    hash
}

/// Monotonic generation identifier for a repository index snapshot.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IndexGeneration(pub u64);

/// Monotonic opaque session identifier assigned by [`SessionManager`].
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionId(pub u64);

/// Monotonic per-session response sequence counter.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ResponseSeq(pub u64);

/// Error returned when looking up or closing a session in [`SessionManager`].
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionLookupError {
    Unknown(u64),
    Expired(u64),
}

impl std::fmt::Display for SessionLookupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown(id) => write!(f, "unknown session: {id}"),
            Self::Expired(id) => write!(f, "expired session: {id}"),
        }
    }
}

/// Repository-scoped identity tying a generation counter to a deterministic content fingerprint.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexIdentity {
    pub repo_key: String,
    pub generation: IndexGeneration,
    pub content_fingerprint: u64,
}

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
    pub content_revision: u64,
    pub index_gen: u64,
    pub bytes_delivered: usize,
    pub hits: u64,
    pub scope: Option<String>,
}

/// Aggregate byte and query accounting for a [`ContextLedger`].
#[allow(dead_code)]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LedgerSummary {
    pub entries: usize,
    pub bytes_delivered: usize,
    pub bytes_saved: usize,
    pub queries_count: u64,
    pub accounted_bytes: usize,
    pub evictions: u64,
}

pub type EvidenceKey = (String, String, Option<String>, Option<(usize, usize)>);

/// Staged delta inspection result awaiting delivery confirmation via [`ContextLedger::commit_delivered`].
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingEvidence {
    key: EvidenceKey,
    file_mtime_ns: Option<u128>,
    content_revision: u64,
    index_gen: u64,
    bytes: usize,
    status: DeltaStatus,
    scope: Option<String>,
}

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
#[derive(Debug)]
pub struct ContextLedger {
    records: FxHashMap<EvidenceKey, EvidenceRecord>,
    scope_members: FxHashMap<(String, String), FxHashSet<EvidenceKey>>,
    record_scopes: FxHashMap<EvidenceKey, FxHashSet<String>>,
    bytes_delivered: usize,
    bytes_saved: usize,
    queries_count: u64,
    max_entries: usize,
    max_bytes: usize,
    accounted_bytes: usize,
    evictions: u64,
}

impl Default for ContextLedger {
    fn default() -> Self {
        Self::with_limits(MAX_LEDGER_ENTRIES, MAX_LEDGER_BYTES)
    }
}

impl ContextLedger {
    /// Creates an empty [`ContextLedger`] bounded by `max_entries` and `max_bytes`.
    #[allow(dead_code)]
    pub fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            records: FxHashMap::default(),
            scope_members: FxHashMap::default(),
            record_scopes: FxHashMap::default(),
            bytes_delivered: 0,
            bytes_saved: 0,
            queries_count: 0,
            max_entries,
            max_bytes,
            accounted_bytes: 0,
            evictions: 0,
        }
    }

    fn detach_key_from_all_scopes(&mut self, key: &EvidenceKey) {
        if let Some(scopes) = self.record_scopes.remove(key) {
            for sc in scopes {
                let scope_key = (key.0.clone(), sc);
                if let Some(members) = self.scope_members.get_mut(&scope_key) {
                    members.remove(key);
                    if members.is_empty() {
                        self.scope_members.remove(&scope_key);
                    }
                }
            }
        }
    }

    fn scope_count_for_key(&self, key: &EvidenceKey) -> usize {
        self.record_scopes.get(key).map_or(0, FxHashSet::len)
    }

    fn replace_scope_membership(
        &mut self,
        repo: &str,
        scope: &str,
        next_keys: FxHashSet<EvidenceKey>,
    ) {
        let scope_key = (repo.to_owned(), scope.to_owned());
        if let Some(prev_keys) = self.scope_members.remove(&scope_key) {
            for old_key in prev_keys {
                if !next_keys.contains(&old_key) {
                    if let Some(scopes) = self.record_scopes.get_mut(&old_key) {
                        scopes.remove(scope);
                        if scopes.is_empty() {
                            self.record_scopes.remove(&old_key);
                        }
                    }
                }
            }
        }
        if !next_keys.is_empty() {
            for key in &next_keys {
                self.record_scopes
                    .entry(key.clone())
                    .or_default()
                    .insert(scope.to_owned());
            }
            self.scope_members.insert(scope_key, next_keys);
        }
    }

    fn evict_one_lowest_hit(&mut self, exclude_key: Option<&EvidenceKey>) -> bool {
        let evict_key = self
            .records
            .iter()
            .filter(|(k, _)| exclude_key != Some(*k))
            .min_by_key(|(_, rec)| rec.hits)
            .map(|(k, _)| k.clone());
        if let Some(k) = evict_key {
            if let Some(removed) = self.records.remove(&k) {
                self.accounted_bytes = self
                    .accounted_bytes
                    .saturating_sub(removed.bytes_delivered);
                self.evictions = self.evictions.saturating_add(1);
                self.detach_key_from_all_scopes(&k);
                return true;
            }
        }
        false
    }

    /// Inspects whether an evidence slice is fresh, stale, or unseen without mutating the ledger.
    #[allow(clippy::too_many_arguments, dead_code)]
    pub fn inspect_delta(
        &self,
        repo: &str,
        path: &str,
        symbol: Option<&str>,
        line_range: Option<(usize, usize)>,
        file_mtime_ns: Option<u128>,
        content_revision: u64,
        index_gen: u64,
        bytes: usize,
    ) -> (DeltaStatus, PendingEvidence) {
        let key: EvidenceKey = (
            repo.to_owned(),
            path.to_owned(),
            symbol.map(str::to_owned),
            line_range,
        );

        let status = if let Some(rec) = self.records.get(&key) {
            if file_mtime_ns.is_some()
                && rec.index_gen == index_gen
                && rec.file_mtime_ns == file_mtime_ns
                && rec.content_revision == content_revision
            {
                DeltaStatus::Cached
            } else if rec.index_gen != index_gen {
                DeltaStatus::StaleIndexGen
            } else {
                DeltaStatus::StaleFileMtime
            }
        } else {
            DeltaStatus::New
        };

        let pending = PendingEvidence {
            key,
            file_mtime_ns,
            content_revision,
            index_gen,
            bytes,
            status,
            scope: None,
        };
        (status, pending)
    }

    /// Commits previously inspected evidence deliveries, updating accounting and enforcing caps.
    #[allow(dead_code)]
    pub fn commit_delivered(&mut self, items: Vec<PendingEvidence>) {
        let mut scoped_batches: FxHashMap<(String, String), FxHashSet<EvidenceKey>> =
            FxHashMap::default();

        for item in items {
            if let Some(sc) = item.scope.as_ref() {
                scoped_batches
                    .entry((item.key.0.clone(), sc.clone()))
                    .or_default()
                    .insert(item.key.clone());
            }

            if item.status == DeltaStatus::Cached {
                self.bytes_saved = self.bytes_saved.saturating_add(item.bytes);
                if let Some(rec) = self.records.get_mut(&item.key) {
                    rec.hits = rec.hits.saturating_add(1);
                    if item.scope.is_some() {
                        rec.scope = item.scope;
                    }
                }
                continue;
            }

            self.bytes_delivered = self.bytes_delivered.saturating_add(item.bytes);

            if self.max_entries == 0 || item.bytes > self.max_bytes {
                if let Some(old) = self.records.remove(&item.key) {
                    self.accounted_bytes =
                        self.accounted_bytes.saturating_sub(old.bytes_delivered);
                    self.detach_key_from_all_scopes(&item.key);
                }
                continue;
            }

            if let Some(rec) = self.records.get_mut(&item.key) {
                rec.index_gen = item.index_gen;
                rec.file_mtime_ns = item.file_mtime_ns;
                rec.content_revision = item.content_revision;
                rec.scope = item.scope;
                rec.bytes_delivered = rec.bytes_delivered.saturating_add(item.bytes);
                self.accounted_bytes = self.accounted_bytes.saturating_add(item.bytes);

                while self.records.len() > self.max_entries || self.accounted_bytes > self.max_bytes
                {
                    if !self.evict_one_lowest_hit(Some(&item.key))
                        && !self.evict_one_lowest_hit(None)
                    {
                        break;
                    }
                }
                continue;
            }

            while self.records.len() >= self.max_entries
                || self.accounted_bytes.saturating_add(item.bytes) > self.max_bytes
            {
                if !self.evict_one_lowest_hit(None) {
                    break;
                }
            }

            let id = format_evidence_id(
                &item.key.0,
                &item.key.1,
                item.key.2.as_deref(),
                item.key.3,
            );
            let repo = item.key.0.clone();
            let path = item.key.1.clone();
            let symbol = item.key.2.clone();
            let line_range = item.key.3;
            self.accounted_bytes = self.accounted_bytes.saturating_add(item.bytes);
            self.records.insert(
                item.key,
                EvidenceRecord {
                    id,
                    repo,
                    path,
                    symbol,
                    line_range,
                    file_mtime_ns: item.file_mtime_ns,
                    content_revision: item.content_revision,
                    index_gen: item.index_gen,
                    bytes_delivered: item.bytes,
                    hits: 0,
                    scope: item.scope,
                },
            );
        }

        for ((repo, scope), keys) in scoped_batches {
            let retained: FxHashSet<EvidenceKey> = keys
                .into_iter()
                .filter(|k| self.records.contains_key(k))
                .collect();
            self.replace_scope_membership(&repo, &scope, retained);
        }
    }

    /// Checks whether an evidence slice is fresh, stale, or unseen, updating ledger accounting.
    #[cfg(test)]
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
        let (status, pending) = self.inspect_delta(
            repo,
            path,
            symbol,
            line_range,
            file_mtime_ns,
            0,
            index_gen,
            bytes,
        );
        self.commit_delivered(vec![pending]);
        status
    }

    /// Removes all recorded evidence entries belonging to `repo` and updates `accounted_bytes`.
    pub fn invalidate_repo(&mut self, repo: &str) {
        self.records.retain(|k, rec| {
            if k.0 == repo {
                self.accounted_bytes = self.accounted_bytes.saturating_sub(rec.bytes_delivered);
                false
            } else {
                true
            }
        });
        self.scope_members.retain(|(r, _), _| r != repo);
        self.record_scopes.retain(|k, _| k.0 != repo);
    }

    /// Removes all recorded evidence entries matching `(repo, path)` and updates `accounted_bytes`.
    #[allow(dead_code)]
    pub fn invalidate_path(&mut self, repo: &str, path: &str) {
        let mut removed_keys = Vec::new();
        self.records.retain(|k, rec| {
            if k.0 == repo && k.1 == path {
                self.accounted_bytes = self.accounted_bytes.saturating_sub(rec.bytes_delivered);
                removed_keys.push(k.clone());
                false
            } else {
                true
            }
        });
        for key in &removed_keys {
            self.detach_key_from_all_scopes(key);
        }
    }

    /// Removes recorded evidence entries matching `keys` and updates `accounted_bytes`.
    #[allow(dead_code)]
    pub fn remove_keys(&mut self, keys: &[EvidenceKey]) {
        for key in keys {
            if let Some(removed) = self.records.remove(key) {
                self.accounted_bytes = self
                    .accounted_bytes
                    .saturating_sub(removed.bytes_delivered);
            }
            self.detach_key_from_all_scopes(key);
        }
    }

    /// Returns deterministically sorted `(id, EvidenceKey)` pairs for `repo` tagged with `scope`.
    #[allow(dead_code)]
    pub fn scoped_ids_for_repo(&self, repo: &str, scope: &str) -> Vec<(String, EvidenceKey)> {
        let Some(members) = self.scope_members.get(&(repo.to_owned(), scope.to_owned())) else {
            return Vec::new();
        };
        let mut out: Vec<(String, EvidenceKey)> = members
            .iter()
            .filter_map(|k| self.records.get(k).map(|rec| (rec.id.clone(), k.clone())))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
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
            accounted_bytes: self.accounted_bytes,
            evictions: self.evictions,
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

    /// Loads ledger records from a TSV file, respecting `max_entries` and `max_bytes`.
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
            if !self.records.contains_key(&key) && self.records.len() >= self.max_entries {
                continue;
            }
            let existing_bytes = self.records.get(&key).map_or(0, |r| r.bytes_delivered);
            let projected_accounted = self
                .accounted_bytes
                .saturating_sub(existing_bytes)
                .saturating_add(rec.bytes_delivered);
            if projected_accounted > self.max_bytes {
                continue;
            }
            if let Some(prev) = self.records.insert(key, rec.clone()) {
                self.bytes_delivered = self.bytes_delivered.saturating_sub(prev.bytes_delivered);
                self.accounted_bytes = self.accounted_bytes.saturating_sub(prev.bytes_delivered);
            }
            self.bytes_delivered = self.bytes_delivered.saturating_add(rec.bytes_delivered);
            self.accounted_bytes = self.accounted_bytes.saturating_add(rec.bytes_delivered);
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
    out.push('\t');
    out.push_str(&rec.content_revision.to_string());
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
    let content_revision = match parts.next() {
        Some(rev_raw) => rev_raw.parse::<u64>().ok()?,
        None => 0,
    };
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
        content_revision,
        index_gen,
        bytes_delivered,
        hits,
        scope: None,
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
    pub repo_identities: FxHashMap<String, IndexIdentity>,
    #[allow(dead_code)]
    pub resync_required: FxHashSet<String>,
    #[allow(dead_code)]
    pub comp_cache: CompositionalCache,
    #[allow(dead_code)]
    pub memory: TaskMemoryStore,
    #[allow(dead_code)]
    pub low_conf_streak: u32,
    #[allow(dead_code)]
    pub next_seq: ResponseSeq,
    #[allow(dead_code)]
    pub created_epoch_s: u64,
    #[allow(dead_code)]
    pub last_active_epoch_s: u64,
    #[allow(dead_code)]
    pub ttl_secs: u64,
    #[allow(dead_code)]
    pub active_repo: Option<std::path::PathBuf>,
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
            repo_identities: FxHashMap::default(),
            resync_required: FxHashSet::default(),
            comp_cache: CompositionalCache::default(),
            memory: TaskMemoryStore::default(),
            low_conf_streak: 0,
            next_seq: ResponseSeq(0),
            created_epoch_s: 0,
            last_active_epoch_s: 0,
            ttl_secs: DEFAULT_SESSION_TTL_SECS,
            active_repo: None,
        }
    }

    /// Increments and returns the monotonic per-session response sequence number.
    #[allow(dead_code)]
    pub fn advance_seq(&mut self) -> ResponseSeq {
        self.next_seq.0 = self.next_seq.0.saturating_add(1);
        self.next_seq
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

    /// Updates the recorded [`IndexIdentity`] and generation counter for `repo`.
    #[allow(dead_code)]
    pub fn set_repo_identity(&mut self, repo: &str, generation: u64, content_fingerprint: u64) {
        self.repo_gens.insert(repo.to_owned(), generation);
        self.repo_identities.insert(
            repo.to_owned(),
            IndexIdentity {
                repo_key: repo.to_owned(),
                generation: IndexGeneration(generation),
                content_fingerprint,
            },
        );
    }

    /// Returns the recorded [`IndexIdentity`] for `repo`, if present.
    #[allow(dead_code)]
    pub fn repo_identity(&self, repo: &str) -> Option<&IndexIdentity> {
        self.repo_identities.get(repo)
    }

    /// Marks `repo` as requiring a full context resync on the next delta response.
    #[allow(dead_code)]
    pub fn mark_resync_required(&mut self, repo: &str) {
        self.resync_required.insert(repo.to_owned());
    }

    /// Returns `true` if `repo` is currently marked as requiring a full resync.
    #[allow(dead_code)]
    pub fn is_resync_required(&self, repo: &str) -> bool {
        self.resync_required.contains(repo)
    }

    /// Clears the resync-required flag for `repo`, returning `true` if it was set.
    #[allow(dead_code)]
    pub fn clear_resync_required(&mut self, repo: &str) -> bool {
        self.resync_required.remove(repo)
    }

    /// Invalidates cached compositional fragments and marks resync required if the recorded
    /// identity for `repo` differs from `(new_gen, new_fingerprint)`.
    #[allow(dead_code)]
    pub fn invalidate_if_identity_changed(
        &mut self,
        repo: &str,
        new_gen: u64,
        new_fingerprint: u64,
    ) -> bool {
        let changed = self
            .repo_identities
            .get(repo)
            .is_some_and(|id| id.generation.0 != new_gen || id.content_fingerprint != new_fingerprint);
        if changed {
            self.comp_cache.invalidate_repo(repo);
            self.mark_resync_required(repo);
            true
        } else {
            false
        }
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

/// Resource and lifetime limits enforced by [`SessionManager`].
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionLimits {
    pub max_sessions: usize,
    pub max_ledger_entries: usize,
    pub max_ledger_bytes: usize,
    pub default_ttl_secs: u64,
}

impl Default for SessionLimits {
    fn default() -> Self {
        Self {
            max_sessions: DEFAULT_MAX_SESSIONS,
            max_ledger_entries: MAX_LEDGER_ENTRIES,
            max_ledger_bytes: MAX_LEDGER_BYTES,
            default_ttl_secs: DEFAULT_SESSION_TTL_SECS,
        }
    }
}

/// Privacy-preserving aggregate observability metrics for [`SessionManager`].
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionManagerMetrics {
    pub active_sessions: usize,
    pub total_opened: u64,
    pub total_closed: u64,
    pub total_expired: u64,
    pub total_evicted: u64,
    pub total_accounted_bytes: usize,
    pub total_ledger_evictions: u64,
    pub total_queries: u64,
}

/// Manages concurrent session lifecycles with monotonic IDs, TTL expiration, and bounded eviction.
#[allow(dead_code)]
#[derive(Debug)]
pub struct SessionManager {
    next_id: u64,
    sessions: FxHashMap<u64, SessionState>,
    limits: SessionLimits,
    total_opened: u64,
    total_closed: u64,
    total_expired: u64,
    total_evicted: u64,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionManager {
    /// Creates an empty [`SessionManager`] with [`SessionLimits::default()`].
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self::with_limits(SessionLimits::default())
    }

    /// Creates an empty [`SessionManager`] enforcing `limits` (clamping `max_sessions >= 1`).
    #[allow(dead_code)]
    pub fn with_limits(mut limits: SessionLimits) -> Self {
        limits.max_sessions = limits.max_sessions.max(1);
        Self {
            next_id: 1,
            sessions: FxHashMap::default(),
            limits,
            total_opened: 0,
            total_closed: 0,
            total_expired: 0,
            total_evicted: 0,
        }
    }

    /// Returns the configured [`SessionLimits`] for this manager.
    #[allow(dead_code)]
    pub fn limits(&self) -> SessionLimits {
        self.limits
    }

    /// Opens a new isolated session with a strictly monotonic [`SessionId`].
    ///
    /// When at `max_sessions` capacity, expired sessions are evicted first; if still full,
    /// the session with the oldest `last_active_epoch_s` is evicted.
    #[allow(dead_code)]
    pub fn open(&mut self, ttl_secs: Option<u64>, now_s: u64) -> SessionId {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);

        let max_sessions = self.limits.max_sessions.max(1);
        if self.sessions.len() >= max_sessions {
            let before_expire = self.sessions.len();
            self.sessions.retain(|_, s| {
                !(s.ttl_secs > 0 && now_s.saturating_sub(s.last_active_epoch_s) > s.ttl_secs)
            });
            let expired_removed = before_expire.saturating_sub(self.sessions.len()) as u64;
            self.total_expired = self.total_expired.saturating_add(expired_removed);

            while self.sessions.len() >= max_sessions {
                let Some(oldest_id) = self
                    .sessions
                    .iter()
                    .min_by_key(|(sid, s)| (s.last_active_epoch_s, **sid))
                    .map(|(sid, _)| *sid)
                else {
                    break;
                };
                if self.sessions.remove(&oldest_id).is_some() {
                    self.total_evicted = self.total_evicted.saturating_add(1);
                }
            }
        }

        let mut state = SessionState::new(format!("sess-{id}"));
        state.ledger = ContextLedger::with_limits(
            self.limits.max_ledger_entries,
            self.limits.max_ledger_bytes,
        );
        state.created_epoch_s = now_s;
        state.last_active_epoch_s = now_s;
        state.ttl_secs = ttl_secs.unwrap_or(self.limits.default_ttl_secs);
        self.sessions.insert(id, state);
        self.total_opened = self.total_opened.saturating_add(1);

        SessionId(id)
    }

    /// Looks up a mutable session by [`SessionId`], enforcing TTL expiration and updating activity.
    #[allow(dead_code)]
    pub fn get_mut(
        &mut self,
        id: SessionId,
        now_s: u64,
    ) -> Result<&mut SessionState, SessionLookupError> {
        let is_expired = match self.sessions.get(&id.0) {
            None => return Err(SessionLookupError::Unknown(id.0)),
            Some(s) => s.ttl_secs > 0 && now_s.saturating_sub(s.last_active_epoch_s) > s.ttl_secs,
        };
        if is_expired {
            if self.sessions.remove(&id.0).is_some() {
                self.total_expired = self.total_expired.saturating_add(1);
            }
            return Err(SessionLookupError::Expired(id.0));
        }

        let state = self
            .sessions
            .get_mut(&id.0)
            .ok_or(SessionLookupError::Unknown(id.0))?;
        state.last_active_epoch_s = now_s;
        Ok(state)
    }

    /// Closes and removes an active session, returning `Unknown` if absent.
    #[allow(dead_code)]
    pub fn close(&mut self, id: SessionId) -> Result<(), SessionLookupError> {
        if self.sessions.remove(&id.0).is_some() {
            self.total_closed = self.total_closed.saturating_add(1);
            Ok(())
        } else {
            Err(SessionLookupError::Unknown(id.0))
        }
    }

    /// Returns the number of currently stored sessions.
    #[allow(dead_code)]
    pub fn active_count(&self) -> usize {
        self.sessions.len()
    }

    /// Returns aggregate, privacy-preserving metrics across active sessions.
    #[allow(dead_code)]
    pub fn metrics(&self) -> SessionManagerMetrics {
        let mut total_accounted_bytes: usize = 0;
        let mut total_ledger_evictions: u64 = 0;
        let mut total_queries: u64 = 0;
        for state in self.sessions.values() {
            let summary = state.ledger.summary();
            total_accounted_bytes = total_accounted_bytes.saturating_add(summary.accounted_bytes);
            total_ledger_evictions = total_ledger_evictions.saturating_add(summary.evictions);
            total_queries = total_queries.saturating_add(summary.queries_count);
        }
        SessionManagerMetrics {
            active_sessions: self.sessions.len(),
            total_opened: self.total_opened,
            total_closed: self.total_closed,
            total_expired: self.total_expired,
            total_evicted: self.total_evicted,
            total_accounted_bytes,
            total_ledger_evictions,
            total_queries,
        }
    }

    /// Returns the current wall-clock time in whole seconds since `UNIX_EPOCH`.
    #[allow(dead_code)]
    pub fn now_epoch_s() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }
}

/// Protocol version emitted by [`DeltaEnvelope`].
#[allow(dead_code)]
pub const CONTEXT_DELTA_PROTOCOL_VERSION: u32 = 1;

/// Delivery mode for a stateful [`DeltaEnvelope`] response.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaMode {
    Full,
    Delta,
}

/// Input evidence descriptor evaluated against a [`ContextLedger`] for scoped delta computation.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedEvidenceInput {
    pub path: String,
    pub symbol: Option<String>,
    pub line_range: Option<(usize, usize)>,
    pub file_mtime_ns: Option<u128>,
    pub content_revision: u64,
    pub payload: String,
}

/// Single added or updated evidence entry serialized inside a [`DeltaEnvelope`].
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaItem {
    pub id: String,
    pub path: String,
    pub symbol: Option<String>,
    pub revision: u64,
    pub payload: String,
}

/// Structured stateful context delta envelope with sequence continuity and resync signaling.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaEnvelope {
    pub protocol_version: u32,
    pub generation: u64,
    pub sequence: u64,
    pub mode: DeltaMode,
    pub scope: Option<String>,
    pub added: Vec<DeltaItem>,
    pub updated: Vec<DeltaItem>,
    pub removed: Vec<String>,
    pub unchanged_count: usize,
    pub requires_resync: bool,
}

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    out.push_str(&crate::json::escape_str(s));
    out.push('"');
}

fn push_opt_json_str(out: &mut String, val: Option<&str>) {
    match val {
        Some(s) => push_json_str(out, s),
        None => out.push_str("null"),
    }
}

fn push_delta_items_json(out: &mut String, items: &[DeltaItem]) {
    out.push('[');
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"id\":");
        push_json_str(out, &item.id);
        out.push_str(",\"path\":");
        push_json_str(out, &item.path);
        out.push_str(",\"symbol\":");
        push_opt_json_str(out, item.symbol.as_deref());
        out.push_str(",\"revision\":");
        out.push_str(&item.revision.to_string());
        out.push_str(",\"payload\":");
        push_json_str(out, &item.payload);
        out.push('}');
    }
    out.push(']');
}

impl DeltaEnvelope {
    /// Serializes this envelope to a compact RFC 8259 JSON string without external dependencies.
    #[allow(dead_code)]
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(256);
        out.push_str("{\"protocol_version\":");
        out.push_str(&self.protocol_version.to_string());
        out.push_str(",\"generation\":");
        out.push_str(&self.generation.to_string());
        out.push_str(",\"sequence\":");
        out.push_str(&self.sequence.to_string());
        out.push_str(",\"mode\":");
        push_json_str(
            &mut out,
            match self.mode {
                DeltaMode::Full => "full",
                DeltaMode::Delta => "delta",
            },
        );
        out.push_str(",\"scope\":");
        push_opt_json_str(&mut out, self.scope.as_deref());
        out.push_str(",\"added\":");
        push_delta_items_json(&mut out, &self.added);
        out.push_str(",\"updated\":");
        push_delta_items_json(&mut out, &self.updated);
        out.push_str(",\"removed\":[");
        for (idx, id) in self.removed.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            push_json_str(&mut out, id);
        }
        out.push_str("],\"unchanged_count\":");
        out.push_str(&self.unchanged_count.to_string());
        out.push_str(",\"requires_resync\":");
        out.push_str(if self.requires_resync { "true" } else { "false" });
        out.push('}');
        out
    }
}

/// Computes a pure context delta against `ledger`, returning the envelope, staged deliveries,
/// and any out-of-scope ledger keys to remove on commit.
#[allow(clippy::too_many_arguments, dead_code)]
pub fn compute_context_delta(
    ledger: &ContextLedger,
    repo: &str,
    index_gen: u64,
    current_seq: u64,
    ack_seq: Option<u64>,
    force_full: bool,
    scope: Option<&str>,
    items: &[ScopedEvidenceInput],
) -> (DeltaEnvelope, Vec<PendingEvidence>, Vec<EvidenceKey>) {
    compute_context_delta_checked(
        ledger,
        repo,
        index_gen,
        current_seq,
        ack_seq,
        force_full,
        false,
        scope,
        items,
    )
}

/// Computes a pure context delta against `ledger`, forcing a full resync when
/// `continuity_broken` is `true`.
#[allow(clippy::too_many_arguments, dead_code)]
pub fn compute_context_delta_checked(
    ledger: &ContextLedger,
    repo: &str,
    index_gen: u64,
    current_seq: u64,
    ack_seq: Option<u64>,
    force_full: bool,
    continuity_broken: bool,
    scope: Option<&str>,
    items: &[ScopedEvidenceInput],
) -> (DeltaEnvelope, Vec<PendingEvidence>, Vec<EvidenceKey>) {
    let next_seq = current_seq.saturating_add(1);
    let resync_needed =
        continuity_broken || (!force_full && current_seq > 0 && ack_seq != Some(current_seq));
    let is_full = force_full || resync_needed;
    let mode = if is_full {
        DeltaMode::Full
    } else {
        DeltaMode::Delta
    };

    let mut added = Vec::new();
    let mut updated = Vec::new();
    let mut unchanged_count = 0usize;
    let mut pending_items = Vec::with_capacity(items.len());
    let mut current_ids = FxHashSet::default();

    for item in items {
        let id = format_evidence_id(
            repo,
            &item.path,
            item.symbol.as_deref(),
            item.line_range,
        );
        current_ids.insert(id.clone());

        let (status, mut pending) = ledger.inspect_delta(
            repo,
            &item.path,
            item.symbol.as_deref(),
            item.line_range,
            item.file_mtime_ns,
            item.content_revision,
            index_gen,
            item.payload.len(),
        );
        pending.scope = scope.map(str::to_owned);

        let delta_item = || DeltaItem {
            id: id.clone(),
            path: item.path.clone(),
            symbol: item.symbol.clone(),
            revision: item.content_revision,
            payload: item.payload.clone(),
        };

        if is_full {
            // Full/resync responses re-send every item in `added`, so cached entries must
            // be accounted as delivered rather than saved.
            if pending.status == DeltaStatus::Cached {
                pending.status = DeltaStatus::StaleIndexGen;
            }
            added.push(delta_item());
        } else {
            match status {
                DeltaStatus::New => added.push(delta_item()),
                DeltaStatus::StaleIndexGen | DeltaStatus::StaleFileMtime => {
                    updated.push(delta_item());
                }
                DeltaStatus::Cached => {
                    unchanged_count = unchanged_count.saturating_add(1);
                }
            }
        }
        pending_items.push(pending);
    }

    let mut removed = Vec::new();
    let mut removed_keys = Vec::new();
    if let Some(sc) = scope {
        for (id, key) in ledger.scoped_ids_for_repo(repo, sc) {
            if !current_ids.contains(&id) {
                removed.push(id);
                if ledger.scope_count_for_key(&key) <= 1 {
                    removed_keys.push(key);
                }
            }
        }
    }

    let envelope = DeltaEnvelope {
        protocol_version: CONTEXT_DELTA_PROTOCOL_VERSION,
        generation: index_gen,
        sequence: next_seq,
        mode,
        scope: scope.map(str::to_owned),
        added,
        updated,
        removed,
        unchanged_count,
        requires_resync: resync_needed,
    };

    (envelope, pending_items, removed_keys)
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

/// Computes a deterministic 64-bit FNV-1a content revision hash of a file, or `None` if unreadable.
#[allow(dead_code)]
pub fn file_content_revision(path: &Path) -> Option<u64> {
    let bytes = fs::read(path).ok()?;
    Some(fnv1a64_bytes(&[&bytes]))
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
            DeltaStatus::StaleFileMtime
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

    #[test]
    fn fnv1a64_bytes_is_deterministic_and_delimited() {
        assert_eq!(fnv1a64_bytes(&[]), 0xcbf29ce484222325);

        let h1 = fnv1a64_bytes(&[b"repo_a", b"src/session.rs", b"1"]);
        let h2 = fnv1a64_bytes(&[b"repo_a", b"src/session.rs", b"1"]);
        assert_eq!(h1, h2);

        // 0xff delimiter prevents boundary collisions between adjacent slices.
        assert_ne!(
            fnv1a64_bytes(&[b"ab", b"c"]),
            fnv1a64_bytes(&[b"a", b"bc"])
        );
        assert_ne!(fnv1a64_bytes(&[b"a", b""]), fnv1a64_bytes(&[b"a"]));
        assert_ne!(
            fnv1a64_bytes(&[b"repo_a", b"repo_b"]),
            fnv1a64_bytes(&[b"repo_b", b"repo_a"])
        );
    }

    #[test]
    fn session_state_index_identity_isolation_between_repos() {
        let mut session = SessionState::new("sess-identity-iso");
        assert_eq!(session.repo_identity("repo_a"), None);
        assert_eq!(session.repo_identity("repo_b"), None);
        assert_eq!(session.repo_generation("repo_a"), 0);
        assert_eq!(session.repo_generation("repo_b"), 0);

        let fp_a = fnv1a64_bytes(&[b"repo_a", b"v1"]);
        let fp_b = fnv1a64_bytes(&[b"repo_b", b"v2"]);

        session.set_repo_identity("repo_a", 4, fp_a);
        assert_eq!(session.repo_generation("repo_a"), 4);
        assert_eq!(
            session.repo_identity("repo_a"),
            Some(&IndexIdentity {
                repo_key: "repo_a".to_string(),
                generation: IndexGeneration(4),
                content_fingerprint: fp_a,
            })
        );
        assert_eq!(session.repo_identity("repo_b"), None);
        assert_eq!(session.repo_generation("repo_b"), 0);

        session.set_repo_identity("repo_b", 9, fp_b);
        assert_eq!(session.repo_generation("repo_b"), 9);
        assert_eq!(
            session.repo_identity("repo_b"),
            Some(&IndexIdentity {
                repo_key: "repo_b".to_string(),
                generation: IndexGeneration(9),
                content_fingerprint: fp_b,
            })
        );
        // Updating repo_b leaves repo_a intact.
        assert_eq!(session.repo_generation("repo_a"), 4);
        assert_eq!(
            session.repo_identity("repo_a"),
            Some(&IndexIdentity {
                repo_key: "repo_a".to_string(),
                generation: IndexGeneration(4),
                content_fingerprint: fp_a,
            })
        );

        let fp_a2 = fnv1a64_bytes(&[b"repo_a", b"v2"]);
        session.set_repo_identity("repo_a", 5, fp_a2);
        assert_eq!(session.repo_generation("repo_a"), 5);
        assert_eq!(
            session.repo_identity("repo_a").map(|id| id.content_fingerprint),
            Some(fp_a2)
        );
        assert_eq!(session.repo_generation("repo_b"), 9);
        assert_eq!(
            session.repo_identity("repo_b").map(|id| id.content_fingerprint),
            Some(fp_b)
        );
    }

    #[test]
    fn session_manager_isolates_state_and_response_seq() {
        let mut mgr = SessionManager::new();
        assert_eq!(mgr.active_count(), 0);

        let s1 = mgr.open(None, 100);
        let s2 = mgr.open(Some(120), 105);
        assert_ne!(s1, s2);
        assert_eq!(mgr.active_count(), 2);

        {
            let st1 = mgr.get_mut(s1, 110).unwrap();
            assert_eq!(st1.ttl_secs, DEFAULT_SESSION_TTL_SECS);
            assert_eq!(st1.created_epoch_s, 100);
            assert_eq!(st1.last_active_epoch_s, 110);
            assert_eq!(st1.next_seq, ResponseSeq(0));
            assert_eq!(st1.advance_seq(), ResponseSeq(1));
            assert_eq!(st1.advance_seq(), ResponseSeq(2));
            st1.set_repo_generation("repo_a", 7);
            st1.ledger
                .check_and_record("repo_a", "src/a.rs", None, None, Some(1), 7, 64);
        }

        {
            let st2 = mgr.get_mut(s2, 115).unwrap();
            assert_eq!(st2.ttl_secs, 120);
            assert_eq!(st2.created_epoch_s, 105);
            assert_eq!(st2.last_active_epoch_s, 115);
            assert_eq!(st2.next_seq, ResponseSeq(0));
            assert_eq!(st2.advance_seq(), ResponseSeq(1));
            assert_eq!(st2.repo_generation("repo_a"), 0);
            assert!(!st2.ledger.has_path("repo_a", "src/a.rs"));
        }

        let st1_again = mgr.get_mut(s1, 120).unwrap();
        assert_eq!(st1_again.next_seq, ResponseSeq(2));
        assert_eq!(st1_again.repo_generation("repo_a"), 7);
    }

    #[test]
    fn session_manager_monotonic_ids_never_reuse_closed_or_expired() {
        let mut mgr = SessionManager::new();

        let s1 = mgr.open(Some(10), 100);
        let s2 = mgr.open(Some(10), 100);
        let s3 = mgr.open(Some(10), 100);
        assert_eq!(s1, SessionId(1));
        assert_eq!(s2, SessionId(2));
        assert_eq!(s3, SessionId(3));

        // Close s2 and expire s1; subsequent opens must strictly advance past s3.
        mgr.close(s2).unwrap();
        assert_eq!(mgr.get_mut(s1, 111).unwrap_err(), SessionLookupError::Expired(1));

        let s4 = mgr.open(Some(10), 111);
        let s5 = mgr.open(Some(10), 111);
        assert_eq!(s4, SessionId(4));
        assert_eq!(s5, SessionId(5));
        assert_eq!(mgr.active_count(), 3);
    }

    #[test]
    fn session_manager_unknown_expired_and_eviction() {
        let mut mgr = SessionManager::with_limits(SessionLimits {
            max_sessions: 2,
            ..SessionLimits::default()
        });

        assert_eq!(
            mgr.get_mut(SessionId(99), 10).unwrap_err(),
            SessionLookupError::Unknown(99)
        );
        assert_eq!(mgr.close(SessionId(99)), Err(SessionLookupError::Unknown(99)));
        assert_eq!(
            SessionLookupError::Unknown(99).to_string(),
            "unknown session: 99"
        );
        assert_eq!(
            SessionLookupError::Expired(7).to_string(),
            "expired session: 7"
        );

        let a = mgr.open(Some(10), 100);
        let b = mgr.open(Some(100), 100);
        assert_eq!(mgr.active_count(), 2);

        // Touch b so b is still active while a expires at t=115.
        assert!(mgr.get_mut(b, 115).is_ok());

        // Opening c at capacity evicts expired session a first, preserving b.
        let c = mgr.open(Some(100), 115);
        assert_eq!(mgr.active_count(), 2);
        assert_eq!(
            mgr.get_mut(a, 115).unwrap_err(),
            SessionLookupError::Unknown(a.0)
        );
        assert!(mgr.get_mut(b, 116).is_ok());
        assert!(mgr.get_mut(c, 117).is_ok());

        // At t=118 neither b (last_active=116) nor c (last_active=117) is expired;
        // opening d evicts oldest last_active_epoch_s (b).
        let d = mgr.open(Some(100), 118);
        assert_eq!(mgr.active_count(), 2);
        assert_eq!(
            mgr.get_mut(b, 118).unwrap_err(),
            SessionLookupError::Unknown(b.0)
        );
        assert!(mgr.get_mut(c, 118).is_ok());
        assert!(mgr.get_mut(d, 118).is_ok());

        // Closing removes session; second close returns Unknown.
        mgr.close(c).unwrap();
        assert_eq!(mgr.close(c), Err(SessionLookupError::Unknown(c.0)));
        assert_eq!(mgr.active_count(), 1);
        assert!(SessionManager::now_epoch_s() > 0);
    }

    #[test]
    fn ledger_inspect_delta_without_commit_records_nothing() {
        let mut ledger = ContextLedger::default();

        let (status1, pending1) = ledger.inspect_delta(
            "repo-a",
            "src/lib.rs",
            Some("foo"),
            Some((1, 10)),
            Some(100),
            7,
            1,
            256,
        );
        assert_eq!(status1, DeltaStatus::New);
        assert_eq!(ledger.summary(), LedgerSummary::default());
        assert!(!ledger.has_path("repo-a", "src/lib.rs"));

        // Inspecting again without committing still reports New and leaves ledger empty.
        let (status2, _pending2) = ledger.inspect_delta(
            "repo-a",
            "src/lib.rs",
            Some("foo"),
            Some((1, 10)),
            Some(100),
            7,
            1,
            256,
        );
        assert_eq!(status2, DeltaStatus::New);
        assert_eq!(ledger.summary(), LedgerSummary::default());

        // Committing the staged item records it cleanly.
        ledger.commit_delivered(vec![pending1]);
        let summary = ledger.summary();
        assert_eq!(summary.entries, 1);
        assert_eq!(summary.bytes_delivered, 256);
        assert_eq!(summary.accounted_bytes, 256);
        assert_eq!(summary.evictions, 0);
        assert!(ledger.has_path("repo-a", "src/lib.rs"));
    }

    #[test]
    fn ledger_with_limits_byte_budget_eviction_and_oversized_item() {
        let mut ledger = ContextLedger::with_limits(100, 200);

        // Hot entry (80 bytes, 2 hits) should survive byte-budget evictions.
        let (s_hot, p_hot) =
            ledger.inspect_delta("r", "hot.rs", None, None, Some(1), 1, 1, 80);
        assert_eq!(s_hot, DeltaStatus::New);
        ledger.commit_delivered(vec![p_hot]);

        for _ in 0..2 {
            let (s_hit, p_hit) =
                ledger.inspect_delta("r", "hot.rs", None, None, Some(1), 1, 1, 80);
            assert_eq!(s_hit, DeltaStatus::Cached);
            ledger.commit_delivered(vec![p_hit]);
        }

        // Cold entry (80 bytes, 0 hits): total 160 <= 200.
        let (_, p_cold1) =
            ledger.inspect_delta("r", "cold1.rs", None, None, Some(1), 1, 1, 80);
        ledger.commit_delivered(vec![p_cold1]);
        assert_eq!(ledger.summary().accounted_bytes, 160);
        assert_eq!(ledger.summary().evictions, 0);

        // Adding another 80-byte entry (160 + 80 = 240 > 200) must evict cold1.rs.
        let (_, p_cold2) =
            ledger.inspect_delta("r", "cold2.rs", None, None, Some(1), 1, 1, 80);
        ledger.commit_delivered(vec![p_cold2]);

        let summary = ledger.summary();
        assert!(summary.accounted_bytes <= 200);
        assert_eq!(summary.accounted_bytes, 160);
        assert_eq!(summary.entries, 2);
        assert!(summary.evictions >= 1);
        assert_eq!(summary.evictions, 1);
        assert!(!ledger.has_path("r", "cold1.rs"));
        assert!(ledger.has_path("r", "hot.rs"));
        assert!(ledger.has_path("r", "cold2.rs"));

        // Single item exceeding max_bytes (250 > 200) is skipped from storage.
        let (s_huge, p_huge) =
            ledger.inspect_delta("r", "huge.rs", None, None, Some(1), 1, 1, 250);
        assert_eq!(s_huge, DeltaStatus::New);
        ledger.commit_delivered(vec![p_huge]);
        assert!(ledger.summary().accounted_bytes <= 200);
        assert!(!ledger.has_path("r", "huge.rs"));
    }

    #[test]
    fn ledger_content_revision_mismatch_invalidates_cached() {
        let mut ledger = ContextLedger::default();

        let (s1, p1) = ledger.inspect_delta(
            "repo-a",
            "src/session.rs",
            Some("inspect_delta"),
            Some((10, 40)),
            Some(5000),
            42,
            3,
            300,
        );
        assert_eq!(s1, DeltaStatus::New);
        ledger.commit_delivered(vec![p1]);

        // Exact same mtime, index_gen, and content_revision -> Cached.
        let (s2, p2) = ledger.inspect_delta(
            "repo-a",
            "src/session.rs",
            Some("inspect_delta"),
            Some((10, 40)),
            Some(5000),
            42,
            3,
            300,
        );
        assert_eq!(s2, DeltaStatus::Cached);
        ledger.commit_delivered(vec![p2]);

        // Same mtime and index_gen, but changed content_revision -> invalidated (not Cached).
        let (s3, p3) = ledger.inspect_delta(
            "repo-a",
            "src/session.rs",
            Some("inspect_delta"),
            Some((10, 40)),
            Some(5000),
            43,
            3,
            320,
        );
        assert_eq!(s3, DeltaStatus::StaleFileMtime);
        ledger.commit_delivered(vec![p3]);

        // Matching updated content_revision -> Cached again.
        let (s4, p4) = ledger.inspect_delta(
            "repo-a",
            "src/session.rs",
            Some("inspect_delta"),
            Some((10, 40)),
            Some(5000),
            43,
            3,
            320,
        );
        assert_eq!(s4, DeltaStatus::Cached);
        ledger.commit_delivered(vec![p4]);

        let summary = ledger.summary();
        assert_eq!(summary.entries, 1);
        assert_eq!(summary.bytes_delivered, 620);
        assert_eq!(summary.bytes_saved, 620);
        assert_eq!(summary.accounted_bytes, 620);
    }

    #[test]
    fn ledger_invalidate_path_and_repo_update_accounted_bytes_and_tsv_revision() {
        let mut ledger = ContextLedger::default();
        let (_, p1) = ledger.inspect_delta("repo-a", "a.rs", None, None, Some(1), 11, 1, 100);
        let (_, p2) = ledger.inspect_delta("repo-a", "b.rs", None, None, Some(1), 22, 1, 150);
        let (_, p3) = ledger.inspect_delta("repo-b", "c.rs", None, None, Some(1), 33, 1, 200);
        ledger.commit_delivered(vec![p1, p2, p3]);
        assert_eq!(ledger.summary().accounted_bytes, 450);

        ledger.invalidate_path("repo-a", "a.rs");
        assert!(!ledger.has_path("repo-a", "a.rs"));
        assert!(ledger.has_path("repo-a", "b.rs"));
        assert_eq!(ledger.summary().accounted_bytes, 350);

        let dir = make_temp_dir("ledger_rev_tsv");
        let tsv = dir.join("rev.tsv");
        ledger.save_to_tsv(&tsv).unwrap();

        let mut loaded = ContextLedger::default();
        assert_eq!(loaded.load_from_tsv(&tsv).unwrap(), 2);
        assert_eq!(loaded.summary().accounted_bytes, 350);
        // Matching content_revision 22 -> Cached; mismatched -> stale.
        let (s_match, _) = loaded.inspect_delta("repo-a", "b.rs", None, None, Some(1), 22, 1, 150);
        assert_eq!(s_match, DeltaStatus::Cached);
        let (s_diff, _) = loaded.inspect_delta("repo-a", "b.rs", None, None, Some(1), 99, 1, 150);
        assert_eq!(s_diff, DeltaStatus::StaleFileMtime);

        loaded.invalidate_repo("repo-a");
        assert_eq!(loaded.summary().accounted_bytes, 200);
        loaded.invalidate_repo("repo-b");
        assert_eq!(loaded.summary().accounted_bytes, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn context_delta_full_to_delta_and_state_equivalence() {
        use std::collections::BTreeMap;

        let mut ledger = ContextLedger::default();
        let initial = vec![
            ScopedEvidenceInput {
                path: "src/a.rs".to_owned(),
                symbol: Some("alpha".to_owned()),
                line_range: Some((1, 10)),
                file_mtime_ns: Some(100),
                content_revision: 1,
                payload: "fn alpha() {}\n".to_owned(),
            },
            ScopedEvidenceInput {
                path: "src/b.rs".to_owned(),
                symbol: None,
                line_range: None,
                file_mtime_ns: Some(200),
                content_revision: 1,
                payload: "pub struct B;\n".to_owned(),
            },
        ];

        let (env1, pending1, rem1) = compute_context_delta(
            &ledger,
            "repo",
            1,
            0,
            None,
            true,
            Some("scope-main"),
            &initial,
        );
        assert_eq!(env1.protocol_version, CONTEXT_DELTA_PROTOCOL_VERSION);
        assert_eq!(env1.generation, 1);
        assert_eq!(env1.sequence, 1);
        assert_eq!(env1.mode, DeltaMode::Full);
        assert!(!env1.requires_resync);
        assert_eq!(env1.added.len(), 2);
        assert!(env1.updated.is_empty());
        assert!(env1.removed.is_empty());
        assert_eq!(env1.unchanged_count, 0);
        assert!(rem1.is_empty());

        let mut client_view: BTreeMap<String, (String, Option<String>, u64, String)> =
            BTreeMap::new();
        let apply_env = |view: &mut BTreeMap<String, (String, Option<String>, u64, String)>,
                         env: &DeltaEnvelope| {
            if env.mode == DeltaMode::Full {
                view.clear();
            }
            for item in &env.added {
                view.insert(
                    item.id.clone(),
                    (
                        item.path.clone(),
                        item.symbol.clone(),
                        item.revision,
                        item.payload.clone(),
                    ),
                );
            }
            for item in &env.updated {
                view.insert(
                    item.id.clone(),
                    (
                        item.path.clone(),
                        item.symbol.clone(),
                        item.revision,
                        item.payload.clone(),
                    ),
                );
            }
            for id in &env.removed {
                view.remove(id);
            }
        };

        apply_env(&mut client_view, &env1);
        ledger.commit_delivered(pending1);
        ledger.remove_keys(&rem1);

        // Next turn: a.rs unchanged, b.rs updated, c.rs added.
        let next = vec![
            initial[0].clone(),
            ScopedEvidenceInput {
                path: "src/b.rs".to_owned(),
                symbol: None,
                line_range: None,
                file_mtime_ns: Some(250),
                content_revision: 2,
                payload: "pub struct B { x: i32 }\n".to_owned(),
            },
            ScopedEvidenceInput {
                path: "src/c.rs".to_owned(),
                symbol: Some("gamma\"quoted\n".to_owned()),
                line_range: None,
                file_mtime_ns: Some(300),
                content_revision: 1,
                payload: "let s = \"hi\\n\";\n".to_owned(),
            },
        ];

        let (env2, pending2, rem2) = compute_context_delta(
            &ledger,
            "repo",
            1,
            env1.sequence,
            Some(env1.sequence),
            false,
            Some("scope-main"),
            &next,
        );
        assert_eq!(env2.sequence, 2);
        assert_eq!(env2.mode, DeltaMode::Delta);
        assert!(!env2.requires_resync);
        assert_eq!(env2.unchanged_count, 1);
        assert_eq!(env2.added.len(), 1);
        assert_eq!(env2.added[0].path, "src/c.rs");
        assert_eq!(env2.updated.len(), 1);
        assert_eq!(env2.updated[0].path, "src/b.rs");
        assert!(env2.removed.is_empty());
        assert!(rem2.is_empty());

        // Verify valid RFC 8259 JSON serialization with escaping.
        let json_text = env2.to_json();
        let parsed = crate::json::parse(&json_text).expect("valid delta JSON");
        assert_eq!(parsed.get("mode").and_then(|v| v.as_str()), Some("delta"));
        assert_eq!(
            parsed.get("scope").and_then(|v| v.as_str()),
            Some("scope-main")
        );
        assert_eq!(
            parsed.get("unchanged_count").and_then(|v| v.as_usize()),
            Some(1)
        );
        assert_eq!(
            parsed.get("requires_resync").and_then(|v| v.as_bool()),
            Some(false)
        );
        let crate::json::Value::Arr(added_arr) = parsed.get("added").expect("added array") else {
            panic!("expected added array");
        };
        assert_eq!(
            added_arr[0].get("symbol").and_then(|v| v.as_str()),
            Some("gamma\"quoted\n")
        );

        apply_env(&mut client_view, &env2);
        ledger.commit_delivered(pending2);
        ledger.remove_keys(&rem2);

        let expected: BTreeMap<String, (String, Option<String>, u64, String)> = next
            .iter()
            .map(|item| {
                let id = format_evidence_id(
                    "repo",
                    &item.path,
                    item.symbol.as_deref(),
                    item.line_range,
                );
                (
                    id,
                    (
                        item.path.clone(),
                        item.symbol.clone(),
                        item.content_revision,
                        item.payload.clone(),
                    ),
                )
            })
            .collect();
        assert_eq!(client_view, expected);
    }

    #[test]
    fn context_delta_ack_seq_mismatch_triggers_resync_full() {
        let mut ledger = ContextLedger::default();
        let items = vec![ScopedEvidenceInput {
            path: "src/lib.rs".to_owned(),
            symbol: Some("f".to_owned()),
            line_range: None,
            file_mtime_ns: Some(10),
            content_revision: 1,
            payload: "fn f() {}".to_owned(),
        }];

        let (env1, p1, _) =
            compute_context_delta(&ledger, "repo", 1, 0, None, false, None, &items);
        assert_eq!(env1.sequence, 1);
        assert_eq!(env1.mode, DeltaMode::Delta);
        assert!(!env1.requires_resync);
        ledger.commit_delivered(p1);

        // Missing ack_seq when current_seq > 0 -> requires_resync + Full.
        let (env_lost, p_lost, _) =
            compute_context_delta(&ledger, "repo", 1, 1, None, false, None, &items);
        assert_eq!(env_lost.sequence, 2);
        assert_eq!(env_lost.mode, DeltaMode::Full);
        assert!(env_lost.requires_resync);
        assert_eq!(env_lost.added.len(), 1);
        assert_eq!(env_lost.unchanged_count, 0);
        assert_eq!(p_lost.len(), 1);

        // Stale ack_seq != current_seq -> requires_resync + Full.
        let (env_stale, _, _) =
            compute_context_delta(&ledger, "repo", 1, 2, Some(1), false, None, &items);
        assert_eq!(env_stale.sequence, 3);
        assert_eq!(env_stale.mode, DeltaMode::Full);
        assert!(env_stale.requires_resync);
        assert_eq!(env_stale.added.len(), 1);

        let parsed = crate::json::parse(&env_stale.to_json()).expect("valid resync JSON");
        assert_eq!(parsed.get("mode").and_then(|v| v.as_str()), Some("full"));
        assert_eq!(
            parsed.get("requires_resync").and_then(|v| v.as_bool()),
            Some(true)
        );
        assert_eq!(parsed.get("scope"), Some(&crate::json::Value::Null));
    }

    #[test]
    fn context_delta_removed_emitted_only_when_scoped() {
        let mut ledger = ContextLedger::default();
        let a = ScopedEvidenceInput {
            path: "a.rs".to_owned(),
            symbol: None,
            line_range: None,
            file_mtime_ns: Some(1),
            content_revision: 1,
            payload: "a".to_owned(),
        };
        let b = ScopedEvidenceInput {
            path: "b.rs".to_owned(),
            symbol: None,
            line_range: None,
            file_mtime_ns: Some(2),
            content_revision: 1,
            payload: "b".to_owned(),
        };

        // Populate ledger under scope "q1" with [a, b].
        let (env1, p1, r1) = compute_context_delta(
            &ledger,
            "repo",
            1,
            0,
            None,
            true,
            Some("q1"),
            &[a.clone(), b.clone()],
        );
        ledger.commit_delivered(p1);
        ledger.remove_keys(&r1);
        assert_eq!(ledger.summary().entries, 2);

        // Unscoped query containing only [a]: `removed` MUST be empty.
        let (env_unscoped, _, rem_unscoped) = compute_context_delta(
            &ledger,
            "repo",
            1,
            env1.sequence,
            Some(env1.sequence),
            false,
            None,
            std::slice::from_ref(&a),
        );
        assert!(env_unscoped.removed.is_empty());
        assert!(rem_unscoped.is_empty());

        // Scoped query ("q1") containing only [a]: `b.rs` MUST be in `removed` and `removed_keys`.
        let (env_scoped, p_scoped, rem_scoped) = compute_context_delta(
            &ledger,
            "repo",
            1,
            env1.sequence,
            Some(env1.sequence),
            false,
            Some("q1"),
            std::slice::from_ref(&a),
        );
        assert_eq!(env_scoped.removed, vec!["repo::b.rs".to_owned()]);
        assert_eq!(rem_scoped.len(), 1);
        assert_eq!(env_scoped.unchanged_count, 1);

        ledger.commit_delivered(p_scoped);
        ledger.remove_keys(&rem_scoped);
        assert!(ledger.has_path("repo", "a.rs"));
        assert!(!ledger.has_path("repo", "b.rs"));
        assert_eq!(ledger.summary().accounted_bytes, 1);
    }

    #[test]
    fn file_content_revision_returns_hash_and_none_on_removed_file() {
        let dir = make_temp_dir("content_rev");
        let file_path = dir.join("sample.rs");

        assert_eq!(file_content_revision(&file_path), None);

        fs::write(&file_path, b"pub fn alpha() {}\n").unwrap();
        let rev1 = file_content_revision(&file_path);
        assert_eq!(rev1, Some(fnv1a64_bytes(&[b"pub fn alpha() {}\n"])));

        fs::write(&file_path, b"pub fn beta() {}\n").unwrap();
        let rev2 = file_content_revision(&file_path);
        assert!(rev2.is_some());
        assert_ne!(rev1, rev2);

        fs::remove_file(&file_path).unwrap();
        assert_eq!(file_content_revision(&file_path), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ledger_missing_file_mtime_none_never_cached() {
        let mut ledger = ContextLedger::default();

        let (s1, p1) =
            ledger.inspect_delta("repo-a", "gone.rs", None, None, Some(100), 11, 1, 64);
        assert_eq!(s1, DeltaStatus::New);
        ledger.commit_delivered(vec![p1]);

        let (s2, p2) =
            ledger.inspect_delta("repo-a", "gone.rs", None, None, None, 11, 1, 64);
        assert_eq!(s2, DeltaStatus::StaleFileMtime);
        ledger.commit_delivered(vec![p2]);

        // Even when the previously stored record also had `file_mtime_ns: None`,
        // a subsequent lookup with `None` must never return `Cached`.
        let (s3, _) =
            ledger.inspect_delta("repo-a", "gone.rs", None, None, None, 11, 1, 64);
        assert_eq!(s3, DeltaStatus::StaleFileMtime);
    }

    #[test]
    fn ledger_same_mtime_edit_with_changed_content_revision_invalidates_cached() {
        let dir = make_temp_dir("same_mtime_rev");
        let file_path = dir.join("mod.rs");
        fs::write(&file_path, b"fn v1() {}").unwrap();

        let fixed_mtime = Some(1_700_000_000_000u128);
        let rev1 = file_content_revision(&file_path).unwrap();

        let mut ledger = ContextLedger::default();
        let (s1, p1) =
            ledger.inspect_delta("repo-a", "mod.rs", None, None, fixed_mtime, rev1, 1, 10);
        assert_eq!(s1, DeltaStatus::New);
        ledger.commit_delivered(vec![p1]);

        let (s2, p2) =
            ledger.inspect_delta("repo-a", "mod.rs", None, None, fixed_mtime, rev1, 1, 10);
        assert_eq!(s2, DeltaStatus::Cached);
        ledger.commit_delivered(vec![p2]);

        fs::write(&file_path, b"fn v2() {}").unwrap();
        let rev2 = file_content_revision(&file_path).unwrap();
        assert_ne!(rev1, rev2);

        let (s3, _) =
            ledger.inspect_delta("repo-a", "mod.rs", None, None, fixed_mtime, rev2, 1, 10);
        assert_eq!(s3, DeltaStatus::StaleFileMtime);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_invalidate_if_identity_changed_and_continuity_broken_forces_full_resync() {
        let root = make_temp_dir("identity_resync");
        let mut session = SessionState::new("sess-resync");
        session.set_repo_identity("repo-a", 1, 100);
        session.set_repo_identity("repo-b", 1, 200);
        session.comp_cache.insert(
            "repo-a",
            "zincos_brief",
            "q".to_owned(),
            "cached-a".to_owned(),
            1,
            vec![],
        );
        session.comp_cache.insert(
            "repo-b",
            "zincos_brief",
            "q".to_owned(),
            "cached-b".to_owned(),
            1,
            vec![],
        );

        assert!(!session.is_resync_required("repo-a"));
        assert!(!session.invalidate_if_identity_changed("unknown-repo", 1, 100));
        assert!(!session.invalidate_if_identity_changed("repo-a", 1, 100));
        assert!(!session.is_resync_required("repo-a"));
        assert_eq!(session.comp_cache.stats().0, 2);

        // Changed fingerprint invalidates repo-a cache and marks resync required.
        assert!(session.invalidate_if_identity_changed("repo-a", 1, 999));
        assert!(session.is_resync_required("repo-a"));
        assert!(!session.is_resync_required("repo-b"));
        assert_eq!(
            session
                .comp_cache
                .get_if_fresh("repo-a", "zincos_brief", "q", 1, &root),
            None
        );
        assert_eq!(
            session
                .comp_cache
                .get_if_fresh("repo-b", "zincos_brief", "q", 1, &root),
            Some("cached-b".to_owned())
        );

        let items = vec![ScopedEvidenceInput {
            path: "src/lib.rs".to_owned(),
            symbol: Some("f".to_owned()),
            line_range: None,
            file_mtime_ns: Some(10),
            content_revision: 1,
            payload: "fn f() {}".to_owned(),
        }];
        let (_, p1, _) = compute_context_delta_checked(
            &session.ledger,
            "repo-a",
            1,
            0,
            None,
            false,
            false,
            None,
            &items,
        );
        session.ledger.commit_delivered(p1);

        // Even with matching ack_seq and force_full=false, continuity_broken forces Full + requires_resync.
        let continuity_broken = session.is_resync_required("repo-a");
        let (env, _, _) = compute_context_delta_checked(
            &session.ledger,
            "repo-a",
            1,
            1,
            Some(1),
            false,
            continuity_broken,
            None,
            &items,
        );
        assert_eq!(env.mode, DeltaMode::Full);
        assert!(env.requires_resync);
        assert_eq!(env.added.len(), 1);
        assert_eq!(env.unchanged_count, 0);

        assert!(session.clear_resync_required("repo-a"));
        assert!(!session.is_resync_required("repo-a"));
        assert!(!session.clear_resync_required("repo-a"));

        // Also test generation change triggers invalidation.
        session.mark_resync_required("repo-b");
        assert!(session.clear_resync_required("repo-b"));
        assert!(session.invalidate_if_identity_changed("repo-b", 2, 200));
        assert!(session.is_resync_required("repo-b"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn session_limits_saturation_and_eviction() {
        let clamped = SessionManager::with_limits(SessionLimits {
            max_sessions: 0,
            max_ledger_entries: 4,
            max_ledger_bytes: 128,
            default_ttl_secs: 90,
        });
        assert_eq!(clamped.limits().max_sessions, 1);
        assert_eq!(SessionLimits::default().max_sessions, 64);
        assert_eq!(SessionLimits::default().default_ttl_secs, 3600);

        let limits = SessionLimits {
            max_sessions: 2,
            max_ledger_entries: 2,
            max_ledger_bytes: 64,
            default_ttl_secs: 180,
        };
        let mut mgr = SessionManager::with_limits(limits);
        assert_eq!(mgr.limits(), limits);

        let s1 = mgr.open(None, 100);
        let s2 = mgr.open(None, 101);
        let s3 = mgr.open(None, 102);
        let s4 = mgr.open(None, 103);

        assert_eq!(mgr.active_count(), 2);
        assert_eq!(
            mgr.get_mut(s1, 103).unwrap_err(),
            SessionLookupError::Unknown(s1.0)
        );
        assert_eq!(
            mgr.get_mut(s2, 103).unwrap_err(),
            SessionLookupError::Unknown(s2.0)
        );

        // Verify ledger limits and default TTL propagated to active sessions.
        {
            let st3 = mgr.get_mut(s3, 104).unwrap();
            assert_eq!(st3.ttl_secs, 180);
            st3.ledger.record_query();
            st3.ledger
                .check_and_record("r", "a.rs", None, None, Some(1), 1, 32);
            st3.ledger
                .check_and_record("r", "b.rs", None, None, Some(1), 1, 32);
            st3.ledger
                .check_and_record("r", "c.rs", None, None, Some(1), 1, 32);
            let sum3 = st3.ledger.summary();
            assert!(sum3.entries <= 2);
            assert!(sum3.accounted_bytes <= 64);
            assert_eq!(sum3.evictions, 1);
        }
        {
            let st4 = mgr.get_mut(s4, 104).unwrap();
            st4.ledger.record_query();
            st4.ledger
                .check_and_record("r", "d.rs", None, None, Some(1), 1, 20);
        }

        let metrics = mgr.metrics();
        assert_eq!(metrics.active_sessions, 2);
        assert_eq!(metrics.total_opened, 4);
        assert_eq!(metrics.total_closed, 0);
        assert_eq!(metrics.total_expired, 0);
        assert_eq!(metrics.total_evicted, 2);
        assert_eq!(metrics.total_accounted_bytes, 64 + 20);
        assert_eq!(metrics.total_ledger_evictions, 1);
        assert_eq!(metrics.total_queries, 2);

        mgr.close(s4).unwrap();
        let after_close = mgr.metrics();
        assert_eq!(after_close.active_sessions, 1);
        assert_eq!(after_close.total_closed, 1);
    }

    #[test]
    fn session_manager_expiration_tracks_metrics_and_explicit_error() {
        let mut mgr = SessionManager::with_limits(SessionLimits {
            max_sessions: 2,
            ..SessionLimits::default()
        });

        let s1 = mgr.open(Some(10), 100);
        let s2 = mgr.open(Some(50), 100);

        assert_eq!(
            mgr.get_mut(s1, 111).unwrap_err(),
            SessionLookupError::Expired(s1.0)
        );
        assert_eq!(mgr.active_count(), 1);
        assert!(mgr.get_mut(s2, 111).is_ok());

        let m = mgr.metrics();
        assert_eq!(m.active_sessions, 1);
        assert_eq!(m.total_opened, 2);
        assert_eq!(m.total_expired, 1);
        assert_eq!(m.total_evicted, 0);

        // Once removed as expired, subsequent lookup returns Unknown without double counting.
        assert_eq!(
            mgr.get_mut(s1, 112).unwrap_err(),
            SessionLookupError::Unknown(s1.0)
        );
        assert_eq!(mgr.metrics().total_expired, 1);
    }

    #[test]
    fn session_manager_concurrent_threads_isolation_and_bounds() {
        use std::sync::Mutex;

        let limits = SessionLimits {
            max_sessions: 4,
            max_ledger_entries: 2,
            max_ledger_bytes: 100,
            default_ttl_secs: 600,
        };
        let mgr = Mutex::new(SessionManager::with_limits(limits));

        // Phase 1: 4 threads each own a distinct session within max_sessions=4, verifying zero leakage.
        std::thread::scope(|scope| {
            for tid in 0..4usize {
                let mgr_ref = &mgr;
                scope.spawn(move || {
                    let sid = {
                        let mut guard = mgr_ref.lock().unwrap();
                        guard.open(None, 1000 + tid as u64)
                    };
                    let repo = format!("repo-{tid}");
                    let other_repo = format!("repo-{}", (tid + 1) % 4);
                    for step in 0..5u64 {
                        let mut guard = mgr_ref.lock().unwrap();
                        let st = guard.get_mut(sid, 1010 + step).unwrap();
                        assert_eq!(st.repo_generation(&other_repo), 0);
                        st.set_repo_generation(&repo, step + 1);
                        let seq = st.advance_seq();
                        assert_eq!(seq, ResponseSeq(step + 1));
                        st.ledger.record_query();
                        let path = format!("src/t{tid}_{step}.rs");
                        st.ledger
                            .check_and_record(&repo, &path, None, None, Some(1), step + 1, 40);
                        let summary = st.ledger.summary();
                        assert!(summary.entries <= limits.max_ledger_entries);
                        assert!(summary.accounted_bytes <= limits.max_ledger_bytes);
                    }
                });
            }
        });

        let m1 = mgr.lock().unwrap().metrics();
        assert_eq!(m1.active_sessions, 4);
        assert_eq!(m1.total_opened, 4);
        assert_eq!(m1.total_queries, 20);
        assert!(m1.total_ledger_evictions >= 12);

        // Phase 2: 4 threads concurrently churn opens/gets/closes under saturation (max_sessions=4).
        std::thread::scope(|scope| {
            for tid in 0..4usize {
                let mgr_ref = &mgr;
                scope.spawn(move || {
                    let mut owned_ids = Vec::new();
                    for round in 0..4u64 {
                        let mut guard = mgr_ref.lock().unwrap();
                        let sid = guard.open(Some(50), 2000 + round * 10 + tid as u64);
                        owned_ids.push(sid);
                        if let Ok(st) = guard.get_mut(sid, 2005 + round * 10 + tid as u64) {
                            st.ledger.record_query();
                            st.ledger.check_and_record(
                                &format!("churn-{tid}"),
                                "f.rs",
                                None,
                                None,
                                Some(1),
                                1,
                                30,
                            );
                        }
                        assert!(guard.active_count() <= limits.max_sessions);
                    }
                    if let Some(last) = owned_ids.pop() {
                        let mut guard = mgr_ref.lock().unwrap();
                        let _ = guard.close(last);
                    }
                });
            }
        });

        let m2 = mgr.lock().unwrap().metrics();
        assert!(m2.active_sessions <= limits.max_sessions);
        assert_eq!(m2.total_opened, 4 + 16);
        assert_eq!(
            m2.total_opened,
            m2.active_sessions as u64 + m2.total_closed + m2.total_expired + m2.total_evicted
        );
        assert!(m2.total_evicted > 0);
    }

    #[test]
    fn gate2_adversarial_eviction_replay_and_overlapping_scopes() {
        let make_item = |path: &str, mtime: u128, payload: &str| ScopedEvidenceInput {
            path: path.to_owned(),
            symbol: None,
            line_range: None,
            file_mtime_ns: Some(mtime),
            content_revision: 1,
            payload: payload.to_owned(),
        };

        // 1. Evicted evidence never yields false unchanged.
        let mut ledger = ContextLedger::with_limits(2, 1024);
        let item_a = make_item("a.rs", 10, "fn a() {}");
        let item_b = make_item("b.rs", 20, "fn b() {}");
        let item_c = make_item("c.rs", 30, "fn c() {}");

        let (env1, p1, r1) = compute_context_delta_checked(
            &ledger,
            "repo",
            1,
            0,
            None,
            false,
            false,
            None,
            &[item_a.clone(), item_b.clone()],
        );
        assert_eq!(env1.added.len(), 2);
        ledger.commit_delivered(p1);
        ledger.remove_keys(&r1);

        // Bump item_b hits so item_a is deterministically evicted when item_c arrives.
        let (env2, p2, r2) = compute_context_delta_checked(
            &ledger,
            "repo",
            1,
            1,
            Some(1),
            false,
            false,
            None,
            std::slice::from_ref(&item_b),
        );
        assert_eq!(env2.unchanged_count, 1);
        ledger.commit_delivered(p2);
        ledger.remove_keys(&r2);

        let (env3, p3, r3) = compute_context_delta_checked(
            &ledger,
            "repo",
            1,
            2,
            Some(2),
            false,
            false,
            None,
            std::slice::from_ref(&item_c),
        );
        assert_eq!(env3.added.len(), 1);
        ledger.commit_delivered(p3);
        ledger.remove_keys(&r3);

        assert_eq!(ledger.summary().entries, 2);
        assert_eq!(ledger.summary().evictions, 1);
        assert!(!ledger.has_path("repo", "a.rs"));
        assert!(ledger.has_path("repo", "b.rs"));
        assert!(ledger.has_path("repo", "c.rs"));

        let (env_evicted, _, _) = compute_context_delta_checked(
            &ledger,
            "repo",
            1,
            3,
            Some(3),
            false,
            false,
            None,
            std::slice::from_ref(&item_a),
        );
        assert_eq!(env_evicted.mode, DeltaMode::Delta);
        assert!(!env_evicted.requires_resync);
        assert_eq!(env_evicted.unchanged_count, 0);
        assert!(env_evicted.updated.is_empty());
        assert_eq!(env_evicted.added.len(), 1);
        assert_eq!(env_evicted.added[0].path, "a.rs");

        // 2. Overlapping scopes ("s1" vs "s2"): zero cross-scope deletion.
        let mut scoped_ledger = ContextLedger::default();
        let (_, p_s1, r_s1) = compute_context_delta_checked(
            &scoped_ledger,
            "repo",
            1,
            0,
            None,
            false,
            false,
            Some("s1"),
            std::slice::from_ref(&item_a),
        );
        scoped_ledger.commit_delivered(p_s1);
        scoped_ledger.remove_keys(&r_s1);

        let (_, p_s2, r_s2) = compute_context_delta_checked(
            &scoped_ledger,
            "repo",
            1,
            1,
            Some(1),
            false,
            false,
            Some("s2"),
            std::slice::from_ref(&item_a),
        );
        scoped_ledger.commit_delivered(p_s2);
        scoped_ledger.remove_keys(&r_s2);

        let (env_s1_upd, p_s1_upd, r_s1_upd) = compute_context_delta_checked(
            &scoped_ledger,
            "repo",
            1,
            2,
            Some(2),
            false,
            false,
            Some("s1"),
            std::slice::from_ref(&item_b),
        );
        assert_eq!(env_s1_upd.removed, vec!["repo::a.rs".to_owned()]);
        assert_eq!(env_s1_upd.added.len(), 1);
        assert_eq!(env_s1_upd.added[0].path, "b.rs");
        scoped_ledger.commit_delivered(p_s1_upd);
        scoped_ledger.remove_keys(&r_s1_upd);

        let (env_s2_after, _, _) = compute_context_delta_checked(
            &scoped_ledger,
            "repo",
            1,
            3,
            Some(3),
            false,
            false,
            Some("s2"),
            std::slice::from_ref(&item_a),
        );
        assert_eq!(env_s2_after.mode, DeltaMode::Delta);
        assert!(!env_s2_after.requires_resync);
        assert_eq!(env_s2_after.unchanged_count, 1);
        assert!(env_s2_after.removed.is_empty());
        assert!(env_s2_after.added.is_empty());

        let (env_s1_next, _, _) = compute_context_delta_checked(
            &scoped_ledger,
            "repo",
            1,
            4,
            Some(4),
            false,
            false,
            Some("s1"),
            std::slice::from_ref(&item_b),
        );
        assert!(env_s1_next.removed.is_empty());
        assert_eq!(env_s1_next.unchanged_count, 1);

        // 3. ACK variants (absent, delayed/replay, future/invalid) at current_seq == 2.
        for ack in [None, Some(1), Some(99)] {
            let (env_ack, _, _) = compute_context_delta_checked(
                &scoped_ledger,
                "repo",
                1,
                2,
                ack,
                false,
                false,
                None,
                std::slice::from_ref(&item_a),
            );
            assert!(env_ack.requires_resync);
            assert_eq!(env_ack.mode, DeltaMode::Full);
            assert_eq!(env_ack.sequence, 3);
            assert_eq!(env_ack.unchanged_count, 0);
            assert_eq!(env_ack.added.len(), 1);
        }
    }
}
