use super::memory::{atomic_write_tsv, sanitize_tsv_field};
use super::{MAX_LEDGER_BYTES, MAX_LEDGER_ENTRIES};
use crate::graph::{FxHashMap, FxHashSet};
use std::fs;
use std::path::Path;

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
    pub(super) status: DeltaStatus,
    pub(super) scope: Option<String>,
}

/// The repo a chunk belongs to, spelled as short as it can be without becoming a guess.
///
/// The envelope id used to be `{absolute root}::{path}#{symbol}`: a caller that copied an
/// id to use as a path got a machine-specific absolute path, and every entry paid ~18
/// tokens for a root that the relative `path` beside it already implies.
fn short_repo_tag(repo: &str) -> &str {
    let p = std::path::Path::new(repo);
    if p.as_os_str().is_empty() {
        return ".";
    }
    if std::env::current_dir().is_ok_and(|cwd| cwd == p) {
        return ".";
    }
    p.file_name().and_then(|n| n.to_str()).unwrap_or(repo)
}

pub(super) fn format_evidence_id(
    repo: &str,
    path: &str,
    symbol: Option<&str>,
    line_range: Option<(usize, usize)>,
) -> String {
    let repo = short_repo_tag(repo);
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
    pub(super) records: FxHashMap<EvidenceKey, EvidenceRecord>,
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

    pub(super) fn scope_count_for_key(&self, key: &EvidenceKey) -> usize {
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
                self.accounted_bytes = self.accounted_bytes.saturating_sub(removed.bytes_delivered);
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
                    self.accounted_bytes = self.accounted_bytes.saturating_sub(old.bytes_delivered);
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

            let id =
                format_evidence_id(&item.key.0, &item.key.1, item.key.2.as_deref(), item.key.3);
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
                self.accounted_bytes = self.accounted_bytes.saturating_sub(removed.bytes_delivered);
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
