//! Session state, index lifecycle tracking, and delta-evidence context ledger.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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


mod cache;
mod envelope;
mod ledger;
mod memory;
#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use cache::{CachedFragment, CompositionalCache};
#[allow(unused_imports)]
pub use envelope::{
    compute_context_delta, compute_context_delta_checked, DeltaEnvelope, DeltaItem, DeltaMode,
    ScopedEvidenceInput, CONTEXT_DELTA_PROTOCOL_VERSION,
};
#[cfg(test)]
use ledger::format_evidence_id;
#[allow(unused_imports)]
pub use ledger::{
    ContextLedger, DeltaStatus, EvidenceKey, EvidenceRecord, LedgerSummary, PendingEvidence,
};
#[allow(unused_imports)]
pub use memory::{MemoryEntry, TaskMemoryStore};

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

