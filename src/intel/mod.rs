//! Context packing, ZINV3 inverted index, git history co-change, and diagnostic ops.

mod ctx;
mod hist;
mod inv;
mod ops;
#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use ctx::{
    cmd_ctx, cmd_ctx_from_bytes_seeded, ctx_seed_paths, deps_for_file, deps_for_snippet,
    doc_summary_before, draft_query_from_stdin, loc_seed_paths, one_line_sig, project_targets,
};
#[allow(unused_imports)]
pub use hist::{build_hist_index, query_hist_boost, query_hist_boost_str};
#[cfg(test)]
use inv::query_inv_bm25f_zinv3;
#[allow(unused_imports)]
pub use inv::{
    build_inv_from_mem, query_inv_bm25, query_inv_bm25_bytes, query_top_idf_terms_map,
    weighted_query_tokens_pub, FlatInv3, FlatPosting,
};
#[allow(unused_imports)]
pub use ops::{
    cmd_anchor, cmd_check, cmd_log, cmd_mem, cmd_sim, cmd_trace, compute_manifest,
    file_value_density,
};
#[allow(unused_imports)]
pub use ops::{cmd_anchor_resolved, cmd_diagnose, trace_str};
#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::path::Path;
