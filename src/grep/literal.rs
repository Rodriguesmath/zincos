use super::{format_snippet, GrepMatch, GrepOpts, MAX_GREP_HITS_PER_FILE};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

pub(super) fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
pub(super) fn has_byte_u64(word: u64, splat: u64) -> bool {
    let x = word ^ splat;
    (x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080) != 0
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
pub(super) unsafe fn find_ci_ascii_avx2(hay: &[u8], needle_low: &[u8]) -> Option<usize> {
    use std::arch::x86_64::*;
    let nlen = needle_low.len();
    let end = hay.len() - nlen + 1;
    let first_lo = needle_low[0];
    let first_hi = first_lo.to_ascii_uppercase();
    let same = first_lo == first_hi;
    let v_lo = _mm256_set1_epi8(first_lo as i8);
    let v_hi = _mm256_set1_epi8(first_hi as i8);
    let mut i = 0usize;
    while i + 32 <= end {
        let chunk = _mm256_loadu_si256(hay.as_ptr().add(i) as *const __m256i);
        let mut eq = _mm256_cmpeq_epi8(chunk, v_lo);
        if !same {
            eq = _mm256_or_si256(eq, _mm256_cmpeq_epi8(chunk, v_hi));
        }
        let mut mask = _mm256_movemask_epi8(eq) as u32;
        while mask != 0 {
            let tz = mask.trailing_zeros() as usize;
            let pos = i + tz;
            if nlen == 1 || hay[pos + 1..pos + nlen].eq_ignore_ascii_case(&needle_low[1..]) {
                return Some(pos);
            }
            mask &= mask - 1;
        }
        i += 32;
    }
    // Tail fallback
    while i < end {
        let b = *hay.get_unchecked(i);
        if (b == first_lo || (!same && b == first_hi))
            && (nlen == 1 || hay[i + 1..i + nlen].eq_ignore_ascii_case(&needle_low[1..])) {
                return Some(i);
            }
        i += 1;
    }
    None
}

#[inline]
pub(super) fn find_ci_ascii(hay: &[u8], needle_low: &[u8]) -> Option<usize> {
    let nlen = needle_low.len();
    if nlen == 0 || hay.len() < nlen {
        return None;
    }
    #[cfg(target_arch = "x86_64")]
    {
        if hay.len() >= 32 && is_x86_feature_detected!("avx2") {
            // SAFETY: runtime-checked AVX2 support; length >= 32 and hay.len() >= nlen.
            return unsafe { find_ci_ascii_avx2(hay, needle_low) };
        }
    }
    let first_lo = needle_low[0];
    let first_hi = first_lo.to_ascii_uppercase();
    let end = hay.len() - nlen + 1;
    let splat_lo = u64::from_ne_bytes([first_lo; 8]);
    let splat_hi = u64::from_ne_bytes([first_hi; 8]);
    let same = first_lo == first_hi;
    let mut i = 0;
    while i + 8 <= end {
        let w = u64::from_ne_bytes([
            hay[i], hay[i + 1], hay[i + 2], hay[i + 3],
            hay[i + 4], hay[i + 5], hay[i + 6], hay[i + 7],
        ]);
        if !has_byte_u64(w, splat_lo) && (same || !has_byte_u64(w, splat_hi)) {
            i += 8;
            continue;
        }
        let lim = i + 8;
        while i < lim {
            let b = hay[i];
            if (b == first_lo || (!same && b == first_hi))
                && (nlen == 1 || hay[i + 1..i + nlen].eq_ignore_ascii_case(&needle_low[1..])) {
                    return Some(i);
                }
            i += 1;
        }
    }
    while i < end {
        let b = hay[i];
        if (b == first_lo || (!same && b == first_hi))
            && (nlen == 1 || hay[i + 1..i + nlen].eq_ignore_ascii_case(&needle_low[1..])) {
                return Some(i);
            }
        i += 1;
    }
    None
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
pub(super) unsafe fn count_newlines_avx2(bytes: &[u8]) -> usize {
    use std::arch::x86_64::*;
    let v_nl = _mm256_set1_epi8(b'\n' as i8);
    let mut c = 0usize;
    let mut i = 0usize;
    while i + 32 <= bytes.len() {
        let chunk = _mm256_loadu_si256(bytes.as_ptr().add(i) as *const __m256i);
        let eq = _mm256_cmpeq_epi8(chunk, v_nl);
        c += (_mm256_movemask_epi8(eq) as u32).count_ones() as usize;
        i += 32;
    }
    for &b in &bytes[i..] {
        if b == b'\n' {
            c += 1;
        }
    }
    c
}

#[inline]
pub(super) fn count_newlines(bytes: &[u8]) -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        if bytes.len() >= 32 && is_x86_feature_detected!("avx2") {
            return unsafe { count_newlines_avx2(bytes) };
        }
    }
    let mut c = 0usize;
    let splat = u64::from_ne_bytes([b'\n'; 8]);
    let mut i = 0;
    while i + 8 <= bytes.len() {
        let w = u64::from_ne_bytes([
            bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3],
            bytes[i + 4], bytes[i + 5], bytes[i + 6], bytes[i + 7],
        ]);
        if has_byte_u64(w, splat) {
            for &b in &bytes[i..i + 8] {
                if b == b'\n' {
                    c += 1;
                }
            }
        }
        i += 8;
    }
    for &b in &bytes[i..] {
        if b == b'\n' {
            c += 1;
        }
    }
    c
}

#[inline]
pub(super) fn bytes_match_needles(hay: &[u8], needles: &[&[u8]], word: bool) -> bool {
    for &n in needles {
        let mut from = 0;
        while let Some(rel) = find_ci_ascii(&hay[from..], n) {
            let abs = from + rel;
            if !word {
                return true;
            }
            let left_ok = abs == 0 || !is_word_byte(hay[abs - 1]);
            let right_ok = abs + n.len() >= hay.len() || !is_word_byte(hay[abs + n.len()]);
            if left_ok && right_ok {
                return true;
            }
            from = abs + 1;
        }
    }
    false
}

pub(super) fn line_matches_needles(line: &str, needles: &[String], needle_bytes: &[&[u8]], all_ascii: bool, word: bool) -> bool {
    if all_ascii {
        return bytes_match_needles(line.as_bytes(), needle_bytes, word);
    }
    let low = line.to_lowercase();
    for n in needles {
        let mut from = 0;
        while let Some(pos) = low[from..].find(n.as_str()) {
            let abs = from + pos;
            if !word {
                return true;
            }
            let bytes = low.as_bytes();
            let left_ok = abs == 0 || !is_word_byte(bytes[abs - 1]);
            let right_ok = abs + n.len() >= bytes.len() || !is_word_byte(bytes[abs + n.len()]);
            if left_ok && right_ok {
                return true;
            }
            from = abs + n.len().max(1);
        }
    }
    false
}

#[inline]
pub(super) fn bytes_match_needles_cs(hay: &[u8], needles: &[&[u8]], word: bool) -> bool {
    for &n in needles {
        let nlen = n.len();
        if nlen == 0 || hay.len() < nlen {
            continue;
        }
        let mut from = 0;
        let end = hay.len() - nlen + 1;
        while from < end {
            let Some(rel) = hay[from..end].iter().position(|&b| b == n[0]) else { break };
            let abs = from + rel;
            if nlen == 1 || hay[abs + 1..abs + nlen] == n[1..] {
                if !word {
                    return true;
                }
                let left_ok = abs == 0 || !is_word_byte(hay[abs - 1]);
                let right_ok = abs + nlen >= hay.len() || !is_word_byte(hay[abs + nlen]);
                if left_ok && right_ok {
                    return true;
                }
            }
            from = abs + 1;
        }
    }
    false
}

pub(super) fn find_first_needle_col(line: &str, needles: &[String], case_sensitive: bool, word: bool) -> usize {
    let hay = if case_sensitive { line.to_string() } else { line.to_lowercase() };
    let hay_bytes = hay.as_bytes();
    let mut best: Option<usize> = None;
    for needle in needles {
        let mut start = 0usize;
        while let Some(pos) = hay[start..].find(needle.as_str()) {
            let abs = start + pos;
            if let Some(b) = best {
                if abs >= b {
                    break;
                }
            }
            if word {
                let left_ok = abs == 0 || !is_word_byte(hay_bytes[abs - 1]);
                let end = abs + needle.len();
                let right_ok = end >= hay_bytes.len() || !is_word_byte(hay_bytes[end]);
                if !left_ok || !right_ok {
                    start = abs + 1;
                    while start < hay.len() && !hay.is_char_boundary(start) {
                        start += 1;
                    }
                    continue;
                }
            }
            best = Some(abs);
            break;
        }
    }
    match best {
        Some(byte_idx) => hay[..byte_idx].chars().count() + 1,
        None => 1,
    }
}

#[derive(Default)]
pub(super) struct FileGrepRes {
    pub(super) file_hits: usize,
    pub(super) raw_est: usize,
    pub(super) rendered: Option<String>,
    pub(super) matches: Vec<GrepMatch>,
    pub(super) snip_trunc: usize,
    pub(super) hit_trunc: bool,
    pub(super) unreadable: bool,
    pub(super) skipped_large: bool,
    pub(super) single_err: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn grep_one_file(
    rel: &str,
    full: &Path,
    single: bool,
    needles: &[String],
    needle_bytes: &[&[u8]],
    all_ascii: bool,
    opts: &GrepOpts,
    raw_buf: &mut Vec<u8>,
) -> FileGrepRes {
    const MAX_GREP_FILE_BYTES: u64 = 1_048_576; // 1 MB (matches scan.rs; skips giant generated JSON/logs)
    let mut f = match fs::File::open(full) {
        Ok(f) => f,
        Err(e) if single => {
            return FileGrepRes {
                single_err: Some(format!("cannot read {}: {e}", full.display())),
                ..Default::default()
            };
        }
        Err(_) => {
            return FileGrepRes { unreadable: true, ..Default::default() };
        }
    };
    let meta_len = if !single {
        match f.metadata() {
            Ok(m) if m.len() > MAX_GREP_FILE_BYTES => {
                return FileGrepRes { skipped_large: true, ..Default::default() };
            }
            Ok(m) => m.len() as usize,
            Err(_) => 0,
        }
    } else {
        0
    };
    raw_buf.clear();
    if meta_len > raw_buf.capacity() {
        raw_buf.reserve(meta_len - raw_buf.capacity());
    }
    use std::io::Read;
    if let Err(e) = f.read_to_end(raw_buf) {
        if single {
            return FileGrepRes {
                single_err: Some(format!("cannot read {}: {e}", full.display())),
                ..Default::default()
            };
        }
        return FileGrepRes {
            unreadable: true,
            ..Default::default()
        };
    }
    let raw: &[u8] = raw_buf.as_slice();
    let hit_cap = if opts.all_hits || single {
        usize::MAX
    } else if opts.per_file > 0 {
        opts.per_file
    } else {
        MAX_GREP_HITS_PER_FILE
    };
    // Ultra-fast whole-buffer AVX2/SWAR path for single ASCII needle, case-insensitive, no context, no word-boundary.
    if all_ascii && !opts.case_sensitive && opts.context == 0 && !opts.word && needle_bytes.len() == 1 {
        let needle = needle_bytes[0];
        let mut file_hits = 0usize;
        let mut raw_est = 0usize;
        let mut snip_trunc = 0usize;
        let mut buf = String::new();
        let mut matches = Vec::new();
        let mut pos = 0usize;
        let mut prev_line_end = 0usize;
        let mut cur_line_no = 1usize;
        while pos < raw.len() {
            let Some(rel_pos) = find_ci_ascii(&raw[pos..], needle) else { break };
            let abs = pos + rel_pos;
            let line_start = raw[prev_line_end..abs]
                .iter()
                .rposition(|&b| b == b'\n')
                .map_or(prev_line_end, |p| prev_line_end + p + 1);
            let line_end_nl = raw[abs..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(raw.len(), |p| abs + p);
            cur_line_no += count_newlines(&raw[prev_line_end..line_start]);
            let lb = if line_end_nl > line_start && raw[line_end_nl - 1] == b'\r' {
                &raw[line_start..line_end_nl - 1]
            } else {
                &raw[line_start..line_end_nl]
            };
            file_hits += 1;
            raw_est += rel.len() + lb.len() + 6;
            if opts.collect_matches {
                let prefix = String::from_utf8_lossy(&raw[line_start..abs]);
                matches.push(GrepMatch {
                    path: rel.to_string(),
                    line: cur_line_no,
                    column: prefix.chars().count() + 1,
                });
            }
            if !opts.files_only && !opts.count_only && file_hits <= hit_cap {
                if buf.is_empty() {
                    buf.push_str(rel);
                    buf.push('\n');
                }
                let ls = String::from_utf8_lossy(lb);
                let (snip, cut) = format_snippet(ls.trim(), opts.no_trunc);
                if cut {
                    snip_trunc += 1;
                }
                buf.push_str(&format!("  {}:{snip}\n", cur_line_no));
            }
            let next_pos = (line_end_nl + 1).min(raw.len());
            cur_line_no += if line_end_nl < raw.len() { 1 } else { 0 };
            prev_line_end = next_pos;
            pos = next_pos;
        }
        if file_hits == 0 {
            return FileGrepRes::default();
        }
        let mut hit_trunc = false;
        let rendered = if opts.files_only {
            format!("{rel}\n")
        } else if opts.count_only {
            format!("{rel}: {file_hits}\n")
        } else {
            if file_hits > hit_cap {
                buf.push_str(&format!("  +{}h\n", file_hits - hit_cap));
                hit_trunc = true;
            }
            buf
        };
        return FileGrepRes {
            file_hits,
            raw_est,
            rendered: Some(rendered),
            matches,
            snip_trunc,
            hit_trunc,
            unreadable: false,
            single_err: None,
            skipped_large: false,
        };
    }
    // Single-pass byte scan when ASCII and no context lines requested (zero UTF-8 validation of non-matching lines).
    if all_ascii && opts.context == 0 {
        let mut file_hits = 0usize;
        let mut raw_est = 0usize;
        let mut snip_trunc = 0usize;
        let mut buf = String::new();
        let mut matches = Vec::new();
        for (idx, line_b) in raw.split(|&b| b == b'\n').enumerate() {
            let lb = if line_b.last() == Some(&b'\r') { &line_b[..line_b.len() - 1] } else { line_b };
            let hit = if opts.case_sensitive {
                bytes_match_needles_cs(lb, needle_bytes, opts.word)
            } else {
                bytes_match_needles(lb, needle_bytes, opts.word)
            };
            if hit {
                file_hits += 1;
                raw_est += rel.len() + lb.len() + 6;
                if opts.collect_matches {
                    let ls = String::from_utf8_lossy(lb);
                    let col = find_first_needle_col(&ls, needles, opts.case_sensitive, opts.word);
                    matches.push(GrepMatch {
                        path: rel.to_string(),
                        line: idx + 1,
                        column: col,
                    });
                }
                if !opts.files_only && !opts.count_only && file_hits <= hit_cap {
                    if buf.is_empty() {
                        buf.push_str(rel);
                        buf.push('\n');
                    }
                    let ls = String::from_utf8_lossy(lb);
                    let (snip, cut) = format_snippet(ls.trim(), opts.no_trunc);
                    if cut {
                        snip_trunc += 1;
                    }
                    buf.push_str(&format!("  {}:{snip}\n", idx + 1));
                }
            }
        }
        if file_hits == 0 {
            return FileGrepRes::default();
        }
        let mut hit_trunc = false;
        let rendered = if opts.files_only {
            format!("{rel}\n")
        } else if opts.count_only {
            format!("{rel}: {file_hits}\n")
        } else {
            if file_hits > hit_cap {
                buf.push_str(&format!("  +{}h\n", file_hits - hit_cap));
                hit_trunc = true;
            }
            buf
        };
        return FileGrepRes {
            file_hits,
            raw_est,
            rendered: Some(rendered),
            matches,
            snip_trunc,
            hit_trunc,
            unreadable: false,
            single_err: None,
            skipped_large: false,
        };
    }
    let content = match String::from_utf8(raw.to_vec()) {
        Ok(c) => c,
        Err(e) if single => {
            return FileGrepRes {
                    skipped_large: false,
                single_err: Some(format!("cannot read {}: {e}", full.display())),
                ..Default::default()
            };
        }
        Err(_) => {
            return FileGrepRes { unreadable: true, ..Default::default() };
        }
    };
    // Whole-file fast-reject: skip splitting lines when no needle occurs anywhere.
    if all_ascii && !bytes_match_needles(content.as_bytes(), needle_bytes, opts.word) {
        return FileGrepRes::default();
    }
    let mut match_idxs = Vec::new();
    let mut matches = Vec::new();
    let mut raw_est = 0usize;
    let mut line_count = 0usize;
    for (idx, line) in content.lines().enumerate() {
        line_count = idx + 1;
        if line_matches_needles(line, needles, needle_bytes, all_ascii, opts.word) {
            match_idxs.push(idx);
            raw_est += rel.len() + line.len() + 6;
            if opts.collect_matches {
                let col = find_first_needle_col(line, needles, opts.case_sensitive, opts.word);
                matches.push(GrepMatch {
                    path: rel.to_string(),
                    line: idx + 1,
                    column: col,
                });
            }
        }
    }
    let file_hits = match_idxs.len();
    if file_hits == 0 {
        return FileGrepRes::default();
    }
    let mut snip_trunc = 0usize;
    let mut hit_trunc = false;
    let rendered = if opts.files_only {
        format!("{rel}\n")
    } else if opts.count_only {
        format!("{rel}: {file_hits}\n")
    } else {
        let lines: Vec<&str> = if opts.context > 0 {
            content.lines().collect()
        } else {
            Vec::new()
        };
        let mut buf = format!("{rel}\n");
        let mut emitted_lines = HashSet::new();
        if opts.context > 0 {
            for &midx in match_idxs.iter().take(hit_cap) {
                let lo = midx.saturating_sub(opts.context);
                let hi = (midx + opts.context + 1).min(line_count);
                for (li, line) in lines.iter().enumerate().take(hi).skip(lo) {
                    if !emitted_lines.insert(li) {
                        continue;
                    }
                    let (snip, cut) = format_snippet(line.trim(), opts.no_trunc);
                    if cut {
                        snip_trunc += 1;
                    }
                    let sep = if li == midx { ':' } else { '-' };
                    buf.push_str(&format!("  {}{sep}{snip}\n", li + 1));
                }
            }
        } else {
            let mut cur_take = 0usize;
            for (idx, line) in content.lines().enumerate() {
                if cur_take >= hit_cap.min(file_hits) {
                    break;
                }
                if match_idxs[cur_take] == idx {
                    let (snip, cut) = format_snippet(line.trim(), opts.no_trunc);
                    if cut {
                        snip_trunc += 1;
                    }
                    buf.push_str(&format!("  {}:{snip}\n", idx + 1));
                    cur_take += 1;
                }
            }
        }
        if file_hits > hit_cap {
            buf.push_str(&format!("  +{}h\n", file_hits - hit_cap));
            hit_trunc = true;
        }
        buf
    };
    FileGrepRes {
        file_hits,
        raw_est,
        rendered: Some(rendered),
        matches,
        snip_trunc,
        hit_trunc,
        unreadable: false,
        single_err: None,
        skipped_large: false,
    }
}

