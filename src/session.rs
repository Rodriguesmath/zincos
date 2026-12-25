//! Session state, index lifecycle tracking, and delta-evidence context ledger.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::graph::FxHashMap;

/// Maximum number of evidence records retained in a [`ContextLedger`].
pub const MAX_LEDGER_ENTRIES: usize = 4096;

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

    /// Increments the session query counter.
    pub fn record_query(&mut self) {
        self.queries_count = self.queries_count.saturating_add(1);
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
}
