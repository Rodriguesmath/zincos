use super::ledger::{format_evidence_id, ContextLedger, DeltaStatus, EvidenceKey, PendingEvidence};
use crate::graph::FxHashSet;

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
    /// Why a `full` answer is full. Delta needs the caller to echo the previous
    /// `sequence` in `ack_seq`; a client that does not is answered in full forever and
    /// had no way to learn that from the answer.
    pub full_reason: Option<&'static str>,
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
        out.push_str(",\"full_reason\":");
        push_opt_json_str(&mut out, self.full_reason);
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
        out.push_str(if self.requires_resync {
            "true"
        } else {
            "false"
        });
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
    let unacked = !force_full && current_seq > 0 && ack_seq != Some(current_seq);
    let resync_needed = continuity_broken || unacked;
    let is_full = force_full || resync_needed;
    let mode = if is_full {
        DeltaMode::Full
    } else {
        DeltaMode::Delta
    };
    let full_reason = if !is_full {
        None
    } else if force_full {
        Some("forced")
    } else if continuity_broken {
        Some("index_changed")
    } else if unacked {
        Some("ack_required")
    } else {
        None
    };

    let mut added = Vec::new();
    let mut updated = Vec::new();
    let mut unchanged_count = 0usize;
    let mut pending_items = Vec::with_capacity(items.len());
    let mut current_ids = FxHashSet::default();

    for item in items {
        let id = format_evidence_id(repo, &item.path, item.symbol.as_deref(), item.line_range);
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
        full_reason,
        scope: scope.map(str::to_owned),
        added,
        updated,
        removed,
        unchanged_count,
        requires_resync: resync_needed,
    };

    (envelope, pending_items, removed_keys)
}
