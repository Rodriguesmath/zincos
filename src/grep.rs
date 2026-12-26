//! Fast literal search (`zincos g` with runtime AVX2), file path search (`zincos f`),
//! and compact git diff (`zincos d`).

use crate::graph::Graph;
use crate::scan::{detect_lang_pub, is_gitignored, is_skipped_dir, load_simple_gitignore};
use crate::tools::log_gain;
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;

pub(crate) const MAX_GREP_FILES: usize = 3000;
const MAX_GREP_HITS_PER_FILE: usize = 6;
const GREP_SNIPPET_CHARS: usize = 120;
const MAX_GREP_TOTAL_FILES: usize = 25;
const MAX_DIFF_LINES: usize = 160;

/// Result of `zincos g`: rendered text (footer included) plus the hit count for the exit code.
#[derive(Debug)]
pub struct GrepOut {
    pub out: String,
    pub hits: usize,
}

#[derive(Debug, Default, Clone)]
pub struct GrepOpts {
    pub files_only: bool,
    pub count_only: bool,
    pub word: bool,
    pub code_only: bool,
    pub case_sensitive: bool,
    pub all_hits: bool,
    pub no_trunc: bool,
    pub regex: bool,
    pub context: usize,
    pub globs: Vec<String>,
    pub rank: bool,
    pub per_file: usize,
}

#[derive(Debug, Clone)]
enum RxAtom {
    Lit(char),
    Any,
    Class { neg: bool, ranges: Vec<(char, char)> },
}

#[derive(Debug, Clone)]
struct RxTerm {
    atom: RxAtom,
    min: usize,
    max: Option<usize>,
}

#[derive(Debug, Clone)]
struct RxBranch {
    anchor_start: bool,
    anchor_end: bool,
    terms: Vec<RxTerm>,
}

/// Compact Thompson-NFA regex subset (O(n*m) worst-case, immune to ReDoS).
/// Supports: literals, `\x` escapes, `\d`/`\w`/`\s`, `.`, `[abc]`, `[a-z]`, `[^...]`, `*`, `+`, `?`, `^`, `$`, top-level `|`.
#[derive(Debug, Clone)]
pub(crate) struct SimpleRegex {
    branches: Vec<RxBranch>,
    ci: bool,
}

impl SimpleRegex {
    pub(crate) fn compile(pat: &str, case_sensitive: bool) -> Result<Self, String> {
        if pat.is_empty() {
            return Err("empty regex pattern".to_string());
        }
        let ci = !case_sensitive;
        let mut raw_branches = Vec::new();
        let mut start = 0usize;
        let bytes = pat.as_bytes();
        let mut i = 0usize;
        let mut in_cls = false;
        while i < bytes.len() {
            let b = bytes[i];
            if b == b'\\' {
                if i + 1 >= bytes.len() {
                    return Err("trailing backslash in regex".to_string());
                }
                i += 2;
                continue;
            }
            if b == b'[' && !in_cls {
                in_cls = true;
            } else if b == b']' && in_cls {
                in_cls = false;
            } else if b == b'|' && !in_cls {
                raw_branches.push(&pat[start..i]);
                start = i + 1;
            }
            i += 1;
        }
        if in_cls {
            return Err("unclosed character class '[' in regex".to_string());
        }
        raw_branches.push(&pat[start..]);

        let mut branches = Vec::with_capacity(raw_branches.len());
        for rb in raw_branches {
            let mut chars = rb.chars().peekable();
            let mut anchor_start = false;
            let mut anchor_end = false;
            if chars.peek() == Some(&'^') {
                anchor_start = true;
                chars.next();
            }
            let mut terms = Vec::new();
            while let Some(c) = chars.next() {
                if c == '$' && chars.peek().is_none() {
                    anchor_end = true;
                    break;
                }
                let atom = match c {
                    '.' => RxAtom::Any,
                    '\\' => {
                        let esc = chars.next().ok_or_else(|| "trailing backslash in regex".to_string())?;
                        match esc {
                            'd' => RxAtom::Class { neg: false, ranges: vec![('0', '9')] },
                            'w' => RxAtom::Class {
                                neg: false,
                                ranges: vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
                            },
                            's' => RxAtom::Class {
                                neg: false,
                                ranges: vec![(' ', ' '), ('\t', '\t'), ('\r', '\r')],
                            },
                            't' => RxAtom::Lit('\t'),
                            other => RxAtom::Lit(if ci { other.to_ascii_lowercase() } else { other }),
                        }
                    }
                    '[' => {
                        let mut neg = false;
                        if chars.peek() == Some(&'^') {
                            neg = true;
                            chars.next();
                        }
                        let mut ranges = Vec::new();
                        let mut closed = false;
                        while let Some(cc) = chars.next() {
                            if cc == ']' && !ranges.is_empty() {
                                closed = true;
                                break;
                            }
                            let lo = if cc == '\\' {
                                chars.next().ok_or_else(|| "trailing backslash in class".to_string())?
                            } else {
                                cc
                            };
                            let lo = if ci { lo.to_ascii_lowercase() } else { lo };
                            if chars.peek() == Some(&'-') {
                                chars.next();
                                if let Some(&next_c) = chars.peek() {
                                    if next_c != ']' {
                                        let hi = chars.next().unwrap();
                                        let hi = if hi == '\\' {
                                            chars.next().ok_or_else(|| "trailing backslash in class".to_string())?
                                        } else {
                                            hi
                                        };
                                        let hi = if ci { hi.to_ascii_lowercase() } else { hi };
                                        ranges.push((lo, hi));
                                        continue;
                                    }
                                    ranges.push((lo, lo));
                                    ranges.push(('-', '-'));
                                    continue;
                                }
                            }
                            ranges.push((lo, lo));
                        }
                        if !closed {
                            return Err("unclosed character class '[' in regex".to_string());
                        }
                        RxAtom::Class { neg, ranges }
                    }
                    '(' | ')' => {
                        return Err("unsupported regex grouping '()' (use top-level alternation `a|b`)".to_string());
                    }
                    other => RxAtom::Lit(if ci { other.to_ascii_lowercase() } else { other }),
                };
                let (min, max) = match chars.peek() {
                    Some('*') => {
                        chars.next();
                        (0, None)
                    }
                    Some('+') => {
                        chars.next();
                        (1, None)
                    }
                    Some('?') => {
                        chars.next();
                        (0, Some(1))
                    }
                    _ => (1, Some(1)),
                };
                terms.push(RxTerm { atom, min, max });
            }
            branches.push(RxBranch { anchor_start, anchor_end, terms });
        }
        Ok(Self { branches, ci })
    }

    #[inline]
    fn atom_matches(atom: &RxAtom, c: char, ci: bool) -> bool {
        let ch = if ci { c.to_ascii_lowercase() } else { c };
        match atom {
            RxAtom::Lit(l) => ch == *l,
            RxAtom::Any => ch != '\n',
            RxAtom::Class { neg, ranges } => {
                let hit = ranges.iter().any(|&(lo, hi)| ch >= lo && ch <= hi);
                if *neg { !hit } else { hit }
            }
        }
    }

    fn branch_matches(br: &RxBranch, chars: &[char], ci: bool) -> bool {
        let n = chars.len();
        let m = br.terms.len();
        let mut active = vec![false; m + 1];
        let mut next = vec![false; m + 1];
        let close_eps = |states: &mut [bool]| {
            let mut changed = true;
            while changed {
                changed = false;
                for i in 0..m {
                    if states[i] && br.terms[i].min == 0 && !states[i + 1] {
                        states[i + 1] = true;
                        changed = true;
                    }
                }
            }
        };
        active[0] = true;
        close_eps(&mut active);
        if active[m] && (!br.anchor_end || n == 0) {
            return true;
        }
        for (pos, &c) in chars.iter().enumerate() {
            next.fill(false);
            if !br.anchor_start {
                next[0] = true;
            }
            for i in 0..m {
                if !active[i] {
                    continue;
                }
                let term = &br.terms[i];
                if Self::atom_matches(&term.atom, c, ci) {
                    if term.max.is_none() {
                        next[i] = true;
                    }
                    next[i + 1] = true;
                }
            }
            close_eps(&mut next);
            if next[m] && (!br.anchor_end || pos + 1 == n) {
                return true;
            }
            std::mem::swap(&mut active, &mut next);
        }
        if br.anchor_end { active[m] } else { false }
    }

    pub(crate) fn is_match(&self, line: &str) -> bool {
        let chars: Vec<char> = line.chars().collect();
        self.branches.iter().any(|br| Self::branch_matches(br, &chars, self.ci))
    }
}

fn format_snippet(t: &str, no_trunc: bool) -> (String, bool) {
    if no_trunc {
        return (t.to_string(), false);
    }
    let mut snip = t.chars().take(GREP_SNIPPET_CHARS).collect::<String>();
    if t.chars().count() > GREP_SNIPPET_CHARS {
        snip.push('…');
        (snip, true)
    } else {
        (snip, false)
    }
}

fn cmd_grep_regex(rx: &SimpleRegex, root: &Path, opts: &GrepOpts) -> Result<GrepOut, String> {
    let mut files: Vec<(String, std::path::PathBuf)> = Vec::new();
    if root.is_file() {
        let rel = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        files.push((rel, root.to_path_buf()));
    } else if root.is_dir() {
        let ignored = load_simple_gitignore(root);
        collect_code_files(root, root, &ignored, &mut files, MAX_GREP_FILES);
        files.retain(|(rel, _)| {
            (!opts.code_only || !Graph::is_noise_path(rel))
                && (opts.globs.is_empty() || path_allowed_by_globs(rel, &opts.globs))
        });
    } else {
        return Err(format!("not found: {}", root.display()));
    }
    let scanned = files.len();
    let hit_cap = if root.is_file() || opts.all_hits {
        usize::MAX
    } else if opts.per_file > 0 {
        opts.per_file
    } else {
        MAX_GREP_HITS_PER_FILE
    };
    let mut out = String::new();
    let mut total_hits = 0usize;
    let mut matched_files = 0usize;
    let mut snip_trunc = 0usize;
    let mut hit_trunc = false;
    for (rel, full) in &files {
        let Ok(content) = fs::read_to_string(full) else {
            continue;
        };
        let mut f_hits = 0usize;
        let mut buf = String::new();
        for (idx, line) in content.lines().enumerate() {
            if rx.is_match(line) {
                f_hits += 1;
                if !opts.files_only && !opts.count_only && f_hits <= hit_cap {
                    if buf.is_empty() {
                        buf.push_str(rel);
                        buf.push('\n');
                    }
                    let (snip, cut) = format_snippet(line.trim(), opts.no_trunc);
                    if cut {
                        snip_trunc += 1;
                    }
                    buf.push_str(&format!("  {}:{snip}\n", idx + 1));
                }
            }
        }
        if f_hits == 0 {
            continue;
        }
        matched_files += 1;
        total_hits += f_hits;
        if opts.files_only {
            out.push_str(&format!("{rel}\n"));
        } else if opts.count_only {
            out.push_str(&format!("{rel}: {f_hits}\n"));
        } else {
            out.push_str(&buf);
            if f_hits > hit_cap {
                out.push_str(&format!("  +{}h\n", f_hits - hit_cap));
                hit_trunc = true;
            }
        }
    }
    if !opts.files_only {
        let mut notes = Vec::new();
        if snip_trunc > 0 {
            notes.push(format!("{snip_trunc} lines cut at {GREP_SNIPPET_CHARS} chars (…)"));
        }
        if hit_trunc {
            notes.push(format!("capped at {hit_cap} hits/file (+Nh; -a for all)"));
        }
        if notes.is_empty() {
            out.push_str(&format!("-- {total_hits} hits in {matched_files} / {scanned} files\n"));
        } else {
            out.push_str(&format!(
                "-- {total_hits} hits in {matched_files} / {scanned} files; {}\n",
                notes.join("; ")
            ));
        }
    }
    Ok(GrepOut { out, hits: total_hits })
}

fn is_non_code_or_doc(p: &str) -> bool {
    let Some(ext) = Path::new(p).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("json")
        || ext.eq_ignore_ascii_case("toml")
        || ext.eq_ignore_ascii_case("yaml")
        || ext.eq_ignore_ascii_case("yml")
        || ext.eq_ignore_ascii_case("lock")
        || ext.eq_ignore_ascii_case("md")
        || ext.eq_ignore_ascii_case("txt")
        || ext.eq_ignore_ascii_case("csv")
        || ext.eq_ignore_ascii_case("tsv")
}

fn path_allowed_by_globs(rel: &str, globs: &[String]) -> bool {
    if globs.is_empty() {
        return true;
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let mut has_inc = false;
    let mut inc_hit = false;
    for g in globs {
        if let Some(ex) = g.strip_prefix('!') {
            if crate::scan::glob_match(ex, rel) || crate::scan::glob_match(ex, name) {
                return false;
            }
        } else {
            has_inc = true;
            if crate::scan::glob_match(g, rel) || crate::scan::glob_match(g, name) {
                inc_hit = true;
            }
        }
    }
    !has_inc || inc_hit
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn has_byte_u64(word: u64, splat: u64) -> bool {
    let x = word ^ splat;
    (x.wrapping_sub(0x0101_0101_0101_0101) & !x & 0x8080_8080_8080_8080) != 0
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn find_ci_ascii_avx2(hay: &[u8], needle_low: &[u8]) -> Option<usize> {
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
        if b == first_lo || (!same && b == first_hi) {
            if nlen == 1 || hay[i + 1..i + nlen].eq_ignore_ascii_case(&needle_low[1..]) {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

#[inline]
fn find_ci_ascii(hay: &[u8], needle_low: &[u8]) -> Option<usize> {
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
            if b == first_lo || (!same && b == first_hi) {
                if nlen == 1 || hay[i + 1..i + nlen].eq_ignore_ascii_case(&needle_low[1..]) {
                    return Some(i);
                }
            }
            i += 1;
        }
    }
    while i < end {
        let b = hay[i];
        if b == first_lo || (!same && b == first_hi) {
            if nlen == 1 || hay[i + 1..i + nlen].eq_ignore_ascii_case(&needle_low[1..]) {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn count_newlines_avx2(bytes: &[u8]) -> usize {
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
fn count_newlines(bytes: &[u8]) -> usize {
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
            for j in i..i + 8 {
                if bytes[j] == b'\n' {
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
fn bytes_match_needles(hay: &[u8], needles: &[&[u8]], word: bool) -> bool {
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

fn line_matches_needles(line: &str, needles: &[String], needle_bytes: &[&[u8]], all_ascii: bool, word: bool) -> bool {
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
fn bytes_match_needles_cs(hay: &[u8], needles: &[&[u8]], word: bool) -> bool {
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

#[derive(Default)]
struct FileGrepRes {
    file_hits: usize,
    raw_est: usize,
    rendered: Option<String>,
    snip_trunc: usize,
    hit_trunc: bool,
    unreadable: bool,
    skipped_large: bool,
    single_err: Option<String>,
}

fn grep_one_file(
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
                file_hits: 0,
                raw_est: 0,
                rendered: None,
                snip_trunc: 0,
                hit_trunc: false,
                unreadable: false,
                    skipped_large: false,
                single_err: Some(format!("cannot read {}: {e}", full.display())),
            };
        }
        return FileGrepRes {
            file_hits: 0,
            raw_est: 0,
            rendered: None,
            snip_trunc: 0,
            hit_trunc: false,
            unreadable: true,
            single_err: None,
            skipped_large: false,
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
            return FileGrepRes {
                file_hits: 0,
                raw_est: 0,
                rendered: None,
                snip_trunc: 0,
                hit_trunc: false,
                unreadable: false,
                single_err: None,
                skipped_large: false,
            };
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
            return FileGrepRes {
                file_hits: 0,
                raw_est: 0,
                rendered: None,
                snip_trunc: 0,
                hit_trunc: false,
                unreadable: false,
                single_err: None,
                skipped_large: false,
            };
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
        return FileGrepRes {
            file_hits: 0,
            raw_est: 0,
            rendered: None,
            snip_trunc: 0,
            hit_trunc: false,
            unreadable: false,
            single_err: None,
            skipped_large: false,
        };
    }
    let mut match_idxs = Vec::new();
    let mut raw_est = 0usize;
    let mut line_count = 0usize;
    for (idx, line) in content.lines().enumerate() {
        line_count = idx + 1;
        if line_matches_needles(line, needles, needle_bytes, all_ascii, opts.word) {
            match_idxs.push(idx);
            raw_est += rel.len() + line.len() + 6;
        }
    }
    let file_hits = match_idxs.len();
    if file_hits == 0 {
        return FileGrepRes {
            file_hits: 0,
            raw_est: 0,
            rendered: None,
            snip_trunc: 0,
            hit_trunc: false,
            unreadable: false,
            single_err: None,
            skipped_large: false,
        };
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
                for li in lo..hi {
                    if !emitted_lines.insert(li) {
                        continue;
                    }
                    let (snip, cut) = format_snippet(lines[li].trim(), opts.no_trunc);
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
        snip_trunc,
        hit_trunc,
        unreadable: false,
        single_err: None,
        skipped_large: false,
    }
}

/// `zincos g <pat> [dir|file]` — compact grouped literal search (case-insensitive substring).
#[cfg(test)]
pub fn cmd_grep(pattern: &str, root: &Path) -> Result<GrepOut, String> {
    cmd_grep_opts(pattern, root, &GrepOpts::default())
}

/// `zincos g [-l|-c|-w] [-C n] [--glob p] <pat> [dir|file]` — supports `a|b` alternation.
pub fn cmd_grep_opts(pattern: &str, root: &Path, opts: &GrepOpts) -> Result<GrepOut, String> {
    if pattern.is_empty() {
        return Err("empty pattern".to_string());
    }
    if opts.regex {
        let rx = SimpleRegex::compile(pattern, opts.case_sensitive)?;
        return cmd_grep_regex(&rx, root, opts);
    }
    let needles: Vec<String> = pattern
        .split('|')
        .map(|s| if opts.case_sensitive { s.to_string() } else { s.to_lowercase() })
        .filter(|s| !s.is_empty())
        .collect();
    if needles.is_empty() {
        return Err("empty pattern".to_string());
    }
    let all_ascii = needles.iter().all(|n| n.is_ascii());
    let needle_bytes: Vec<&[u8]> = needles.iter().map(|s| s.as_bytes()).collect();
    let single = root.is_file();
    let mut scan_capped = false;
    let (scanned, results): (usize, Vec<FileGrepRes>) = if single {
        let rel = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut raw_buf = Vec::new();
        let r = grep_one_file(&rel, root, true, &needles, &needle_bytes, all_ascii, opts, &mut raw_buf);
        (1, vec![r])
    } else if root.is_dir() {
        use std::sync::{Condvar, Mutex};
        let ignored = load_simple_gitignore(root);
        let has_ig = !ignored.is_empty();
        struct WorkState {
            dirs: Vec<std::path::PathBuf>,
            active: usize,
            waiting: usize,
            scanned: usize,
            capped: bool,
        }
        let state = Mutex::new(WorkState {
            dirs: vec![root.to_path_buf()],
            active: 0,
            waiting: 0,
            scanned: 0,
            capped: false,
        });
        let cv = Condvar::new();
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8);
        let mut all_hits: Vec<(String, FileGrepRes)> = Vec::new();
        let mut total_unreadable = 0usize;
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    let st = &state;
                    let cv_r = &cv;
                    let ig = &ignored;
                    let n_ref = &needles;
                    let nb_ref = &needle_bytes;
                    s.spawn(move || {
                        let mut local_hits: Vec<(String, FileGrepRes)> = Vec::new();
                        let mut local_unreadable = 0usize;
                        let mut local_files: Vec<(String, std::path::PathBuf)> = Vec::new();
                        let mut local_dirs: Vec<std::path::PathBuf> = Vec::new();
                        let mut raw_buf: Vec<u8> = Vec::with_capacity(64 * 1024);
                        loop {
                            let dir = {
                                let mut g = st.lock().unwrap();
                                loop {
                                    if g.capped {
                                        return (local_hits, local_unreadable);
                                    }
                                    if let Some(d) = g.dirs.pop() {
                                        g.active += 1;
                                        break d;
                                    }
                                    if g.active == 0 {
                                        if g.waiting > 0 {
                                            cv_r.notify_all();
                                        }
                                        return (local_hits, local_unreadable);
                                    }
                                    g.waiting += 1;
                                    g = cv_r.wait(g).unwrap();
                                    g.waiting -= 1;
                                }
                            };
                            local_files.clear();
                            local_dirs.clear();
                            if let Ok(entries) = fs::read_dir(&dir) {
                                for e in entries.flatten() {
                                    let Ok(ft) = e.file_type() else { continue };
                                    let p = e.path();
                                    let Some(name) = p.file_name().and_then(|x| x.to_str()) else { continue };
                                    if ft.is_dir() {
                                        if is_skipped_dir(name) || name.starts_with('.') {
                                            continue;
                                        }
                                        if has_ig {
                                            let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy();
                                            if is_gitignored(ig, name, &rel) {
                                                continue;
                                            }
                                        }
                                        local_dirs.push(p);
                                    } else if ft.is_file() && is_searchable_file(&p) {
                                        let rel_cow = p.strip_prefix(root).unwrap_or(&p).to_string_lossy();
                                        #[cfg(windows)]
                                        let rel = rel_cow.replace('\\', "/");
                                        #[cfg(not(windows))]
                                        let rel = rel_cow.into_owned();
                                        if has_ig && is_gitignored(ig, name, &rel) {
                                            continue;
                                        }
                                        if opts.code_only && Graph::is_noise_path(&rel) {
                                            continue;
                                        }
                                        if !opts.globs.is_empty() && !path_allowed_by_globs(&rel, &opts.globs) {
                                            continue;
                                        }
                                        local_files.push((rel, p));
                                    }
                                }
                            }
                            let allowed = {
                                let mut g = st.lock().unwrap();
                                g.active -= 1;
                                if !local_dirs.is_empty() && !g.capped {
                                    g.dirs.append(&mut local_dirs);
                                    if g.waiting > 0 {
                                        cv_r.notify_all();
                                    }
                                } else if g.active == 0 && g.dirs.is_empty() && g.waiting > 0 {
                                    cv_r.notify_all();
                                }
                                let rem = MAX_GREP_FILES.saturating_sub(g.scanned);
                                if local_files.len() > rem {
                                    g.capped = true;
                                    g.scanned = MAX_GREP_FILES;
                                    if g.waiting > 0 {
                                        cv_r.notify_all();
                                    }
                                    rem
                                } else {
                                    g.scanned += local_files.len();
                                    local_files.len()
                                }
                            };
                            for (rel, full) in local_files.drain(..allowed) {
                                let res = grep_one_file(&rel, &full, false, n_ref, nb_ref, all_ascii, opts, &mut raw_buf);
                                if res.unreadable || res.skipped_large {
                                    if res.unreadable {
                                        local_unreadable += 1;
                                    } else {
                                        local_hits.push((rel, res));
                                    }
                                } else if res.file_hits > 0 {
                                    local_hits.push((rel, res));
                                }
                            }
                        }
                    })
                })
                .collect();
            for h in handles {
                if let Ok((lh, lu)) = h.join() {
                    all_hits.extend(lh);
                    total_unreadable += lu;
                }
            }
        });
        let g = state.into_inner().unwrap();
        scan_capped = g.capped;
        if opts.rank {
            all_hits.sort_unstable_by(|a, b| {
                (
                    is_non_code_or_doc(&a.0),
                    crate::graph::Graph::is_noise_path(&a.0),
                    std::cmp::Reverse(a.1.file_hits),
                    &a.0,
                )
                    .cmp(&(
                        is_non_code_or_doc(&b.0),
                        crate::graph::Graph::is_noise_path(&b.0),
                        std::cmp::Reverse(b.1.file_hits),
                        &b.0,
                    ))
            });
        } else {
            all_hits.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        }
        let mut flat: Vec<FileGrepRes> = all_hits.into_iter().map(|(_, r)| r).collect();
        for _ in 0..total_unreadable {
            flat.push(FileGrepRes {
                file_hits: 0,
                raw_est: 0,
                rendered: None,
                snip_trunc: 0,
                hit_trunc: false,
                unreadable: true,
                single_err: None,
                skipped_large: false,
            });
        }
        (g.scanned, flat)
    } else {
        return Err(format!("path not found: {}", root.display()));
    };

    let mut out = String::new();
    let mut raw_est = 0usize;
    let mut total_hits = 0usize;
    let mut matched_files = 0usize;
    let mut more_files = 0usize;
    let mut snip_trunc = 0usize;
    let mut hit_trunc_files = 0usize;
    let mut unreadable = 0usize;

    let mut large_skipped = 0usize;
    for r in results {
        if let Some(e) = r.single_err {
            return Err(e);
        }
        if r.skipped_large {
            large_skipped += 1;
            continue;
        }
        if r.unreadable {
            unreadable += 1;
            continue;
        }
        if r.file_hits == 0 {
            continue;
        }
        raw_est += r.raw_est;
        total_hits += r.file_hits;
        if matched_files < MAX_GREP_TOTAL_FILES {
            if let Some(txt) = r.rendered {
                out.push_str(&txt);
            }
            snip_trunc += r.snip_trunc;
            if r.hit_trunc {
                hit_trunc_files += 1;
            }
        } else {
            more_files += 1;
        }
        matched_files += 1;
    }
    if more_files > 0 {
        out.push_str(&format!("+{more_files}f\n"));
    }

    // Footer: always present so "no match" is distinguishable from a broken query.
    let mut foot = if total_hits == 0 {
        format!("-- 0 hits / {scanned} files")
    } else {
        format!("-- {total_hits} hits in {matched_files} / {scanned} files")
    };
    let mut notes: Vec<String> = Vec::new();
    if snip_trunc > 0 {
        notes.push(format!("{snip_trunc} lines cut at {GREP_SNIPPET_CHARS} chars (…)"));
    }
    if hit_trunc_files > 0 {
        let cap_used = if opts.per_file > 0 { opts.per_file } else { MAX_GREP_HITS_PER_FILE };
        notes.push(format!("{hit_trunc_files} files capped at {cap_used} hits (+Nh; -a for all)"));
    }
    if more_files > 0 {
        notes.push(format!("{more_files} matching files not shown (+Nf)"));
    }
    if scan_capped {
        notes.push(format!("scan stopped at {MAX_GREP_FILES} files, results incomplete"));
    }
    if unreadable > 0 {
        notes.push(format!("{unreadable} files unreadable as text"));
    }
    if large_skipped > 0 {
        notes.push(format!("{large_skipped} files >1MB skipped"));
    }
    if !notes.is_empty() {
        foot.push_str(&format!("; {}", notes.join("; ")));
    }
    out.push_str(&foot);
    out.push('\n');
    // Baseline is an *estimate* of `rg -n` output (all matching lines, uncapped); see show_gain.
    log_gain("g", raw_est, out.len());
    Ok(GrepOut { out, hits: total_hits })
}

/// `zincos d [git-diff-args...]` — ultra-compact git diff (-U1, stripped boilerplate headers).
pub fn cmd_diff(extra_args: &[String]) -> Result<String, String> {
    let mut raw_cmd = Command::new("git");
    raw_cmd.arg("diff").arg("--no-color").args(extra_args);
    let raw_out = raw_cmd.output().map_err(|e| format!("git:{e}"))?;
    let raw_str = String::from_utf8_lossy(&raw_out.stdout);

    let mut cmp_cmd = Command::new("git");
    cmp_cmd.arg("diff").arg("-U1").arg("--no-color").args(extra_args);
    let cmp_out = cmp_cmd.output().map_err(|e| format!("git:{e}"))?;
    let cmp_str = String::from_utf8_lossy(&cmp_out.stdout);

    let mut out = String::new();
    let mut lines_emitted = 0usize;
    let mut skipped = 0usize;
    for line in cmp_str.lines() {
        if line.starts_with("index ")
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("old mode")
            || line.starts_with("new mode")
        {
            continue;
        }
        let cleaned = if let Some(rest) = line.strip_prefix("diff --git ") {
            // Keep only destination path (b/...)
            match rest.rsplit_once(" b/") {
                Some((_, b)) => format!("@ {b}"),
                None => format!("@ {rest}"),
            }
        } else if line.starts_with("@@ ") {
            // Keep only new-file hunk line
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 3 {
                format!("@@ {}", parts[2])
            } else {
                line.to_string()
            }
        } else {
            line.to_string()
        };
        if lines_emitted < MAX_DIFF_LINES {
            out.push_str(&cleaned);
            out.push('\n');
            lines_emitted += 1;
        } else {
            skipped += 1;
        }
    }
    if skipped > 0 {
        out.push_str(&format!("+{skipped}L\n"));
    }
    log_gain("d", raw_str.len(), out.len());
    Ok(out)
}

fn is_searchable_file(p: &Path) -> bool {
    if detect_lang_pub(p).is_some() {
        return true;
    }
    if let Some(ext) = p.extension().and_then(|s| s.to_str()) {
        if ext.eq_ignore_ascii_case("toml")
            || ext.eq_ignore_ascii_case("yaml")
            || ext.eq_ignore_ascii_case("yml")
            || ext.eq_ignore_ascii_case("json")
            || ext.eq_ignore_ascii_case("sql")
            || ext.eq_ignore_ascii_case("css")
            || ext.eq_ignore_ascii_case("scss")
            || ext.eq_ignore_ascii_case("html")
            || ext.eq_ignore_ascii_case("xml")
            || ext.eq_ignore_ascii_case("sh")
            || ext.eq_ignore_ascii_case("bash")
            || ext.eq_ignore_ascii_case("zsh")
            || ext.eq_ignore_ascii_case("slint")
            || ext.eq_ignore_ascii_case("vue")
            || ext.eq_ignore_ascii_case("svelte")
            || ext.eq_ignore_ascii_case("ini")
            || ext.eq_ignore_ascii_case("cfg")
            || ext.eq_ignore_ascii_case("txt")
        {
            return true;
        }
    }
    matches!(
        p.file_name().and_then(|s| s.to_str()),
        Some("Dockerfile" | "Makefile" | "Justfile" | "Cargo.lock" | ".env.example")
    )
}

fn collect_search_files(root: &Path, dir: &Path, ignored: &[String], out: &mut Vec<(String, std::path::PathBuf)>, max: usize) {
    if out.len() >= max {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    let has_ig = !ignored.is_empty();
    let mut subdirs: Vec<(String, std::path::PathBuf)> = Vec::new();
    let mut files_here: Vec<(String, std::path::PathBuf)> = Vec::new();
    for e in entries.flatten() {
        if out.len() + files_here.len() >= max {
            break;
        }
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
        if ft.is_dir() {
            if is_skipped_dir(name) || name.starts_with('.') {
                continue;
            }
            if has_ig {
                let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy();
                if is_gitignored(ignored, name, &rel) {
                    continue;
                }
            }
            subdirs.push((name.to_string(), p));
        } else if ft.is_file() && is_searchable_file(&p) {
            let rel_cow = p.strip_prefix(root).unwrap_or(&p).to_string_lossy();
            #[cfg(windows)]
            let rel = rel_cow.replace('\\', "/");
            #[cfg(not(windows))]
            let rel = rel_cow.into_owned();
            if has_ig && is_gitignored(ignored, name, &rel) {
                continue;
            }
            files_here.push((rel, p));
        }
    }
    files_here.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    subdirs.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    for item in files_here {
        if out.len() >= max {
            return;
        }
        out.push(item);
    }
    for (_, sub) in subdirs {
        if out.len() >= max {
            return;
        }
        collect_search_files(root, &sub, ignored, out, max);
    }
}

/// `zincos f <pat> [dir]` — compact file-path finder (case-insensitive, supports `a|b`).
pub fn cmd_find(pattern: &str, root: &Path) -> Result<GrepOut, String> {
    if pattern.is_empty() {
        return Err("empty pattern".to_string());
    }
    if !root.is_dir() {
        return Err(format!("path not found: {}", root.display()));
    }
    let needles: Vec<String> = pattern
        .split('|')
        .map(|s| s.to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if needles.is_empty() {
        return Err("empty pattern".to_string());
    }
    let ignored = load_simple_gitignore(root);
    let mut files = Vec::new();
    collect_search_files(root, root, &ignored, &mut files, MAX_GREP_FILES + 1);
    let capped = files.len() > MAX_GREP_FILES;
    if capped {
        files.truncate(MAX_GREP_FILES);
    }
    let scanned = files.len();
    let mut hits = Vec::new();
    for (rel, _) in files {
        let low = rel.to_lowercase();
        if needles.iter().any(|n| low.contains(n.as_str())) {
            hits.push(rel);
        }
    }
    let total = hits.len();
    let mut out = String::new();
    const MAX_FIND_OUT: usize = 50;
    for rel in hits.iter().take(MAX_FIND_OUT) {
        out.push_str(rel);
        out.push('\n');
    }
    if total > MAX_FIND_OUT {
        out.push_str(&format!("+{}f\n", total - MAX_FIND_OUT));
    }
    let mut foot = format!("-- {total} / {scanned} files");
    if capped {
        foot.push_str(&format!("; scan stopped at {MAX_GREP_FILES} files"));
    }
    out.push_str(&foot);
    out.push('\n');
    Ok(GrepOut { out, hits: total })
}

pub(crate) fn collect_code_files(root: &Path, dir: &Path, ignored: &[String], out: &mut Vec<(String, std::path::PathBuf)>, max: usize) {
    if out.len() >= max {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut paths = Vec::new();
    for e in entries.flatten() {
        paths.push(e.path());
    }
    paths.sort();
    for p in paths {
        if out.len() >= max {
            return;
        }
        if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            let rel = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
            if is_gitignored(ignored, name, &rel) {
                continue;
            }
            if p.is_dir() {
                if is_skipped_dir(name) || name.starts_with('.') {
                    continue;
                }
                collect_code_files(root, &p, ignored, out, max);
            } else if detect_lang_pub(&p).is_some() {
                out.push((rel, p));
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_matches_scalar_find_ci_ascii() {
        if !is_x86_feature_detected!("avx2") {
            return;
        }
        let hay = format!("{}AbCdEf{}z", "x".repeat(40), "y".repeat(40));
        let needle = b"abcdef";
        let got = unsafe { find_ci_ascii_avx2(hay.as_bytes(), needle) };
        assert_eq!(got, Some(40));
        assert_eq!(unsafe { find_ci_ascii_avx2(hay.as_bytes(), b"notfound") }, None);
    }

    #[test]
    fn rank_and_per_file_prioritizes_code_and_caps_hits() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("zincos_grep_rank_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("tests")).unwrap();

        fs::write(
            tmp.join("a_doc.md"),
            "# doc needle_tok\nsecond needle_tok\nthird needle_tok\n",
        )
        .unwrap();
        fs::write(
            tmp.join("b_cfg.json"),
            "{\"a\": \"needle_tok\",\n \"b\": \"needle_tok\",\n \"c\": \"needle_tok\"}\n",
        )
        .unwrap();
        fs::write(
            tmp.join("tests/t_case.rs"),
            "fn t1() { /* needle_tok */ }\nfn t2() { /* needle_tok */ }\nfn t3() { /* needle_tok */ }\n",
        )
        .unwrap();
        fs::write(
            tmp.join("z_src.rs"),
            "fn main() { /* needle_tok */ }\nfn helper() { /* needle_tok */ }\n",
        )
        .unwrap();

        let ranked = cmd_grep_opts(
            "needle_tok",
            &tmp,
            &GrepOpts {
                rank: true,
                per_file: 1,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(ranked.hits, 11);

        let pos_src = ranked.out.find("z_src.rs").unwrap();
        let pos_test = ranked.out.find("tests/t_case.rs").unwrap();
        let pos_md = ranked.out.find("a_doc.md").unwrap();
        let pos_json = ranked.out.find("b_cfg.json").unwrap();
        assert!(pos_src < pos_test, "expected z_src.rs before tests/t_case.rs:\n{}", ranked.out);
        assert!(pos_test < pos_json, "expected tests/t_case.rs before b_cfg.json:\n{}", ranked.out);
        assert!(pos_json < pos_md, "expected b_cfg.json before a_doc.md:\n{}", ranked.out);

        // Verify per_file: 1 caps rendered hit lines to 1 per file and shows +Nh truncation markers.
        assert!(ranked.out.contains("  1:fn main()"), "missing first hit in z_src.rs:\n{}", ranked.out);
        assert!(!ranked.out.contains("  2:fn helper()"), "second hit should be capped:\n{}", ranked.out);
        assert!(ranked.out.contains("  +1h\n"), "missing +1h for z_src.rs:\n{}", ranked.out);
        assert!(ranked.out.contains("  +2h\n"), "missing +2h for 3-hit files:\n{}", ranked.out);

        // Default behavior (rank: false, per_file: 0) remains alphabetical and uncapped at 1.
        let default_res = cmd_grep_opts("needle_tok", &tmp, &GrepOpts::default()).unwrap();
        assert!(
            default_res.out.find("a_doc.md").unwrap() < default_res.out.find("z_src.rs").unwrap(),
            "expected alphabetical order when rank=false:\n{}",
            default_res.out
        );
        assert!(default_res.out.contains("  2:fn helper()"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
