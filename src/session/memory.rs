use super::MAX_MEMORY_ENTRIES;
use crate::dsl::split_ident_tokens;
use crate::graph::{FxHashMap, FxHashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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

pub(super) fn sanitize_tsv_field(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\t' | '\n' | '\r' => ' ',
            _ => c,
        })
        .collect()
}

pub(super) fn sanitize_tsv_path(s: &str) -> String {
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

pub(super) fn atomic_write_tsv(path: &Path, data: &[u8]) -> Result<(), String> {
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

