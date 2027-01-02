use super::extract_rust::RawSymbol;
use super::identity::SemanticSymbolKind;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum GenericLang {
    Py,
    TsJs,
    Go,
    Java,
    CSharp,
    Kotlin,
    Php,
    Ruby,
    Swift,
    Cpp,
}

impl GenericLang {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Py => "py",
            Self::TsJs => "ts",
            Self::Go => "go",
            Self::Java => "java",
            Self::CSharp => "cs",
            Self::Kotlin => "kt",
            Self::Php => "php",
            Self::Ruby => "rb",
            Self::Swift => "swift",
            Self::Cpp => "cpp",
        }
    }

    pub fn is_indent_or_end(self) -> bool {
        matches!(self, Self::Py | Self::Ruby)
    }
}

pub fn detect_generic_lang(rel_path: &str) -> Option<GenericLang> {
    if rel_path.ends_with(".min.js") || rel_path.ends_with(".d.ts") {
        return None;
    }
    let ext = rel_path.rsplit_once('.')?.1;
    match ext {
        "py" | "pyi" => Some(GenericLang::Py),
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" => Some(GenericLang::TsJs),
        "go" => Some(GenericLang::Go),
        "java" => Some(GenericLang::Java),
        "cs" => Some(GenericLang::CSharp),
        "kt" | "kts" => Some(GenericLang::Kotlin),
        "php" => Some(GenericLang::Php),
        "rb" => Some(GenericLang::Ruby),
        "swift" => Some(GenericLang::Swift),
        "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => Some(GenericLang::Cpp),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawGenericImport {
    pub module_spec: String,
    pub imported_names: Vec<String>,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawInherit {
    pub child_local: usize,
    pub parent_name: String,
    pub is_interface: bool,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawTypeBinding {
    pub owner_local: usize,
    pub var_name: String,
    pub type_name: String,
    pub line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawGenericCall {
    pub enclosing_local: usize,
    pub receiver: Option<String>,
    pub callee: String,
    pub line: u32,
    pub is_callback_ref: bool,
}

#[derive(Clone, Debug)]
pub struct GenericFileFacts {
    pub lang: GenericLang,
    pub symbols: Vec<RawSymbol>,
    pub imports: Vec<RawGenericImport>,
    pub inherits: Vec<RawInherit>,
    pub type_bindings: Vec<RawTypeBinding>,
    pub calls: Vec<RawGenericCall>,
}

pub(crate) fn module_path_from_rel(rel_path: &str) -> String {
    let no_ext = rel_path
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(rel_path);
    no_ext.to_string()
}

pub(crate) fn make_mod_symbol(rel_path: &str) -> RawSymbol {
    let mod_path = module_path_from_rel(rel_path);
    let name = mod_path.rsplit('/').next().unwrap_or(&mod_path).to_string();
    RawSymbol {
        module_path: mod_path,
        owner_local: None,
        name,
        kind: SemanticSymbolKind::Module,
        declaration_start: 1,
        flags: 0,
    }
}

pub(crate) fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

pub(crate) fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub(crate) fn take_ident_prefix(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    if b.is_empty() || !is_ident_start(b[0]) {
        return None;
    }
    let mut i = 1;
    while i < b.len() && is_ident_char(b[i]) {
        i += 1;
    }
    Some(&s[..i])
}

pub(crate) fn is_call_stopword(ident: &str) -> bool {
    matches!(
        ident,
        "if" | "elif"
            | "else"
            | "for"
            | "while"
            | "switch"
            | "case"
            | "match"
            | "return"
            | "catch"
            | "except"
            | "finally"
            | "with"
            | "assert"
            | "throw"
            | "raise"
            | "new"
            | "delete"
            | "typeof"
            | "sizeof"
            | "instanceof"
            | "super"
            | "this"
            | "self"
            | "print"
            | "println"
            | "len"
            | "str"
            | "int"
            | "float"
            | "bool"
            | "list"
            | "dict"
            | "set"
            | "tuple"
            | "range"
            | "enumerate"
            | "zip"
            | "isinstance"
            | "getattr"
            | "setattr"
            | "hasattr"
            | "type"
            | "id"
            | "open"
            | "sum"
            | "min"
            | "max"
            | "sorted"
            | "any"
            | "all"
            | "fmt"
            | "make"
            | "append"
            | "close"
            | "require"
            | "puts"
            | "def"
            | "class"
            | "function"
            | "func"
            | "fun"
            | "import"
            | "from"
            | "export"
            | "package"
            | "namespace"
            | "using"
            | "use"
    )
}

pub(crate) fn scan_calls_and_refs(
    line: &str,
    enclosing_local: usize,
    line_no: u32,
    self_kw: &str,
    out: &mut Vec<RawGenericCall>,
) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_char(bytes[i]) {
                i += 1;
            }
            let ident = &line[start..i];
            let mut next = i;
            while next < bytes.len() && (bytes[next] == b' ' || bytes[next] == b'\t') {
                next += 1;
            }
            // Check receiver immediately before `ident` (`.`, `->`, `::`)
            let receiver = extract_receiver(line, start, self_kw);
            if bytes.get(next) == Some(&b'(') {
                if !is_call_stopword(ident) && ident.len() >= 2 {
                    out.push(RawGenericCall {
                        enclosing_local,
                        receiver,
                        callee: ident.to_string(),
                        line: line_no,
                        is_callback_ref: false,
                    });
                }
            } else if receiver.is_none() && ident.len() >= 5 && !is_call_stopword(ident) {
                let mut prev = start;
                while prev > 0 && (bytes[prev - 1] == b' ' || bytes[prev - 1] == b'\t') {
                    prev -= 1;
                }
                let prev_ch = if prev > 0 {
                    Some(bytes[prev - 1])
                } else {
                    None
                };
                if matches!(prev_ch, Some(b'=' | b',' | b'('))
                    && bytes
                        .get(next)
                        .is_none_or(|&c| matches!(c, b',' | b')' | b';' | b'}'))
                {
                    out.push(RawGenericCall {
                        enclosing_local,
                        receiver: None,
                        callee: ident.to_string(),
                        line: line_no,
                        is_callback_ref: true,
                    });
                }
            }
        } else {
            i += 1;
        }
    }
}

fn extract_receiver(line: &str, ident_start: usize, self_kw: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let sep_start = if ident_start >= 1 && bytes[ident_start - 1] == b'.' {
        ident_start - 1
    } else if ident_start >= 2
        && ((bytes[ident_start - 2] == b'-' && bytes[ident_start - 1] == b'>')
            || (bytes[ident_start - 2] == b':' && bytes[ident_start - 1] == b':'))
    {
        ident_start - 2
    } else {
        return None;
    };
    let mut end = sep_start;
    while end > 0 && (bytes[end - 1] == b' ' || bytes[end - 1] == b'\t') {
        end -= 1;
    }
    let mut s = end;
    while s > 0 && is_ident_char(bytes[s - 1]) {
        s -= 1;
    }
    if s == end {
        return None;
    }
    let raw = &line[s..end];
    if raw == self_kw || raw == "self" || raw == "this" || raw == "$this" {
        return Some("self".to_string());
    }
    Some(raw.to_string())
}
