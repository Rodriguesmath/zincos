//! Nível 1 (H144 single-file bundle `ZBND1`), Nível 2 (RAM-resident `zincos serve`
//! via Unix socket / `--stdio` JSONL), Nível 3 (read-only Unix `mmap` zero-dep),
//! and MCP JSON-RPC 2.0 runtime.

mod bundle;
mod daemon;
mod mcp;
mod mcp_envelope;
mod mcp_repo;
#[cfg(test)]
mod tests;

/// Run `f`, converting a panic into `Err(message)`.
///
/// The `serve`/`mcp` daemons answer many requests inside one agent session; a panic
/// in a single handler must produce an error response, not kill the process.
pub(crate) fn catch_panic<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|payload| {
        let detail = payload
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".to_string());
        format!("internal panic: {detail}")
    })
}

#[cfg(test)]
use crate::session::*;
#[cfg(test)]
use crate::tools;
#[cfg(unix)]
#[allow(unused_imports)]
pub use bundle::sock_path_for;
#[allow(unused_imports)]
pub use bundle::{
    bundle_path_for, parse_bundle_spans, write_bundle, BundleSpans, MappedBuf, RamIndex,
};
#[cfg(test)]
use bundle::{RamPool, BND_MAGIC};
#[allow(unused_imports)]
pub use daemon::{handle_line, serve_batch_file, serve_stdio};
#[cfg(unix)]
#[allow(unused_imports)]
pub use daemon::{serve_unix, try_query_daemon};
pub use mcp::serve_mcp;
#[cfg(test)]
use mcp::{mcp_handle_line, mcp_handle_line_managed, mcp_handle_line_pooled};
#[cfg(test)]
use mcp_envelope::*;
#[cfg(test)]
use mcp_repo::*;

/// How many MCP tools the server advertises, for `zincos doctor`.
pub(crate) fn mcp_tool_count() -> usize {
    mcp_repo::mcp_tools_list_json()
        .matches("\"name\":\"zincos_")
        .count()
}
#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::path::{Path, PathBuf};
