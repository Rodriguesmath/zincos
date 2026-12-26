//! Fast literal search (`zincos g` with runtime AVX2), file path search (`zincos f`),
//! and compact git diff (`zincos d`).

use crate::graph::Graph;
use crate::scan::{detect_lang_pub, is_gitignored, is_skipped_dir, load_simple_gitignore};
use crate::tools::log_gain;
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

pub(crate) const MAX_GREP_FILES: usize = 3000;
const MAX_GREP_HITS_PER_FILE: usize = 6;
const GREP_SNIPPET_CHARS: usize = 120;
const MAX_GREP_TOTAL_FILES: usize = 25;
const MAX_DIFF_LINES: usize = 160;

/// Structured match coordinate with path separated from line and 1-based column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepMatch {
    pub path: String,
    pub line: usize,
    pub column: usize,
}

/// Result of `zincos g` / `zincos f`: rendered text (footer included), hit count, and optional structured matches.
#[derive(Debug)]
pub struct GrepOut {
    pub out: String,
    pub hits: usize,
    pub matches: Vec<GrepMatch>,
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
    pub collect_matches: bool,
    pub hidden: bool,
}

const HIDDEN_CONFIG_DIRS: &[&str] = &[
    ".github",
    ".gitlab",
    ".circleci",
    ".vscode",
    ".devcontainer",
];

const HIDDEN_CONFIG_FILES: &[&str] = &[
    ".gitlab-ci.yml",
    ".env.example",
    ".env.sample",
    ".env.template",
];

pub(crate) fn is_git_internal_component(name: &str) -> bool {
    name == ".git"
}

pub(crate) fn path_touches_git_internal(rel: &str) -> bool {
    rel.split('/').any(is_git_internal_component)
}

/// Sensitive secret files excluded from automatic discovery even when `--hidden` is enabled.
pub(crate) fn is_sensitive_secret_file(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        ".env.example" | ".env.sample" | ".env.template"
    ) {
        return false;
    }
    if low == ".env" || low.starts_with(".env.") {
        return true;
    }
    if matches!(
        low.as_str(),
        ".npmrc"
            | ".pypirc"
            | ".netrc"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "credentials.json"
    ) {
        return true;
    }
    low.ends_with(".pem") || low.ends_with(".key") || low.ends_with(".p12") || low.ends_with(".pfx")
}

/// Explicit hidden directory traversal policy: `.git` is always excluded; CI/editor config dirs are
/// allowed by default; other dotfiles/dirs require `--hidden` (still respecting `.gitignore`).
pub(crate) fn should_traverse_dir(name: &str, hidden: bool) -> bool {
    if is_git_internal_component(name) || is_skipped_dir(name) {
        return false;
    }
    if name.starts_with('.') {
        hidden || HIDDEN_CONFIG_DIRS.contains(&name)
    } else {
        true
    }
}

/// Explicit file inclusion policy for search/find: excludes `.git` and sensitive secrets even under `--hidden`.
pub(crate) fn should_include_file(p: &Path, name: &str, hidden: bool) -> bool {
    if is_git_internal_component(name) || is_sensitive_secret_file(name) {
        return false;
    }
    if name.starts_with('.') {
        if HIDDEN_CONFIG_FILES.contains(&name) {
            return true;
        }
        if !hidden {
            return false;
        }
    }
    is_searchable_file(p)
}

/// Walk up ancestors of `start` looking for a repository marker (`.git` or `.zincos/idx`).
pub(crate) fn find_repo_root_ancestry(start: &Path) -> Option<PathBuf> {
    let seed = fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    let mut cur = if seed.is_file() { seed.parent()? } else { seed.as_path() };
    loop {
        if cur.join(".git").exists() || cur.join(".zincos/idx").exists() {
            return Some(cur.to_path_buf());
        }
        cur = cur.parent()?;
    }
}

/// Compute a normalized POSIX-style path relative to `canon_root` without string concatenation.
/// Returns `None` if `abs_path` is not strictly inside (or equal to) `canon_root`.
pub(crate) fn repo_rel_path(canon_root: &Path, abs_path: &Path) -> Option<String> {
    let stripped = abs_path.strip_prefix(canon_root).ok()?;
    let mut parts: Vec<String> = Vec::new();
    for comp in stripped.components() {
        match comp {
            Component::Normal(os) => parts.push(os.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(parts.join("/"))
}

/// Resolve the canonical repository root for search commands (`f`, `g`) consistently across CLI and MCP.
pub fn resolve_search_repo_root(
    explicit_repo: Option<&Path>,
    base_dir: &Path,
    targets: &[PathBuf],
) -> Result<PathBuf, String> {
    if let Some(repo) = explicit_repo {
        let canon = fs::canonicalize(repo)
            .map_err(|_| format!("path not found: {}", repo.display()))?;
        return if canon.is_file() {
            canon
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("invalid repo root: {}", repo.display()))
        } else {
            Ok(canon)
        };
    }
    if !targets.is_empty() && targets.iter().all(|t| t.is_absolute()) {
        let first = &targets[0];
        if let Some(found) = find_repo_root_ancestry(first) {
            return fs::canonicalize(&found).or(Ok(found));
        }
        if let Ok(canon_base) = fs::canonicalize(base_dir) {
            if targets.iter().all(|t| {
                fs::canonicalize(t)
                    .map(|c| c.starts_with(&canon_base))
                    .unwrap_or(false)
            }) {
                return Ok(canon_base);
            }
        }
        let canon = fs::canonicalize(first)
            .map_err(|_| format!("path not found: {}", first.display()))?;
        return if canon.is_file() {
            canon
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| format!("invalid path: {}", first.display()))
        } else {
            Ok(canon)
        };
    }
    if let Some(found) = find_repo_root_ancestry(base_dir) {
        return fs::canonicalize(&found).or(Ok(found));
    }
    fs::canonicalize(base_dir).map_err(|_| format!("path not found: {}", base_dir.display()))
}

/// Resolve `raw_target` relative to `base_dir` (if relative), canonicalize it, and verify it stays inside `canon_root`.
pub(crate) fn resolve_contained_target(
    canon_root: &Path,
    base_dir: &Path,
    raw_target: &Path,
) -> Result<(PathBuf, String), String> {
    let joined = if raw_target.is_absolute() {
        raw_target.to_path_buf()
    } else {
        base_dir.join(raw_target)
    };
    let canon = fs::canonicalize(&joined)
        .map_err(|_| format!("path not found: {}", raw_target.display()))?;
    if !canon.starts_with(canon_root) {
        return Err(format!(
            "path escapes repository root: {} (root: {})",
            raw_target.display(),
            canon_root.display()
        ));
    }
    let rel = repo_rel_path(canon_root, &canon).ok_or_else(|| {
        format!(
            "path escapes repository root: {} (root: {})",
            raw_target.display(),
            canon_root.display()
        )
    })?;
    if path_touches_git_internal(&rel) {
        return Err(format!(
            "access to .git internals is excluded: {}",
            raw_target.display()
        ));
    }
    Ok((canon, rel))
}

#[cfg(test)]
fn canonical_root_for_standalone(target: &Path) -> Result<PathBuf, String> {
    let canon = fs::canonicalize(target)
        .map_err(|_| format!("path not found: {}", target.display()))?;
    if let Some(found) = find_repo_root_ancestry(&canon) {
        return fs::canonicalize(&found).or(Ok(found));
    }
    if canon.is_file() {
        canon
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| format!("path not found: {}", target.display()))
    } else {
        Ok(canon)
    }
}

const MAX_REGEX_PATTERN_LEN: usize = 512;
const MAX_REGEX_GROUP_DEPTH: usize = 8;
const MAX_REGEX_STATES: usize = 512;
const UNPATCHED: usize = usize::MAX;

#[derive(Debug, Clone)]
enum RxAtom {
    Lit(char),
    Any,
    Class { neg: bool, ranges: Vec<(char, char)> },
}

#[derive(Debug, Clone)]
enum NfaState {
    Atom(RxAtom, usize),
    Split(usize, usize),
    Jump(usize),
    AnchorStart(usize),
    AnchorEnd(usize),
    Match,
}

#[derive(Debug, Clone, Copy)]
enum NfaPatch {
    AtomNext(usize),
    SplitB(usize),
    JumpNext(usize),
    AnchorNext(usize),
}

struct NfaFrag {
    start: usize,
    outs: Vec<NfaPatch>,
    is_anchor: bool,
}

#[derive(Debug, Clone, Copy)]
struct BitSet512([u64; 8]);

impl BitSet512 {
    #[inline]
    fn new() -> Self {
        Self([0u64; 8])
    }

    #[inline]
    fn set(&mut self, idx: usize) -> bool {
        let w = idx >> 6;
        let mask = 1u64 << (idx & 63);
        let was = (self.0[w] & mask) != 0;
        self.0[w] |= mask;
        !was
    }

    #[inline]
    fn get(&self, idx: usize) -> bool {
        (self.0[idx >> 6] & (1u64 << (idx & 63))) != 0
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.0.iter().all(|&w| w == 0)
    }
}

struct RegexCompiler<'a> {
    chars: Vec<char>,
    pos: usize,
    ci: bool,
    states: Vec<NfaState>,
    _phantom: std::marker::PhantomData<&'a str>,
}

impl<'a> RegexCompiler<'a> {
    fn new(pat: &'a str, ci: bool) -> Self {
        Self {
            chars: pat.chars().collect(),
            pos: 0,
            ci,
            states: Vec::with_capacity(pat.len().min(64) * 2),
            _phantom: std::marker::PhantomData,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        Some(c)
    }

    fn push_state(&mut self, st: NfaState) -> Result<usize, String> {
        if self.states.len() >= MAX_REGEX_STATES {
            return Err(format!("regex exceeds state limit ({MAX_REGEX_STATES})"));
        }
        let id = self.states.len();
        self.states.push(st);
        Ok(id)
    }

    fn patch(&mut self, outs: &[NfaPatch], target: usize) {
        for &p in outs {
            match p {
                NfaPatch::AtomNext(i) => {
                    if let NfaState::Atom(_, ref mut n) = self.states[i] {
                        *n = target;
                    }
                }
                NfaPatch::SplitB(i) => {
                    if let NfaState::Split(_, ref mut b) = self.states[i] {
                        *b = target;
                    }
                }
                NfaPatch::JumpNext(i) => {
                    if let NfaState::Jump(ref mut n) = self.states[i] {
                        *n = target;
                    }
                }
                NfaPatch::AnchorNext(i) => match self.states[i] {
                    NfaState::AnchorStart(ref mut n) | NfaState::AnchorEnd(ref mut n) => *n = target,
                    _ => {}
                },
            }
        }
    }

    fn empty_frag(&mut self) -> Result<NfaFrag, String> {
        let s = self.push_state(NfaState::Jump(UNPATCHED))?;
        Ok(NfaFrag {
            start: s,
            outs: vec![NfaPatch::JumpNext(s)],
            is_anchor: false,
        })
    }

    fn parse_expr(&mut self, depth: usize) -> Result<NfaFrag, String> {
        let mut lhs = self.parse_branch(depth)?;
        while self.peek() == Some('|') {
            self.next();
            let rhs = self.parse_branch(depth)?;
            let sp = self.push_state(NfaState::Split(lhs.start, rhs.start))?;
            let mut outs = lhs.outs;
            outs.extend(rhs.outs);
            lhs = NfaFrag {
                start: sp,
                outs,
                is_anchor: false,
            };
        }
        Ok(lhs)
    }

    fn parse_branch(&mut self, depth: usize) -> Result<NfaFrag, String> {
        let mut acc: Option<NfaFrag> = None;
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let item = self.parse_quantified(depth)?;
            acc = match acc {
                None => Some(item),
                Some(mut prev) => {
                    self.patch(&prev.outs, item.start);
                    prev.outs = item.outs;
                    prev.is_anchor = false;
                    Some(prev)
                }
            };
        }
        match acc {
            Some(f) => Ok(f),
            None => self.empty_frag(),
        }
    }

    fn parse_quantified(&mut self, depth: usize) -> Result<NfaFrag, String> {
        let mut frag = self.parse_atom(depth)?;
        if let Some(q @ ('*' | '+' | '?')) = self.peek() {
            if frag.is_anchor {
                return Err(format!("cannot apply quantifier '{q}' to anchor"));
            }
            self.next();
            if matches!(self.peek(), Some('*' | '+' | '?')) {
                return Err("chained quantifiers are not supported in regex".to_string());
            }
            frag = match q {
                '?' => {
                    let sp = self.push_state(NfaState::Split(frag.start, UNPATCHED))?;
                    let mut outs = frag.outs;
                    outs.push(NfaPatch::SplitB(sp));
                    NfaFrag { start: sp, outs, is_anchor: false }
                }
                '*' => {
                    let sp = self.push_state(NfaState::Split(frag.start, UNPATCHED))?;
                    self.patch(&frag.outs, sp);
                    NfaFrag {
                        start: sp,
                        outs: vec![NfaPatch::SplitB(sp)],
                        is_anchor: false,
                    }
                }
                '+' => {
                    let sp = self.push_state(NfaState::Split(frag.start, UNPATCHED))?;
                    self.patch(&frag.outs, sp);
                    NfaFrag {
                        start: frag.start,
                        outs: vec![NfaPatch::SplitB(sp)],
                        is_anchor: false,
                    }
                }
                _ => unreachable!(),
            };
        }
        Ok(frag)
    }

    fn parse_escape(&mut self) -> Result<RxAtom, String> {
        let esc = self
            .next()
            .ok_or_else(|| "trailing backslash in regex".to_string())?;
        if esc.is_ascii_digit() && esc != '0' {
            return Err(format!("unsupported regex backreference '\\{esc}'"));
        }
        Ok(match esc {
            'd' => RxAtom::Class { neg: false, ranges: vec![('0', '9')] },
            'D' => RxAtom::Class { neg: true, ranges: vec![('0', '9')] },
            'w' => RxAtom::Class {
                neg: false,
                ranges: vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
            },
            'W' => RxAtom::Class {
                neg: true,
                ranges: vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
            },
            's' => RxAtom::Class {
                neg: false,
                ranges: vec![(' ', ' '), ('\t', '\t'), ('\r', '\r')],
            },
            'S' => RxAtom::Class {
                neg: true,
                ranges: vec![(' ', ' '), ('\t', '\t'), ('\r', '\r')],
            },
            't' => RxAtom::Lit('\t'),
            'n' => RxAtom::Lit('\n'),
            'r' => RxAtom::Lit('\r'),
            other => RxAtom::Lit(if self.ci { other.to_ascii_lowercase() } else { other }),
        })
    }

    fn parse_class(&mut self) -> Result<RxAtom, String> {
        let mut neg = false;
        if self.peek() == Some('^') {
            neg = true;
            self.next();
        }
        let mut ranges: Vec<(char, char)> = Vec::new();
        let mut closed = false;
        while let Some(cc) = self.next() {
            if cc == ']' && !ranges.is_empty() {
                closed = true;
                break;
            }
            if cc == '\\' {
                let esc = self
                    .next()
                    .ok_or_else(|| "trailing backslash in character class".to_string())?;
                match esc {
                    'd' => {
                        ranges.push(('0', '9'));
                        continue;
                    }
                    'w' => {
                        ranges.extend([('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')]);
                        continue;
                    }
                    's' => {
                        ranges.extend([(' ', ' '), ('\t', '\t'), ('\r', '\r')]);
                        continue;
                    }
                    't' => {
                        ranges.push(('\t', '\t'));
                        continue;
                    }
                    other => {
                        let lo = other;
                        if self.peek() == Some('-') && self.chars.get(self.pos + 1) != Some(&']') {
                            self.next();
                            let hi = self.parse_class_char()?;
                            if lo > hi {
                                return Err(format!("invalid character range '{lo}-{hi}' in regex"));
                            }
                            ranges.push((lo, hi));
                        } else {
                            ranges.push((lo, lo));
                        }
                        continue;
                    }
                }
            }
            let lo = cc;
            if self.peek() == Some('-') && self.chars.get(self.pos + 1) != Some(&']') {
                self.next();
                let hi = self.parse_class_char()?;
                if lo > hi {
                    return Err(format!("invalid character range '{lo}-{hi}' in regex"));
                }
                ranges.push((lo, hi));
            } else {
                ranges.push((lo, lo));
            }
        }
        if !closed {
            return Err("unclosed character class '[' in regex".to_string());
        }
        Ok(RxAtom::Class { neg, ranges })
    }

    fn parse_class_char(&mut self) -> Result<char, String> {
        let c = self
            .next()
            .ok_or_else(|| "unclosed character class '[' in regex".to_string())?;
        if c == '\\' {
            let esc = self
                .next()
                .ok_or_else(|| "trailing backslash in character class".to_string())?;
            Ok(match esc {
                't' => '\t',
                'n' => '\n',
                'r' => '\r',
                other => other,
            })
        } else {
            Ok(c)
        }
    }

    fn parse_atom(&mut self, depth: usize) -> Result<NfaFrag, String> {
        let c = self
            .next()
            .ok_or_else(|| "unexpected end of regex".to_string())?;
        match c {
            '^' => {
                let s = self.push_state(NfaState::AnchorStart(UNPATCHED))?;
                Ok(NfaFrag {
                    start: s,
                    outs: vec![NfaPatch::AnchorNext(s)],
                    is_anchor: true,
                })
            }
            '$' => {
                let s = self.push_state(NfaState::AnchorEnd(UNPATCHED))?;
                Ok(NfaFrag {
                    start: s,
                    outs: vec![NfaPatch::AnchorNext(s)],
                    is_anchor: true,
                })
            }
            '*' | '+' | '?' => Err(format!("nothing to repeat before '{c}' in regex")),
            ')' => Err("unmatched ')' in regex".to_string()),
            '(' => {
                if depth + 1 > MAX_REGEX_GROUP_DEPTH {
                    return Err(format!(
                        "regex group nesting exceeds limit ({MAX_REGEX_GROUP_DEPTH})"
                    ));
                }
                if self.peek() == Some('?') {
                    self.next();
                    if self.peek() == Some(':') {
                        self.next();
                    } else {
                        return Err(
                            "unsupported regex group syntax '(?...)' (only '(...)' and '(?:...)' are supported)"
                                .to_string(),
                        );
                    }
                }
                let inner = self.parse_expr(depth + 1)?;
                if self.next() != Some(')') {
                    return Err("unclosed group '(' in regex".to_string());
                }
                Ok(NfaFrag {
                    start: inner.start,
                    outs: inner.outs,
                    is_anchor: false,
                })
            }
            '.' => {
                let s = self.push_state(NfaState::Atom(RxAtom::Any, UNPATCHED))?;
                Ok(NfaFrag {
                    start: s,
                    outs: vec![NfaPatch::AtomNext(s)],
                    is_anchor: false,
                })
            }
            '\\' => {
                let atom = self.parse_escape()?;
                let s = self.push_state(NfaState::Atom(atom, UNPATCHED))?;
                Ok(NfaFrag {
                    start: s,
                    outs: vec![NfaPatch::AtomNext(s)],
                    is_anchor: false,
                })
            }
            '[' => {
                let atom = self.parse_class()?;
                let s = self.push_state(NfaState::Atom(atom, UNPATCHED))?;
                Ok(NfaFrag {
                    start: s,
                    outs: vec![NfaPatch::AtomNext(s)],
                    is_anchor: false,
                })
            }
            other => {
                let lit = if self.ci { other.to_ascii_lowercase() } else { other };
                let s = self.push_state(NfaState::Atom(RxAtom::Lit(lit), UNPATCHED))?;
                Ok(NfaFrag {
                    start: s,
                    outs: vec![NfaPatch::AtomNext(s)],
                    is_anchor: false,
                })
            }
        }
    }
}

/// Bounded Thompson-NFA regex engine (strict O(n*m), stack-only bitset execution, immune to ReDoS).
/// Supports: literals, `\x`, `\d`/`\D`/`\w`/`\W`/`\s`/`\S`, `.`, `[abc]`, `[a-z]`, `[^...]`,
/// `*`, `+`, `?`, `^`, `$`, `|`, and nested `(...)` / `(?:...)` groups up to depth 8.
#[derive(Debug, Clone)]
pub(crate) struct SimpleRegex {
    states: Vec<NfaState>,
    start: usize,
    match_state: usize,
    word_count: usize,
    start_eps_mid: BitSet512,
    has_end_anchor: bool,
    ci: bool,
}

impl SimpleRegex {
    pub(crate) fn compile(pat: &str, case_sensitive: bool) -> Result<Self, String> {
        if pat.is_empty() {
            return Err("empty regex pattern".to_string());
        }
        if pat.len() > MAX_REGEX_PATTERN_LEN {
            return Err(format!(
                "regex pattern exceeds length limit ({MAX_REGEX_PATTERN_LEN} bytes)"
            ));
        }
        let ci = !case_sensitive;
        let mut comp = RegexCompiler::new(pat, ci);
        let frag = comp.parse_expr(0)?;
        if comp.pos < comp.chars.len() {
            return Err(format!(
                "unmatched '{}' in regex",
                comp.chars[comp.pos]
            ));
        }
        let match_state = comp.push_state(NfaState::Match)?;
        comp.patch(&frag.outs, match_state);
        let word_count = (comp.states.len() + 63) >> 6;
        let has_end_anchor = comp
            .states
            .iter()
            .any(|s| matches!(s, NfaState::AnchorEnd(_)));
        let mut rx = Self {
            states: comp.states,
            start: frag.start,
            match_state,
            word_count,
            start_eps_mid: BitSet512::new(),
            has_end_anchor,
            ci,
        };
        let mut stack = [0u16; MAX_REGEX_STATES];
        let mut mid = BitSet512::new();
        rx.add_epsilon(rx.start, false, false, &mut mid, &mut stack);
        rx.start_eps_mid = mid;
        Ok(rx)
    }

    #[inline]
    fn atom_matches(atom: &RxAtom, c: char, ci: bool) -> bool {
        match atom {
            RxAtom::Any => c != '\n',
            RxAtom::Lit(l) => {
                let cc = if ci { c.to_ascii_lowercase() } else { c };
                cc == *l
            }
            RxAtom::Class { neg, ranges } => {
                let in_set = if ci && c.is_ascii_alphabetic() {
                    let lo_c = c.to_ascii_lowercase();
                    let hi_c = c.to_ascii_uppercase();
                    ranges.iter().any(|&(a, b)| (lo_c >= a && lo_c <= b) || (hi_c >= a && hi_c <= b))
                } else {
                    ranges.iter().any(|&(a, b)| c >= a && c <= b)
                };
                if *neg { !in_set } else { in_set }
            }
        }
    }

    #[inline]
    fn add_epsilon(
        &self,
        start_id: usize,
        at_start: bool,
        at_end: bool,
        set: &mut BitSet512,
        stack: &mut [u16; MAX_REGEX_STATES],
    ) {
        if !set.set(start_id) {
            return;
        }
        match self.states[start_id] {
            NfaState::Atom(_, _) | NfaState::Match => return,
            _ => {}
        }
        let mut top = 1usize;
        stack[0] = start_id as u16;
        while top > 0 {
            top -= 1;
            let sid = stack[top] as usize;
            match self.states[sid] {
                NfaState::Split(a, b) => {
                    if set.set(b) && top < MAX_REGEX_STATES {
                        stack[top] = b as u16;
                        top += 1;
                    }
                    if set.set(a) && top < MAX_REGEX_STATES {
                        stack[top] = a as u16;
                        top += 1;
                    }
                }
                NfaState::Jump(n) => {
                    if set.set(n) && top < MAX_REGEX_STATES {
                        stack[top] = n as u16;
                        top += 1;
                    }
                }
                NfaState::AnchorStart(n) => {
                    if at_start && set.set(n) && top < MAX_REGEX_STATES {
                        stack[top] = n as u16;
                        top += 1;
                    }
                }
                NfaState::AnchorEnd(n) => {
                    if at_end && set.set(n) && top < MAX_REGEX_STATES {
                        stack[top] = n as u16;
                        top += 1;
                    }
                }
                NfaState::Atom(_, _) | NfaState::Match => {}
            }
        }
    }

    #[inline]
    fn step_char(
        &self,
        cur: &BitSet512,
        c: char,
        at_end: bool,
        anchored_from_zero: bool,
        stack: &mut [u16; MAX_REGEX_STATES],
    ) -> BitSet512 {
        let mut next = BitSet512::new();
        for word_idx in 0..self.word_count {
            let mut w = cur.0[word_idx];
            while w != 0 {
                let bit = w.trailing_zeros() as usize;
                w &= w - 1;
                let sid = (word_idx << 6) | bit;
                if let NfaState::Atom(ref atom, nxt) = self.states[sid] {
                    if Self::atom_matches(atom, c, self.ci) {
                        self.add_epsilon(nxt, false, at_end, &mut next, stack);
                    }
                }
            }
        }
        if !anchored_from_zero {
            if at_end && self.has_end_anchor {
                self.add_epsilon(self.start, false, true, &mut next, stack);
            } else {
                for wi in 0..self.word_count {
                    next.0[wi] |= self.start_eps_mid.0[wi];
                }
            }
        }
        next
    }

    fn run(&self, line: &str, anchored_from_zero: bool, is_line_start: bool) -> bool {
        let mut stack = [0u16; MAX_REGEX_STATES];
        let mut cur = BitSet512::new();
        self.add_epsilon(self.start, is_line_start, line.is_empty(), &mut cur, &mut stack);
        if cur.get(self.match_state) {
            return true;
        }
        if line.is_ascii() {
            let bytes = line.as_bytes();
            let last = bytes.len().saturating_sub(1);
            for (idx, &b) in bytes.iter().enumerate() {
                let next = self.step_char(&cur, b as char, idx == last, anchored_from_zero, &mut stack);
                if next.get(self.match_state) {
                    return true;
                }
                if anchored_from_zero && next.is_empty() {
                    return false;
                }
                cur = next;
            }
            return cur.get(self.match_state);
        }
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            let at_end = chars.peek().is_none();
            let next = self.step_char(&cur, c, at_end, anchored_from_zero, &mut stack);
            if next.get(self.match_state) {
                return true;
            }
            if anchored_from_zero && next.is_empty() {
                return false;
            }
            cur = next;
        }
        cur.get(self.match_state)
    }

    pub(crate) fn is_match(&self, line: &str) -> bool {
        self.run(line, false, true)
    }

    pub(crate) fn find_first_col(&self, line: &str) -> Option<usize> {
        if self.run(line, true, true) {
            return Some(1);
        }
        for (col_idx, (byte_idx, _)) in line.char_indices().enumerate().skip(1) {
            if self.run(&line[byte_idx..], true, false) {
                return Some(col_idx + 1);
            }
        }
        if self.run("", true, line.is_empty()) {
            return Some(line.chars().count() + 1);
        }
        None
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

fn cmd_grep_regex_in_repo(
    rx: &SimpleRegex,
    canon_root: &Path,
    resolved_targets: &[(PathBuf, String)],
    opts: &GrepOpts,
) -> Result<GrepOut, String> {
    let single_file_mode = resolved_targets.len() == 1 && resolved_targets[0].0.is_file();
    let ignored = load_simple_gitignore(canon_root);
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut seen_rel: HashSet<String> = HashSet::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    for (canon_target, rel) in resolved_targets {
        if canon_target.is_file() {
            if !rel.is_empty() && seen_rel.insert(rel.clone()) {
                files.push((rel.clone(), canon_target.clone()));
            }
        } else if canon_target.is_dir() {
            let mut batch: Vec<(String, PathBuf)> = Vec::new();
            let mut batch_seen: HashSet<String> = HashSet::new();
            collect_search_files(
                canon_root,
                canon_target,
                &ignored,
                opts.hidden,
                &mut visited_dirs,
                &mut batch_seen,
                &mut batch,
                MAX_GREP_FILES.saturating_sub(files.len()),
            );
            for (r, p) in batch {
                if (!opts.code_only || !Graph::is_noise_path(&r))
                    && (opts.globs.is_empty() || path_allowed_by_globs(&r, &opts.globs))
                    && seen_rel.insert(r.clone())
                {
                    files.push((r, p));
                }
            }
        } else {
            return Err(format!("path not found: {}", canon_target.display()));
        }
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let scanned = files.len();
    let hit_cap = if single_file_mode || opts.all_hits {
        usize::MAX
    } else if opts.per_file > 0 {
        opts.per_file
    } else {
        MAX_GREP_HITS_PER_FILE
    };
    let mut out = String::new();
    let mut matches: Vec<GrepMatch> = Vec::new();
    let mut total_hits = 0usize;
    let mut matched_files = 0usize;
    let mut snip_trunc = 0usize;
    let mut hit_trunc = false;
    for (rel, full) in &files {
        let Ok(content) = fs::read_to_string(full) else {
            continue;
        };
        let lines: Vec<&str> = if opts.context > 0 {
            content.lines().collect()
        } else {
            Vec::new()
        };
        let mut f_hits = 0usize;
        let mut buf = String::new();
        let mut last_emitted_line: Option<usize> = None;
        for (idx, line) in content.lines().enumerate() {
            if rx.is_match(line) {
                f_hits += 1;
                if opts.collect_matches {
                    let column = rx.find_first_col(line).unwrap_or(1);
                    matches.push(GrepMatch {
                        path: rel.clone(),
                        line: idx + 1,
                        column,
                    });
                }
                if !opts.files_only && !opts.count_only && f_hits <= hit_cap {
                    if buf.is_empty() {
                        buf.push_str(rel);
                        buf.push('\n');
                    }
                    if opts.context > 0 {
                        let start = idx.saturating_sub(opts.context);
                        let end = (idx + opts.context + 1).min(lines.len());
                        let from = match last_emitted_line {
                            Some(prev) => start.max(prev + 1),
                            None => start,
                        };
                        for ci in from..end {
                            let sep = if ci == idx { ':' } else { '-' };
                            let (snip, cut) = format_snippet(lines[ci].trim(), opts.no_trunc);
                            if cut {
                                snip_trunc += 1;
                            }
                            buf.push_str(&format!("  {}{sep}{snip}\n", ci + 1));
                            last_emitted_line = Some(ci);
                        }
                    } else {
                        let (snip, cut) = format_snippet(line.trim(), opts.no_trunc);
                        if cut {
                            snip_trunc += 1;
                        }
                        buf.push_str(&format!("  {}:{snip}\n", idx + 1));
                    }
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
    let mut notes = Vec::new();
    if snip_trunc > 0 {
        notes.push(format!("{snip_trunc} lines cut at {GREP_SNIPPET_CHARS} chars (…)"));
    }
    if hit_trunc {
        notes.push(format!("capped at {hit_cap} hits/file (+Nh; -a for all)"));
    }
    let foot = if total_hits == 0 {
        format!("-- 0 hits / {scanned} files")
    } else if notes.is_empty() {
        format!("-- {total_hits} hits in {matched_files} / {scanned} files")
    } else {
        format!(
            "-- {total_hits} hits in {matched_files} / {scanned} files; {}",
            notes.join("; ")
        )
    };
    out.push_str(&foot);
    out.push('\n');
    Ok(GrepOut { out, hits: total_hits, matches })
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

fn find_first_needle_col(line: &str, needles: &[String], case_sensitive: bool, word: bool) -> usize {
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
struct FileGrepRes {
    file_hits: usize,
    raw_est: usize,
    rendered: Option<String>,
    matches: Vec<GrepMatch>,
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
        matches,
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
#[cfg(test)]
pub fn cmd_grep_opts(pattern: &str, root: &Path, opts: &GrepOpts) -> Result<GrepOut, String> {
    let repo_root = canonical_root_for_standalone(root)?;
    cmd_grep_in_repo(&repo_root, &repo_root, pattern, &[root.to_path_buf()], opts)
}

/// Repository-rooted grep supporting multiple filter targets, symlink containment, and deduplicated repo-relative paths.
pub fn cmd_grep_in_repo(
    repo_root: &Path,
    base_dir: &Path,
    pattern: &str,
    targets: &[PathBuf],
    opts: &GrepOpts,
) -> Result<GrepOut, String> {
    if pattern.is_empty() {
        return Err("empty pattern".to_string());
    }
    let canon_root = fs::canonicalize(repo_root)
        .map_err(|_| format!("path not found: {}", repo_root.display()))?;
    let effective_targets: Vec<PathBuf> = if targets.is_empty() {
        vec![canon_root.clone()]
    } else {
        targets.to_vec()
    };
    let mut resolved_targets: Vec<(PathBuf, String)> = Vec::with_capacity(effective_targets.len());
    let mut seen_canon_targets: HashSet<PathBuf> = HashSet::new();
    for raw in &effective_targets {
        let (canon, rel) = resolve_contained_target(&canon_root, base_dir, raw)?;
        if seen_canon_targets.insert(canon.clone()) {
            resolved_targets.push((canon, rel));
        }
    }
    if opts.regex {
        let rx = SimpleRegex::compile(pattern, opts.case_sensitive)?;
        return cmd_grep_regex_in_repo(&rx, &canon_root, &resolved_targets, opts);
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
    let single_file_mode = resolved_targets.len() == 1 && resolved_targets[0].0.is_file();
    let mut scan_capped = false;
    let (scanned, results): (usize, Vec<FileGrepRes>) = if single_file_mode {
        let (ref full, ref rel) = resolved_targets[0];
        let mut raw_buf = Vec::new();
        let r = grep_one_file(rel, full, true, &needles, &needle_bytes, all_ascii, opts, &mut raw_buf);
        (1, vec![r])
    } else {
        use std::sync::{Condvar, Mutex};
        let ignored = load_simple_gitignore(&canon_root);
        let has_ig = !ignored.is_empty();
        let mut init_dirs: Vec<PathBuf> = Vec::new();
        let mut init_files: Vec<(String, PathBuf)> = Vec::new();
        let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
        let mut seen_files: HashSet<String> = HashSet::new();
        for (canon, rel) in &resolved_targets {
            if canon.is_file() {
                if !rel.is_empty() && seen_files.insert(rel.clone()) {
                    init_files.push((rel.clone(), canon.clone()));
                }
            } else if canon.is_dir() && seen_dirs.insert(canon.clone()) {
                init_dirs.push(canon.clone());
            }
        }
        struct WorkState {
            dirs: Vec<PathBuf>,
            visited_dirs: HashSet<PathBuf>,
            seen_files: HashSet<String>,
            active: usize,
            waiting: usize,
            scanned: usize,
            capped: bool,
        }
        let init_scanned = init_files.len();
        let state = Mutex::new(WorkState {
            dirs: init_dirs,
            visited_dirs: seen_dirs,
            seen_files,
            active: 0,
            waiting: 0,
            scanned: init_scanned,
            capped: init_scanned >= MAX_GREP_FILES,
        });
        let cv = Condvar::new();
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 8);
        let mut all_hits: Vec<(String, FileGrepRes)> = Vec::new();
        let mut total_unreadable = 0usize;
        {
            let mut raw_buf = Vec::with_capacity(64 * 1024);
            for (rel, full) in init_files {
                let res = grep_one_file(&rel, &full, true, &needles, &needle_bytes, all_ascii, opts, &mut raw_buf);
                if res.single_err.is_some() || res.skipped_large || res.file_hits > 0 {
                    all_hits.push((rel, res));
                } else if res.unreadable {
                    total_unreadable += 1;
                }
            }
        }
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..workers)
                .map(|_| {
                    let st = &state;
                    let cv_r = &cv;
                    let ig = &ignored;
                    let root_ref = &canon_root;
                    let n_ref = &needles;
                    let nb_ref = &needle_bytes;
                    s.spawn(move || {
                        let mut local_hits: Vec<(String, FileGrepRes)> = Vec::new();
                        let mut local_unreadable = 0usize;
                        let mut local_files: Vec<(String, PathBuf)> = Vec::new();
                        let mut local_dirs: Vec<PathBuf> = Vec::new();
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
                                    if ft.is_symlink() {
                                        let Ok(canon_p) = fs::canonicalize(&p) else { continue };
                                        if !canon_p.starts_with(root_ref) {
                                            continue;
                                        }
                                        let Some(rel) = repo_rel_path(root_ref, &canon_p) else { continue };
                                        let canon_name = canon_p.file_name().and_then(|x| x.to_str()).unwrap_or(name);
                                        if canon_p.is_dir() {
                                            if !should_traverse_dir(name, opts.hidden)
                                                || !should_traverse_dir(canon_name, opts.hidden)
                                            {
                                                continue;
                                            }
                                            if has_ig && is_gitignored(ig, canon_name, &rel) {
                                                continue;
                                            }
                                            local_dirs.push(canon_p);
                                        } else if canon_p.is_file()
                                            && should_include_file(&canon_p, canon_name, opts.hidden)
                                        {
                                            if has_ig && is_gitignored(ig, canon_name, &rel) {
                                                continue;
                                            }
                                            if opts.code_only && Graph::is_noise_path(&rel) {
                                                continue;
                                            }
                                            if !opts.globs.is_empty() && !path_allowed_by_globs(&rel, &opts.globs) {
                                                continue;
                                            }
                                            local_files.push((rel, canon_p));
                                        }
                                        continue;
                                    }
                                    if ft.is_dir() {
                                        if !should_traverse_dir(name, opts.hidden) {
                                            continue;
                                        }
                                        let Some(rel) = repo_rel_path(root_ref, &p) else { continue };
                                        if has_ig && is_gitignored(ig, name, &rel) {
                                            continue;
                                        }
                                        local_dirs.push(p);
                                    } else if ft.is_file() && should_include_file(&p, name, opts.hidden) {
                                        let Some(rel) = repo_rel_path(root_ref, &p) else { continue };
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
                            let accepted: Vec<(String, PathBuf)> = {
                                let mut g = st.lock().unwrap();
                                g.active -= 1;
                                for d in local_dirs.drain(..) {
                                    if !g.capped && g.visited_dirs.insert(d.clone()) {
                                        g.dirs.push(d);
                                    }
                                }
                                if !g.dirs.is_empty() && !g.capped && g.waiting > 0 {
                                    cv_r.notify_all();
                                } else if g.active == 0 && g.dirs.is_empty() && g.waiting > 0 {
                                    cv_r.notify_all();
                                }
                                let mut uniq: Vec<(String, PathBuf)> = Vec::new();
                                for item in local_files.drain(..) {
                                    if g.seen_files.insert(item.0.clone()) {
                                        uniq.push(item);
                                    }
                                }
                                let rem = MAX_GREP_FILES.saturating_sub(g.scanned);
                                if uniq.len() > rem {
                                    g.capped = true;
                                    g.scanned = MAX_GREP_FILES;
                                    if g.waiting > 0 {
                                        cv_r.notify_all();
                                    }
                                    uniq.truncate(rem);
                                } else {
                                    g.scanned += uniq.len();
                                }
                                uniq
                            };
                            for (rel, full) in accepted {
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
                unreadable: true,
                ..Default::default()
            });
        }
        (g.scanned, flat)
    };

    let mut out = String::new();
    let mut matches: Vec<GrepMatch> = Vec::new();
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
        if opts.collect_matches {
            matches.extend(r.matches);
        }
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
    Ok(GrepOut { out, hits: total_hits, matches })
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
        Some(
            "Dockerfile"
                | "Makefile"
                | "Justfile"
                | "Cargo.lock"
                | ".env.example"
                | ".env.sample"
                | ".env.template"
                | ".gitlab-ci.yml"
                | ".editorconfig"
                | ".gitignore"
                | ".dockerignore"
        )
    )
}

fn collect_search_files(
    canon_root: &Path,
    dir: &Path,
    ignored: &[String],
    hidden: bool,
    visited_dirs: &mut HashSet<PathBuf>,
    seen_files: &mut HashSet<String>,
    out: &mut Vec<(String, PathBuf)>,
    max: usize,
) {
    if out.len() >= max {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    let has_ig = !ignored.is_empty();
    let mut subdirs: Vec<(String, PathBuf)> = Vec::new();
    let mut files_here: Vec<(String, PathBuf)> = Vec::new();
    for e in entries.flatten() {
        if out.len() + files_here.len() >= max {
            break;
        }
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
        if ft.is_symlink() {
            let Ok(canon_p) = fs::canonicalize(&p) else { continue };
            if !canon_p.starts_with(canon_root) {
                continue;
            }
            let Some(rel) = repo_rel_path(canon_root, &canon_p) else { continue };
            let canon_name = canon_p.file_name().and_then(|s| s.to_str()).unwrap_or(name);
            if canon_p.is_dir() {
                if !should_traverse_dir(name, hidden) || !should_traverse_dir(canon_name, hidden) {
                    continue;
                }
                if has_ig && is_gitignored(ignored, canon_name, &rel) {
                    continue;
                }
                subdirs.push((rel, canon_p));
            } else if canon_p.is_file() && should_include_file(&canon_p, canon_name, hidden) {
                if has_ig && is_gitignored(ignored, canon_name, &rel) {
                    continue;
                }
                files_here.push((rel, canon_p));
            }
            continue;
        }
        if ft.is_dir() {
            if !should_traverse_dir(name, hidden) {
                continue;
            }
            let Some(rel) = repo_rel_path(canon_root, &p) else { continue };
            if has_ig && is_gitignored(ignored, name, &rel) {
                continue;
            }
            subdirs.push((rel, p));
        } else if ft.is_file() && should_include_file(&p, name, hidden) {
            let Some(rel) = repo_rel_path(canon_root, &p) else { continue };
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
        if seen_files.insert(item.0.clone()) {
            out.push(item);
        }
    }
    for (_, sub) in subdirs {
        if out.len() >= max {
            return;
        }
        if visited_dirs.insert(sub.clone()) {
            collect_search_files(canon_root, &sub, ignored, hidden, visited_dirs, seen_files, out, max);
        }
    }
}

/// `zincos f <pat> [dir]` — compact file-path finder (case-insensitive, supports `a|b`).
#[cfg(test)]
pub fn cmd_find(pattern: &str, root: &Path) -> Result<GrepOut, String> {
    let repo_root = canonical_root_for_standalone(root)?;
    cmd_find_in_repo(&repo_root, &repo_root, pattern, &[root.to_path_buf()])
}

/// Repository-rooted file finder preserving full repo-relative prefixes and symlink containment.
#[cfg(test)]
pub fn cmd_find_in_repo(
    repo_root: &Path,
    base_dir: &Path,
    pattern: &str,
    targets: &[PathBuf],
) -> Result<GrepOut, String> {
    cmd_find_in_repo_opts(repo_root, base_dir, pattern, targets, false)
}

/// Repository-rooted file finder with explicit hidden-file traversal control.
pub fn cmd_find_in_repo_opts(
    repo_root: &Path,
    base_dir: &Path,
    pattern: &str,
    targets: &[PathBuf],
    hidden: bool,
) -> Result<GrepOut, String> {
    if pattern.is_empty() {
        return Err("empty pattern".to_string());
    }
    let canon_root = fs::canonicalize(repo_root)
        .map_err(|_| format!("path not found: {}", repo_root.display()))?;
    let needles: Vec<String> = pattern
        .split('|')
        .map(|s| s.to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if needles.is_empty() {
        return Err("empty pattern".to_string());
    }
    let effective_targets: Vec<PathBuf> = if targets.is_empty() {
        vec![canon_root.clone()]
    } else {
        targets.to_vec()
    };
    let mut resolved_targets: Vec<(PathBuf, String)> = Vec::with_capacity(effective_targets.len());
    let mut seen_targets: HashSet<PathBuf> = HashSet::new();
    for raw in &effective_targets {
        let (canon, rel) = resolve_contained_target(&canon_root, base_dir, raw)?;
        if seen_targets.insert(canon.clone()) {
            resolved_targets.push((canon, rel));
        }
    }
    let ignored = load_simple_gitignore(&canon_root);
    let mut files = Vec::new();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    let mut seen_files: HashSet<String> = HashSet::new();
    for (canon, rel) in &resolved_targets {
        if files.len() > MAX_GREP_FILES {
            break;
        }
        if canon.is_file() {
            let fname = canon.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if !rel.is_empty() && !is_sensitive_secret_file(fname) && seen_files.insert(rel.clone()) {
                files.push((rel.clone(), canon.clone()));
            }
        } else if canon.is_dir() && visited_dirs.insert(canon.clone()) {
            collect_search_files(
                &canon_root,
                canon,
                &ignored,
                hidden,
                &mut visited_dirs,
                &mut seen_files,
                &mut files,
                MAX_GREP_FILES + 1,
            );
        }
    }
    let capped = files.len() > MAX_GREP_FILES;
    if capped {
        files.truncate(MAX_GREP_FILES);
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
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
    let matches = hits
        .into_iter()
        .map(|path| GrepMatch { path, line: 0, column: 0 })
        .collect();
    Ok(GrepOut { out, hits: total, matches })
}

pub(crate) fn collect_code_files(
    root: &Path,
    dir: &Path,
    ignored: &[String],
    out: &mut Vec<(String, PathBuf)>,
    max: usize,
) {
    let canon_root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let canon_dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    if !canon_dir.starts_with(&canon_root) {
        return;
    }
    let mut visited_dirs = HashSet::new();
    visited_dirs.insert(canon_dir.clone());
    collect_code_files_visited(&canon_root, &canon_dir, ignored, &mut visited_dirs, out, max);
}

fn collect_code_files_visited(
    canon_root: &Path,
    dir: &Path,
    ignored: &[String],
    visited_dirs: &mut HashSet<PathBuf>,
    out: &mut Vec<(String, PathBuf)>,
    max: usize,
) {
    if out.len() >= max {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut paths = Vec::new();
    for e in entries.flatten() {
        if let Ok(ft) = e.file_type() {
            paths.push((e.path(), ft));
        }
    }
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    for (p, ft) in paths {
        if out.len() >= max {
            return;
        }
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else { continue };
        if ft.is_symlink() {
            let Ok(canon_p) = fs::canonicalize(&p) else { continue };
            if !canon_p.starts_with(canon_root) {
                continue;
            }
            let Some(rel) = repo_rel_path(canon_root, &canon_p) else { continue };
            let canon_name = canon_p.file_name().and_then(|s| s.to_str()).unwrap_or(name);
            if is_gitignored(ignored, canon_name, &rel) {
                continue;
            }
            if canon_p.is_dir() {
                if is_skipped_dir(name)
                    || name.starts_with('.')
                    || is_skipped_dir(canon_name)
                    || canon_name.starts_with('.')
                {
                    continue;
                }
                if visited_dirs.insert(canon_p.clone()) {
                    collect_code_files_visited(canon_root, &canon_p, ignored, visited_dirs, out, max);
                }
            } else if canon_p.is_file() && detect_lang_pub(&canon_p).is_some() {
                out.push((rel, canon_p));
            }
            continue;
        }
        let Some(rel) = repo_rel_path(canon_root, &p) else { continue };
        if is_gitignored(ignored, name, &rel) {
            continue;
        }
        if ft.is_dir() {
            if is_skipped_dir(name) || name.starts_with('.') {
                continue;
            }
            if visited_dirs.insert(p.clone()) {
                collect_code_files_visited(canon_root, &p, ignored, visited_dirs, out, max);
            }
        } else if ft.is_file() && detect_lang_pub(&p).is_some() {
            out.push((rel, p));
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

    #[test]
    fn r01_repo_relative_paths_multi_filter_and_roundtrip() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let repo = std::env::temp_dir().join(format!("zincos_r01_rel_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&repo);
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("Core/Inc")).unwrap();
        fs::create_dir_all(repo.join("Core/Src")).unwrap();
        fs::create_dir_all(repo.join("Drivers/HAL/Src")).unwrap();

        fs::write(
            repo.join("Core/Inc/bmp280.h"),
            "int bmp280_init(void);\n",
        )
        .unwrap();
        fs::write(
            repo.join("Core/Src/bmp280.c"),
            "#include \"bmp280.h\"\nint bmp280_init(void) {\n    return HAL_SPI_Transmit();\n}\n",
        )
        .unwrap();
        fs::write(
            repo.join("Drivers/HAL/Src/hal_spi.c"),
            "int HAL_SPI_Transmit(void) { return 0; }\n",
        )
        .unwrap();

        // 1. Single subdirectory filter preserves repo-relative prefix in `f`
        let f_res = cmd_find_in_repo(&repo, &repo, ".h", &[PathBuf::from("Core")]).unwrap();
        assert_eq!(f_res.hits, 1);
        assert!(f_res.out.starts_with("Core/Inc/bmp280.h\n"), "got:\n{}", f_res.out);
        assert_eq!(f_res.matches[0].path, "Core/Inc/bmp280.h");

        // 2. Standalone cmd_find on subdirectory inside a git repo also preserves prefix
        let f_sub = cmd_find(".h", &repo.join("Core")).unwrap();
        assert!(f_sub.out.starts_with("Core/Inc/bmp280.h\n"), "got:\n{}", f_sub.out);

        // 3. Multi-filter grep (literal + regex) emits full repo-relative prefixes and deduplicates overlaps
        let g_lit = cmd_grep_in_repo(
            &repo,
            &repo,
            "HAL_SPI_Transmit",
            &[PathBuf::from("Core"), PathBuf::from("Core/Src"), PathBuf::from("Drivers")],
            &GrepOpts {
                collect_matches: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(g_lit.hits, 2, "overlapping Core + Core/Src must deduplicate:\n{}", g_lit.out);
        assert!(g_lit.out.contains("Core/Src/bmp280.c\n"), "got:\n{}", g_lit.out);
        assert!(g_lit.out.contains("Drivers/HAL/Src/hal_spi.c\n"), "got:\n{}", g_lit.out);
        assert_eq!(g_lit.out.matches("-- ").count(), 1, "must emit single footer:\n{}", g_lit.out);
        assert_eq!(
            g_lit.matches,
            vec![
                GrepMatch { path: "Core/Src/bmp280.c".into(), line: 3, column: 12 },
                GrepMatch { path: "Drivers/HAL/Src/hal_spi.c".into(), line: 1, column: 5 },
            ]
        );

        let g_rx = cmd_grep_in_repo(
            &repo,
            &repo,
            "HAL_SPI_[A-Za-z]+",
            &[PathBuf::from("Core"), PathBuf::from("Drivers")],
            &GrepOpts {
                regex: true,
                collect_matches: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(g_rx.hits, 2);
        assert_eq!(g_rx.matches[0].path, "Core/Src/bmp280.c");
        assert_eq!(g_rx.matches[0].line, 3);
        assert_eq!(g_rx.matches[0].column, 12);
        assert_eq!(g_rx.matches[1].path, "Drivers/HAL/Src/hal_spi.c");

        // 4. Invocation from a subdirectory (`base_dir = repo/Core`, target = `Inc`) still emits repo-relative path
        let f_from_sub = cmd_find_in_repo(&repo, &repo.join("Core"), ".h", &[PathBuf::from("Inc")]).unwrap();
        assert!(f_from_sub.out.starts_with("Core/Inc/bmp280.h\n"), "got:\n{}", f_from_sub.out);

        // 5. Round-trip: every path emitted by `f` and `g` resolves directly against `repo` for read, sig, and extract
        for rel in [f_res.matches[0].path.as_str(), g_lit.matches[0].path.as_str(), g_lit.matches[1].path.as_str()] {
            let full = repo.join(rel);
            assert!(full.is_file(), "round-trip read missing: {}", full.display());
            let sig = crate::tools::cmd_sig(&full).unwrap();
            assert!(!sig.is_empty(), "round-trip sig empty for {rel}");
        }
        let spec = format!("{}:bmp280_init", repo.join(&g_lit.matches[0].path).display());
        let extracted = crate::tools::cmd_extract(&spec, &repo.join(".git/zincos/idx"), false, None, None).unwrap();
        assert!(extracted.contains("HAL_SPI_Transmit"), "round-trip extract failed: {extracted}");

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn r01_spaces_unicode_and_colon_paths_preserve_coordinates() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let repo = std::env::temp_dir().join(format!("zincos_r01_special_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&repo);
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("dir with spaces/módulo café")).unwrap();
        fs::write(
            repo.join("dir with spaces/módulo café/ação.rs"),
            "pub fn café_token() { /* special_hit */ }\n",
        )
        .unwrap();

        #[cfg(unix)]
        {
            fs::create_dir_all(repo.join("ns:v1")).unwrap();
            fs::write(
                repo.join("ns:v1/mod:part.rs"),
                "pub fn colon_path() { /* special_hit */ }\n",
            )
            .unwrap();
        }

        let f_res = cmd_find_in_repo(
            &repo,
            &repo,
            ".rs",
            &[PathBuf::from("dir with spaces")],
        )
        .unwrap();
        assert_eq!(f_res.hits, 1);
        assert_eq!(f_res.matches[0].path, "dir with spaces/módulo café/ação.rs");

        let g_res = cmd_grep_in_repo(
            &repo,
            &repo,
            "special_hit",
            &[PathBuf::from(".")],
            &GrepOpts {
                collect_matches: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(g_res.matches.iter().any(|m| {
            m.path == "dir with spaces/módulo café/ação.rs" && m.line == 1 && m.column > 1
        }));
        #[cfg(unix)]
        {
            assert!(g_res.matches.iter().any(|m| {
                m.path == "ns:v1/mod:part.rs" && m.line == 1 && m.column == 26
            }), "colon path match missing: {:?}", g_res.matches);
            assert!(repo.join("ns:v1/mod:part.rs").is_file());
        }

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn r01_symlinks_and_root_mismatch_cannot_escape_root() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let parent = std::env::temp_dir().join(format!("zincos_r01_sec_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&parent);
        let repo_a = parent.join("repo_a");
        let repo_b = parent.join("repo_b");
        let outside = parent.join("outside_secret");
        fs::create_dir_all(repo_a.join(".git")).unwrap();
        fs::create_dir_all(repo_a.join("src/sub")).unwrap();
        fs::create_dir_all(repo_b.join(".git")).unwrap();
        fs::create_dir_all(repo_b.join("src")).unwrap();
        fs::create_dir_all(&outside).unwrap();

        fs::write(repo_a.join("src/inside.rs"), "fn needle_safe() {}\n").unwrap();
        fs::write(repo_b.join("src/other.rs"), "fn needle_safe() {}\n").unwrap();
        fs::write(outside.join("secret.rs"), "fn needle_safe() { /* LEAKED_OUTSIDE */ }\n").unwrap();

        // Root mismatch via relative escape `../outside_secret`
        let err_rel = cmd_grep_in_repo(
            &repo_a,
            &repo_a,
            "needle_safe",
            &[PathBuf::from("../outside_secret")],
            &GrepOpts::default(),
        )
        .unwrap_err();
        assert!(err_rel.contains("escapes repository root"), "got: {err_rel}");

        // Root mismatch across two different repositories
        let resolved_root = resolve_search_repo_root(
            None,
            &parent,
            &[repo_a.join("src"), repo_b.join("src")],
        )
        .unwrap();
        let err_mismatch = cmd_grep_in_repo(
            &resolved_root,
            &parent,
            "needle_safe",
            &[repo_a.join("src"), repo_b.join("src")],
            &GrepOpts::default(),
        )
        .unwrap_err();
        assert!(err_mismatch.contains("escapes repository root"), "got: {err_mismatch}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // Internal file symlink, internal cyclic dir symlink, external file & dir symlinks
            symlink(repo_a.join("src/inside.rs"), repo_a.join("src/sub/internal_link.rs")).unwrap();
            symlink(repo_a.join("src"), repo_a.join("src/sub/loop_dir")).unwrap();
            symlink(outside.join("secret.rs"), repo_a.join("src/ext_file.rs")).unwrap();
            symlink(&outside, repo_a.join("src/ext_dir")).unwrap();

            // Directory walk (literal, regex, find) must skip external symlinks, not loop, and deduplicate internal symlinks
            let g_lit = cmd_grep_in_repo(&repo_a, &repo_a, "needle_safe", &[PathBuf::from("src")], &GrepOpts::default()).unwrap();
            assert_eq!(g_lit.hits, 1, "must not leak external or duplicate internal symlink:\n{}", g_lit.out);
            assert!(!g_lit.out.contains("LEAKED_OUTSIDE") && !g_lit.out.contains("secret.rs"));
            assert!(g_lit.out.contains("src/inside.rs"));

            let g_rx = cmd_grep_in_repo(
                &repo_a,
                &repo_a,
                "needle_.*",
                &[PathBuf::from("src")],
                &GrepOpts { regex: true, ..Default::default() },
            )
            .unwrap();
            assert_eq!(g_rx.hits, 1, "regex walk leaked or duplicated:\n{}", g_rx.out);
            assert!(!g_rx.out.contains("LEAKED_OUTSIDE"));

            let f_res = cmd_find_in_repo(&repo_a, &repo_a, ".rs", &[PathBuf::from("src")]).unwrap();
            assert_eq!(f_res.hits, 1, "find leaked or duplicated:\n{}", f_res.out);
            assert_eq!(f_res.matches[0].path, "src/inside.rs");

            // Explicit target pointing to external symlink must error out
            let err_ext = cmd_grep_in_repo(
                &repo_a,
                &repo_a,
                "needle_safe",
                &[PathBuf::from("src/ext_file.rs")],
                &GrepOpts::default(),
            )
            .unwrap_err();
            assert!(err_ext.contains("escapes repository root"), "got: {err_ext}");

            // Explicit target pointing to internal symlink resolves cleanly to canonical repo-relative path
            let ok_int = cmd_grep_in_repo(
                &repo_a,
                &repo_a,
                "needle_safe",
                &[PathBuf::from("src/sub/internal_link.rs")],
                &GrepOpts::default(),
            )
            .unwrap();
            assert_eq!(ok_int.hits, 1);
            assert!(ok_int.out.starts_with("src/inside.rs\n"), "got:\n{}", ok_int.out);
        }

        let _ = fs::remove_dir_all(&parent);
    }

    #[test]
    fn r06_hidden_config_allowlist_flag_gitignore_and_secret_protection() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let repo = std::env::temp_dir().join(format!("zincos_r06_hidden_{}_{}", std::process::id(), nanos));
        let _ = fs::remove_dir_all(&repo);
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join(".github/workflows")).unwrap();
        fs::create_dir_all(repo.join(".vscode")).unwrap();
        fs::create_dir_all(repo.join(".hidden_nested/sub")).unwrap();
        fs::create_dir_all(repo.join(".hidden_ignored")).unwrap();

        fs::write(repo.join(".git/config"), "[core]\n\tmarker_token = GIT_SECRET\n").unwrap();
        fs::write(repo.join(".github/workflows/ci.yml"), "run: pytest # marker_token\n").unwrap();
        fs::write(repo.join(".gitlab-ci.yml"), "script: pytest # marker_token\n").unwrap();
        fs::write(repo.join(".vscode/settings.json"), "{\"note\": \"marker_token\"}\n").unwrap();
        fs::write(repo.join(".env.example"), "API_KEY=example # marker_token\n").unwrap();
        fs::write(repo.join(".env"), "API_KEY=REAL_SECRET_MARKER marker_token\n").unwrap();
        fs::write(repo.join(".env.production"), "DB_PASS=PROD_SECRET marker_token\n").unwrap();
        fs::write(repo.join("tls.key"), "PRIVATE KEY marker_token\n").unwrap();
        fs::write(repo.join(".hidden_nested/sub/cfg.yml"), "nested: marker_token\n").unwrap();
        fs::write(repo.join(".hidden_ignored/skip.yml"), "ignored: marker_token\n").unwrap();
        fs::write(repo.join(".gitignore"), ".hidden_ignored/\n").unwrap();

        // 1. Default policy: allowlisted CI/editor config visible; .git, secrets, and non-allowlisted hidden excluded
        let f_def = cmd_find_in_repo_opts(&repo, &repo, ".yml|.json|.env|config", &[PathBuf::from(".")], false).unwrap();
        assert!(f_def.out.contains(".github/workflows/ci.yml"), "missing .github/workflows: {}", f_def.out);
        assert!(f_def.out.contains(".gitlab-ci.yml"), "missing .gitlab-ci.yml: {}", f_def.out);
        assert!(f_def.out.contains(".vscode/settings.json"), "missing .vscode: {}", f_def.out);
        assert!(f_def.out.contains(".env.example"), "missing .env.example: {}", f_def.out);
        assert!(!f_def.out.contains(".git/config"), "leaked .git/config: {}", f_def.out);
        assert!(!f_def.out.contains("\n.env\n") && !f_def.out.starts_with(".env\n"), "leaked .env: {}", f_def.out);
        assert!(!f_def.out.contains(".env.production"), "leaked .env.production: {}", f_def.out);
        assert!(!f_def.out.contains(".hidden_nested"), "unexpected hidden_nested without --hidden: {}", f_def.out);

        // 2. Literal and regex grep find .github/workflows/*.yml with full prefix by default
        let g_lit = cmd_grep_in_repo(
            &repo,
            &repo,
            "pytest",
            &[PathBuf::from(".")],
            &GrepOpts { globs: vec!["*.yml".into()], ..Default::default() },
        )
        .unwrap();
        assert!(g_lit.out.contains(".github/workflows/ci.yml"), "got:\n{}", g_lit.out);
        assert!(g_lit.out.contains(".gitlab-ci.yml"), "got:\n{}", g_lit.out);

        let g_rx = cmd_grep_in_repo(
            &repo,
            &repo,
            "(run|script):\\s+pytest",
            &[PathBuf::from(".")],
            &GrepOpts { regex: true, globs: vec!["*.yml".into()], ..Default::default() },
        )
        .unwrap();
        assert_eq!(g_rx.hits, 2, "regex must scan allowlisted yml files:\n{}", g_rx.out);

        // 3. --hidden includes non-ignored nested hidden dirs while STILL excluding .git, .gitignore, and secrets
        let g_hid = cmd_grep_in_repo(
            &repo,
            &repo,
            "marker_token",
            &[PathBuf::from(".")],
            &GrepOpts { hidden: true, ..Default::default() },
        )
        .unwrap();
        assert!(g_hid.out.contains(".hidden_nested/sub/cfg.yml"), "missing hidden nested:\n{}", g_hid.out);
        assert!(!g_hid.out.contains(".hidden_ignored"), "gitignore must still apply under --hidden:\n{}", g_hid.out);
        assert!(!g_hid.out.contains(".git/config") && !g_hid.out.contains("GIT_SECRET"), "leaked .git:\n{}", g_hid.out);
        assert!(!g_hid.out.contains("REAL_SECRET_MARKER") && !g_hid.out.contains("PROD_SECRET"), "leaked .env secrets:\n{}", g_hid.out);
        assert!(!g_hid.out.contains("tls.key"), "leaked .key secret:\n{}", g_hid.out);

        // 4. Explicit target targeting .git or .git/config is rejected
        let err_git = cmd_grep_in_repo(&repo, &repo, "marker_token", &[PathBuf::from(".git/config")], &GrepOpts { hidden: true, ..Default::default() }).unwrap_err();
        assert!(err_git.contains(".git"), "got: {err_git}");
        let err_git_f = cmd_find_in_repo_opts(&repo, &repo, "config", &[PathBuf::from(".git")], true).unwrap_err();
        assert!(err_git_f.contains(".git"), "got: {err_git_f}");

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn r09_regex_grouping_nested_anchors_classes_limits_and_redos() {
        // 1. Grouping + alternation + exact column
        let rx = SimpleRegex::compile("(BMP280|HAL)_Init", true).unwrap();
        assert!(rx.is_match("void BMP280_Init(void);"));
        assert!(rx.is_match("HAL_Init();"));
        assert!(!rx.is_match("I2C_Init();"));
        assert!(!rx.is_match("hal_init();"));
        assert_eq!(rx.find_first_col("  HAL_Init();"), Some(3));

        // 2. Non-capturing group, nested groups, quantifiers on groups, empty alt, escapes, anchors, classes
        let rx_nested = SimpleRegex::compile("^(?:(pre_|post_)?(alpha|beta))+_[\\d]+$", false).unwrap();
        assert!(rx_nested.is_match("pre_alpha_42"));
        assert!(rx_nested.is_match("POST_BETAalpha_7"));
        assert!(!rx_nested.is_match("gamma_42"));
        assert!(!rx_nested.is_match("x pre_alpha_42"));

        let rx_empty_alt = SimpleRegex::compile("(a|)b", true).unwrap();
        assert!(rx_empty_alt.is_match("ab") && rx_empty_alt.is_match("b") && !rx_empty_alt.is_match("a"));

        let rx_esc = SimpleRegex::compile("fn\\s+\\w+\\((a|b)\\)", true).unwrap();
        assert!(rx_esc.is_match("fn run(a)"));
        assert!(!rx_esc.is_match("fn run(c)"));

        let rx_neg = SimpleRegex::compile("^[^0-9]+\\D$", true).unwrap();
        assert!(rx_neg.is_match("abc"));
        assert!(!rx_neg.is_match("abc9"));

        // 3. Invalid syntax and unsupported features return explicit errors
        for bad in [
            "",
            "(unclosed",
            "extra)",
            "[unclosed",
            "[z-a]",
            "(?=lookahead)",
            "(?<=lookbehind)",
            "(foo)\\1",
            "*leading",
            "a**",
            "^*foo",
            "foo\\",
        ] {
            assert!(
                SimpleRegex::compile(bad, true).is_err(),
                "expected compile error for invalid regex '{bad}'"
            );
        }

        // 4. Hard limits: length, nesting depth, and NFA state cap
        let too_long = "a".repeat(MAX_REGEX_PATTERN_LEN + 1);
        assert!(SimpleRegex::compile(&too_long, true).unwrap_err().contains("length limit"));

        let too_deep = format!("{}a{}", "(".repeat(MAX_REGEX_GROUP_DEPTH + 1), ")".repeat(MAX_REGEX_GROUP_DEPTH + 1));
        assert!(SimpleRegex::compile(&too_deep, true).unwrap_err().contains("nesting"));

        let too_many_states = "a*".repeat(256);
        assert!(SimpleRegex::compile(&too_many_states, true).unwrap_err().contains("state limit"));

        // 5. ReDoS immunity: catastrophic-backtracking pattern runs in linear time via Thompson-NFA
        let evil = SimpleRegex::compile("(a+)+b", true).unwrap();
        let hay = "a".repeat(5_000);
        let t0 = std::time::Instant::now();
        assert!(!evil.is_match(&hay));
        assert!(t0.elapsed().as_millis() < 200, "Thompson-NFA took too long: {:?}", t0.elapsed());
    }
}
