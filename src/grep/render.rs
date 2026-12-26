use super::format_snippet;
use std::collections::HashSet;

/// Single source of truth for rendering per-file grep hits (literal and regex) with optional `-C <n>`
/// context lines. Consults the full `match_idxs` set so adjacent matches inside a context window
/// always render with `:` (never downgraded to `-`).
pub(super) fn render_hits_with_context(
    rel: &str,
    lines: &[&str],
    match_idxs: &[usize],
    hit_cap: usize,
    context: usize,
    no_trunc: bool,
) -> (String, usize, bool) {
    let shown = &match_idxs[..match_idxs.len().min(hit_cap)];
    let mut buf = format!("{rel}\n");
    let mut snip_trunc = 0usize;
    if context > 0 {
        let match_set: HashSet<usize> = match_idxs.iter().copied().collect();
        let mut last_emitted: Option<usize> = None;
        for &midx in shown {
            let lo = midx.saturating_sub(context);
            let hi = (midx + context + 1).min(lines.len());
            let from = match last_emitted {
                Some(prev) => lo.max(prev + 1),
                None => lo,
            };
            for (li, line) in lines.iter().enumerate().take(hi).skip(from) {
                let sep = if match_set.contains(&li) { ':' } else { '-' };
                let (snip, cut) = format_snippet(line.trim(), no_trunc);
                if cut {
                    snip_trunc += 1;
                }
                buf.push_str(&format!("  {}{sep}{snip}\n", li + 1));
                last_emitted = Some(li);
            }
        }
    } else {
        for &midx in shown {
            if let Some(line) = lines.get(midx) {
                let (snip, cut) = format_snippet(line.trim(), no_trunc);
                if cut {
                    snip_trunc += 1;
                }
                buf.push_str(&format!("  {}:{snip}\n", midx + 1));
            }
        }
    }
    let hit_trunc = match_idxs.len() > hit_cap;
    if hit_trunc {
        buf.push_str(&format!("  +{}h\n", match_idxs.len() - hit_cap));
    }
    (buf, snip_trunc, hit_trunc)
}
