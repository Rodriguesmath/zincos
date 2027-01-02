use super::comments::strip_comments_line;
use super::imports::is_binary_or_minified;
use super::langs::{
    detect_lang, extract_c_typedef_closing, extract_cpp_member_def, extract_def, take_ident,
};
use super::{
    is_gitignored, is_venv_dir, load_simple_gitignore, FileData, Lang, MAX_FILE_BYTES, SKIP_DIRS,
};
use crate::graph::{FxHashMap, Graph, Kind, Op};
use std::fs;
use std::path::Path;

pub(super) fn collect_scan_candidates(
    root: &Path,
    dir: &Path,
    ignored: &[String],
    out: &mut Vec<(String, String, std::path::PathBuf, Lang)>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let local_ignored: Vec<String>;
    let eff_ignored: &[String] = if dir != root && dir.join(".gitignore").is_file() {
        let mut merged = ignored.to_vec();
        let dir_rel = dir
            .strip_prefix(root)
            .unwrap_or(dir)
            .to_string_lossy()
            .replace('\\', "/");
        for pat in load_simple_gitignore(dir) {
            if pat.contains('/') {
                merged.push(format!("{dir_rel}/{pat}"));
            } else {
                merged.push(pat);
            }
        }
        local_ignored = merged;
        &local_ignored
    } else {
        ignored
    };
    let has_ig = !eff_ignored.is_empty();
    let mut subdirs = Vec::new();
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if ft.is_dir() {
            if SKIP_DIRS.contains(&name) || name.starts_with('.') || is_venv_dir(&p) {
                continue;
            }
            if has_ig {
                let rel_s = p
                    .strip_prefix(root)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                if is_gitignored(eff_ignored, name, &rel_s) {
                    continue;
                }
            }
            subdirs.push(p);
        } else if ft.is_file() {
            let Some(lang) = detect_lang(&p) else {
                continue;
            };
            let rel_s = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            if has_ig && is_gitignored(eff_ignored, name, &rel_s) {
                continue;
            }
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            out.push((rel_s, stem, p, lang));
        }
    }
    for sub in subdirs {
        collect_scan_candidates(root, &sub, eff_ignored, out);
    }
}

pub(super) struct ParsedFile {
    rel: String,
    stem: String,
    lang: Lang,
    content: String,
    defs: Vec<(u32, Kind, String, bool)>,
}

pub(super) fn parse_one_file(rel: &str, stem: &str, p: &Path, lang: Lang) -> Option<ParsedFile> {
    let meta = fs::metadata(p).ok()?;
    if meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let content = fs::read_to_string(p).ok()?;
    // H148: skip binary/minified files (\0 in prefix or very long average line length).
    if is_binary_or_minified(&content) {
        return None;
    }
    let mut defs = Vec::new();
    let mut skip_next_rs_fn = false;
    let mut rs_cfg_test_pending = false;
    let mut in_go_type_block = false;
    let mut in_block_comment = false;
    let mut c_typedef_depth: usize = 0;
    let mut in_c_typedef = false;
    let mut c_typedef_start: u32 = 0;
    let mut c_typedef_saw_brace = false;
    let mut c_typedef_awaiting_alias = false;
    let mut c_brace_depth: usize = 0;
    let mut cur_cpp_class: Option<(String, usize)> = None;
    let mut pending_cpp_class: Option<String> = None;
    for (idx, line) in content.lines().enumerate() {
        let lt = line.trim();
        let clean_owned = if matches!(lang, Lang::C | Lang::Js) {
            strip_comments_line(line, lang, &mut in_block_comment)
        } else {
            String::new()
        };
        let eff_line = if matches!(lang, Lang::C | Lang::Js) {
            clean_owned.as_str()
        } else {
            line
        };
        let eff_trim = eff_line.trim();
        if matches!(lang, Lang::C | Lang::Js) && eff_trim.is_empty() {
            continue;
        }
        let line_no = (idx + 1) as u32;
        if lang == Lang::C {
            let depth_before = c_brace_depth;
            let update_c_braces = |s: &str, d: &mut usize, cur: &mut Option<(String, usize)>| {
                for b in s.bytes() {
                    if b == b'{' {
                        *d += 1;
                    } else if b == b'}' {
                        *d = d.saturating_sub(1);
                        if let Some((_, open_d)) = cur.as_ref() {
                            if *d <= *open_d {
                                *cur = None;
                            }
                        }
                    }
                }
            };
            if in_c_typedef {
                if c_typedef_awaiting_alias {
                    if eff_trim.contains(';') {
                        if let Some((k, n, exp)) = extract_c_typedef_closing(eff_trim) {
                            defs.push((c_typedef_start, k, n, exp));
                        }
                        in_c_typedef = false;
                        c_typedef_awaiting_alias = false;
                        c_typedef_saw_brace = false;
                    }
                    update_c_braces(eff_line, &mut c_brace_depth, &mut cur_cpp_class);
                    continue;
                }
                for b in eff_trim.bytes() {
                    if b == b'{' {
                        c_typedef_depth += 1;
                        c_typedef_saw_brace = true;
                    } else if b == b'}' {
                        c_typedef_depth = c_typedef_depth.saturating_sub(1);
                    }
                }
                if c_typedef_saw_brace && c_typedef_depth == 0 {
                    if eff_trim.contains(';') {
                        if let Some((k, n, exp)) = extract_c_typedef_closing(eff_trim) {
                            defs.push((c_typedef_start, k, n, exp));
                        }
                        in_c_typedef = false;
                        c_typedef_saw_brace = false;
                    } else {
                        c_typedef_awaiting_alias = true;
                    }
                } else if !c_typedef_saw_brace && eff_trim.ends_with(';') && c_typedef_depth == 0 {
                    in_c_typedef = false;
                }
                update_c_braces(eff_line, &mut c_brace_depth, &mut cur_cpp_class);
                continue;
            }
            if eff_trim.starts_with("typedef ")
                && (eff_trim.contains("struct")
                    || eff_trim.contains("enum")
                    || eff_trim.contains("union"))
                && !eff_trim.ends_with(';')
            {
                let mut opens = 0usize;
                let mut closes = 0usize;
                for b in eff_trim.bytes() {
                    if b == b'{' {
                        opens += 1;
                    } else if b == b'}' {
                        closes += 1;
                    }
                }
                c_typedef_depth = opens.saturating_sub(closes);
                c_typedef_start = line_no;
                c_typedef_saw_brace = opens > 0;
                c_typedef_awaiting_alias = false;
                in_c_typedef = true;
                update_c_braces(eff_line, &mut c_brace_depth, &mut cur_cpp_class);
                continue;
            }
            if let Some(cls) = pending_cpp_class.clone() {
                if eff_trim.contains('{') {
                    cur_cpp_class = Some((cls, depth_before));
                    pending_cpp_class = None;
                    update_c_braces(eff_line, &mut c_brace_depth, &mut cur_cpp_class);
                    continue;
                } else if eff_trim.contains(';') {
                    pending_cpp_class = None;
                }
            }
            if let Some((ref cls, open_d)) = cur_cpp_class {
                if depth_before == open_d + 1 {
                    if let Some((kind, name, is_export)) = extract_cpp_member_def(eff_trim, cls) {
                        defs.push((line_no, kind, name, is_export));
                    }
                }
                update_c_braces(eff_line, &mut c_brace_depth, &mut cur_cpp_class);
                continue;
            }
            if depth_before == 0 {
                if let Some((kind, name, is_export)) = extract_def(eff_line, lang) {
                    defs.push((line_no, kind, name.clone(), is_export));
                    if kind == Kind::Class
                        && (eff_trim.starts_with("class ") || eff_trim.starts_with("struct "))
                    {
                        if eff_trim.contains('{') {
                            cur_cpp_class = Some((name, depth_before));
                        } else if !eff_trim.ends_with(';') {
                            pending_cpp_class = Some(name);
                        }
                    }
                }
            }
            update_c_braces(eff_line, &mut c_brace_depth, &mut cur_cpp_class);
            continue;
        }
        if lang == Lang::Rs {
            if lt.starts_with("#[cfg(test)]") {
                rs_cfg_test_pending = true;
                skip_next_rs_fn = true;
                if lt.contains("mod ") {
                    // Only a *block* means the test code is here and the file is over.
                    // `#[cfg(test)] mod tests;` names another file, and stopping at it
                    // dropped every symbol after the line -- twelve functions in
                    // src/grep/mod.rs, invisible to `loc`, `x`, `trace` and `ctx`.
                    if lt.trim_end().ends_with(';') {
                        rs_cfg_test_pending = false;
                        // Nothing here to mark as test-only: the next `fn` is production
                        // code and used to be skipped as if it were the test.
                        skip_next_rs_fn = false;
                    } else {
                        break;
                    }
                }
                continue;
            }
            if rs_cfg_test_pending
                && !lt.is_empty()
                && !lt.starts_with("//")
                && !lt.starts_with("#[")
            {
                rs_cfg_test_pending = false;
                if lt.starts_with("mod ") || lt.starts_with("pub mod ") {
                    if !lt.trim_end().ends_with(';') {
                        break;
                    }
                    // `mod tests;` names another file: the next `fn` is production code,
                    // not the test the attribute was about.
                    skip_next_rs_fn = false;
                }
            }
            // `#[cfg(test)]` arms a skip for the item it annotates, which is a function
            // most of the time -- but `#[cfg(test)] use regex::{...};` arms nothing, and
            // the flag then swallowed the next real function (twelve of them in
            // src/grep/mod.rs, `format_snippet` among them).
            if skip_next_rs_fn && !lt.is_empty() && !lt.starts_with("//") && !lt.starts_with("#[") {
                let is_fn = lt.starts_with("fn ")
                    || lt.starts_with("pub fn ")
                    || lt.starts_with("async fn ")
                    || lt.contains(" fn ");
                if !is_fn {
                    skip_next_rs_fn = false;
                }
            }
            if lt.starts_with("#[test]")
                || lt.starts_with("#[tokio::test")
                || lt.starts_with("#[async_std::test")
            {
                skip_next_rs_fn = true;
                continue;
            }
        }
        if lang == Lang::Go {
            if in_go_type_block {
                if lt == ")" || lt.starts_with(')') {
                    in_go_type_block = false;
                } else if !lt.is_empty()
                    && !lt.starts_with("//")
                    && !line.starts_with("\t\t")
                    && !line.starts_with("        ")
                {
                    if let Some(n) = take_ident(lt) {
                        let k = if lt.contains("struct") || lt.contains("interface") {
                            Kind::Class
                        } else {
                            Kind::Type
                        };
                        let exp = n.chars().next().is_some_and(|c| c.is_ascii_uppercase());
                        defs.push((line_no, k, n, exp));
                    }
                }
                continue;
            }
            if lt.starts_with("type (") || lt == "type(" {
                in_go_type_block = true;
                continue;
            }
        }
        if let Some((kind, name, is_export)) = extract_def(eff_line, lang) {
            if skip_next_rs_fn && kind == Kind::Fn {
                skip_next_rs_fn = false;
                continue;
            }
            skip_next_rs_fn = false;
            defs.push((line_no, kind, name, is_export));
        }
    }
    Some(ParsedFile {
        rel: rel.to_string(),
        stem: stem.to_string(),
        lang,
        content,
        defs,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn walk(
    root: &Path,
    dir: &Path,
    g: &mut Graph,
    files_data: &mut Vec<FileData>,
    sym_by_name: &mut FxHashMap<String, Vec<u32>>,
    file_by_stem: &mut FxHashMap<String, u32>,
    file_by_rel: &mut FxHashMap<String, u32>,
    ignored: &[String],
) {
    let mut cands = Vec::new();
    collect_scan_candidates(root, dir, ignored, &mut cands);
    cands.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    let parsed: Vec<ParsedFile> = if cands.len() >= 32 {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8);
        let chunk_sz = cands.len().div_ceil(workers);
        let mut chunks: Vec<Vec<ParsedFile>> = Vec::with_capacity(workers);
        std::thread::scope(|s| {
            let handles: Vec<_> = cands
                .chunks(chunk_sz)
                .map(|chunk| {
                    s.spawn(move || {
                        chunk
                            .iter()
                            .filter_map(|(rel, stem, p, lang)| parse_one_file(rel, stem, p, *lang))
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            for h in handles {
                chunks.push(h.join().unwrap_or_default());
            }
        });
        chunks.into_iter().flatten().collect()
    } else {
        cands
            .iter()
            .filter_map(|(rel, stem, p, lang)| parse_one_file(rel, stem, p, *lang))
            .collect()
    };

    for pf in parsed {
        let file_id = g.add_node(Kind::File, pf.stem.clone(), pf.rel.clone(), 1);
        file_by_rel.insert(pf.rel.clone(), file_id);
        if pf.lang != Lang::Md
            && !pf.stem.is_empty()
            && pf.stem != "index"
            && pf.stem != "__init__"
            && pf.stem != "mod"
        {
            file_by_stem.entry(pf.stem).or_insert(file_id);
        }
        for (line_no, kind, name, is_export) in pf.defs {
            let sid = g.add_node(kind, name.clone(), pf.rel.clone(), line_no);
            g.add_edge(file_id, Op::Define, sid);
            if is_export {
                g.add_edge(file_id, Op::Export, sid);
            }
            if name.len() >= 3 {
                sym_by_name.entry(name).or_default().push(sid);
            }
        }
        files_data.push(FileData {
            file_id,
            rel: pf.rel,
            lang: pf.lang,
            content: pf.content,
        });
    }
}
