use super::{file_mtime_ns, MAX_COMP_CACHE_BYTES, MAX_COMP_CACHE_ENTRIES};
use crate::graph::FxHashMap;
use std::path::Path;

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

