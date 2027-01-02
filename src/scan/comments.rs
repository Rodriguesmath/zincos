use super::Lang;

/// Strip line/block comments and blank out string/char literal bodies for comment-safe scanning.
/// Preserves `in_block` state across lines for `/* ... */` languages.
pub fn strip_comments_line(line: &str, lang: Lang, in_block: &mut bool) -> String {
    if matches!(lang, Lang::Md | Lang::Toml) {
        return line.to_string();
    }
    if matches!(lang, Lang::Py | Lang::Ruby) {
        let mut out = String::with_capacity(line.len());
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                out.push(' ');
                if b == b'\\' && i + 1 < bytes.len() {
                    out.push(' ');
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if b == b'#' {
                break;
            }
            if b == b'"' || b == b'\'' {
                quote = Some(b);
                out.push(' ');
                i += 1;
                continue;
            }
            out.push(line[i..].chars().next().unwrap_or(' '));
            i += line[i..].chars().next().map_or(1, char::len_utf8);
        }
        return out;
    }

    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if *in_block {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                *in_block = false;
                out.push_str("  ");
                i += 2;
            } else {
                let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
                out.push(' ');
                i += ch_len;
            }
            continue;
        }
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                out.push_str("  ");
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
                out.push(' ');
            } else {
                let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
                out.push(' ');
                i += ch_len;
                continue;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            *in_block = true;
            out.push_str("  ");
            i += 2;
            continue;
        }
        if b == b'"' {
            quote = Some(b);
            out.push(' ');
            i += 1;
            continue;
        }
        if b == b'\'' {
            if lang == Lang::Rs {
                // In Rust, `'` is a char literal only when closed as `'x'` or `'\...'`;
                // otherwise it is a lifetime (`'a`, `'_`, `'static`) or loop label (`'outer:`).
                let is_char_lit =
                    (i + 2 < bytes.len() && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'')
                        || (i + 3 < bytes.len()
                            && bytes[i + 1] == b'\\'
                            && bytes[i + 2..].iter().take(6).any(|&c| c == b'\''));
                if !is_char_lit {
                    out.push('\'');
                    i += 1;
                    continue;
                }
            }
            quote = Some(b);
            out.push(' ');
            i += 1;
            continue;
        }
        let ch = line[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Strip line/block comments while preserving string/char literal contents intact
/// (used for signature display so TS union literals and string constants remain readable).
pub fn strip_comments_keep_strings(line: &str, lang: Lang, in_block: &mut bool) -> String {
    if matches!(lang, Lang::Md | Lang::Toml | Lang::Py) {
        return line.to_string();
    }
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if *in_block {
            if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                *in_block = false;
                i += 2;
            } else {
                i += line[i..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch1 = line[i..].chars().next().unwrap_or('\\');
                out.push(ch1);
                i += ch1.len_utf8();
                if i < bytes.len() {
                    let ch2 = line[i..].chars().next().unwrap_or(' ');
                    out.push(ch2);
                    i += ch2.len_utf8();
                }
                continue;
            }
            if b == q {
                quote = None;
            }
            let ch = line[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            *in_block = true;
            i += 2;
            continue;
        }
        if b == b'"' || b == b'\'' || (lang == Lang::Js && b == b'`') {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        let ch = line[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}
