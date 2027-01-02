//! `zincos watch`: keep the index current while a tree is being edited.
//!
//! Every other surface rebuilds the index when the question arrives, which is right for a
//! single call and wrong for a session: an agent that edits ten files pays ten incremental
//! rebuilds inside the latency of ten answers, and the first `loc` after a big pull pays for
//! a scan it could have paid for while the model was thinking. `watch` moves that work out of
//! the answer path. It is the same incremental scan (`scan_dir_with_inv` over the `.inv`
//! sidecar), so a tick with no change costs a directory walk and writes nothing.
//!
//! `--once` runs exactly one rebuild and exits, which is what the smoke test and a CI step
//! want; without it the process loops until it is killed.

use crate::graph::Graph;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// One incremental rebuild. Returns the graph so the caller can report what changed.
fn rebuild(root: &Path, idx: &Path) -> Result<Graph, String> {
    if let Some(parent) = idx.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
    }
    let inv = PathBuf::from(format!("{}.inv", idx.display()));
    let g = crate::scan::scan_dir_with_inv(root, Some(&inv));
    if g.files == 0 {
        // The build command refuses an empty tree; watching one would loop forever on
        // "nothing to index" and read like a hang.
        return Err(format!(
            "{}: no source files found; nothing to watch",
            root.display()
        ));
    }
    g.save(idx)
        .map_err(|e| format!("write {}: {e}", idx.display()))?;
    Ok(g)
}

/// Loop (or run once) rebuilding `idx` from `root`.
///
/// A line is printed on the first rebuild and on every tick whose counts changed: a watcher
/// that prints "unchanged" every second is a log an agent will not read, and one that prints
/// nothing at all looks dead.
pub(crate) fn cmd_watch(
    root: &Path,
    idx: &Path,
    once: bool,
    interval: Duration,
) -> Result<(), String> {
    let mut last: Option<(usize, usize, usize)> = None;
    loop {
        let t0 = Instant::now();
        let g = rebuild(root, idx)?;
        let counts = (g.nodes.len(), g.edges.len(), g.files);
        let changed = last != Some(counts);
        if changed {
            let tag = if last.is_none() { "built" } else { "updated" };
            println!(
                "# {tag} {} -> N{} E{} F{}, {}B, {}ms",
                idx.display(),
                counts.0,
                counts.1,
                counts.2,
                std::fs::metadata(idx).map(|m| m.len()).unwrap_or(0),
                t0.elapsed().as_millis()
            );
            last = Some(counts);
        }
        if once {
            return Ok(());
        }
        std::thread::sleep(interval);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `--once` builds, reports the counts, and refuses an empty tree instead of looping.
    #[test]
    fn watch_once_builds_an_index_and_refuses_an_empty_tree() {
        let tmp = std::env::temp_dir().join(format!("zincos_watch_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        std::fs::write(tmp.join("src/a.rs"), "pub fn alpha() -> u32 { 1 }\n").unwrap();
        let idx = tmp.join("sub").join("w.idx");

        cmd_watch(&tmp, &idx, true, Duration::from_millis(10)).expect("one rebuild must succeed");
        assert!(idx.is_file(), "the index must be written");

        // A second run reports the same counts and still succeeds (incremental, no change).
        cmd_watch(&tmp, &idx, true, Duration::from_millis(10))
            .expect("a no-change tick must be Ok");

        let empty = tmp.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let err = cmd_watch(&empty, &tmp.join("e.idx"), true, Duration::from_millis(10))
            .expect_err("an empty tree must be refused");
        assert!(err.contains("no source files"), "{err}");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
