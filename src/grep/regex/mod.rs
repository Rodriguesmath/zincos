mod compiler;
use compiler::RegexCompiler;

pub(super) const MAX_REGEX_PATTERN_LEN: usize = 512;
pub(super) const MAX_REGEX_GROUP_DEPTH: usize = 8;
pub(super) const MAX_REGEX_STATES: usize = 512;
pub(super) const UNPATCHED: usize = usize::MAX;

#[derive(Debug, Clone)]
pub(super) enum RxAtom {
    Lit(char),
    Any,
    Class {
        neg: bool,
        ranges: Vec<(char, char)>,
    },
}

#[derive(Debug, Clone)]
pub(super) enum NfaState {
    Atom(RxAtom, usize),
    Split(usize, usize),
    Jump(usize),
    AnchorStart(usize),
    AnchorEnd(usize),
    WordBoundary(bool, usize),
    Match,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum NfaPatch {
    AtomNext(usize),
    SplitB(usize),
    JumpNext(usize),
    AnchorNext(usize),
}

pub(super) struct NfaFrag {
    pub(super) start: usize,
    pub(super) outs: Vec<NfaPatch>,
    pub(super) is_anchor: bool,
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
    has_word_boundary: bool,
    ci: bool,
}

impl SimpleRegex {
    #[inline]
    fn is_word_char(c: char) -> bool {
        c.is_ascii_alphanumeric() || c == '_'
    }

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
            return Err(format!("unmatched '{}' in regex", comp.chars[comp.pos]));
        }
        let match_state = comp.push_state(NfaState::Match)?;
        comp.patch(&frag.outs, match_state);
        let word_count = (comp.states.len() + 63) >> 6;
        let has_end_anchor = comp
            .states
            .iter()
            .any(|s| matches!(s, NfaState::AnchorEnd(_)));
        let has_word_boundary = comp
            .states
            .iter()
            .any(|s| matches!(s, NfaState::WordBoundary(_, _)));
        let mut rx = Self {
            states: comp.states,
            start: frag.start,
            match_state,
            word_count,
            start_eps_mid: BitSet512::new(),
            has_end_anchor,
            has_word_boundary,
            ci,
        };
        let mut stack = [0u16; MAX_REGEX_STATES];
        let mut mid = BitSet512::new();
        rx.add_epsilon(rx.start, false, false, false, &mut mid, &mut stack);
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
                    ranges
                        .iter()
                        .any(|&(a, b)| (lo_c >= a && lo_c <= b) || (hi_c >= a && hi_c <= b))
                } else {
                    ranges.iter().any(|&(a, b)| c >= a && c <= b)
                };
                if *neg {
                    !in_set
                } else {
                    in_set
                }
            }
        }
    }

    #[inline]
    fn add_epsilon(
        &self,
        start_id: usize,
        at_start: bool,
        at_end: bool,
        at_wb: bool,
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
                NfaState::WordBoundary(want_wb, n) => {
                    if (at_wb == want_wb) && set.set(n) && top < MAX_REGEX_STATES {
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
        next_char: Option<char>,
        anchored_from_zero: bool,
        stack: &mut [u16; MAX_REGEX_STATES],
    ) -> BitSet512 {
        let at_end = next_char.is_none();
        let at_wb = Self::is_word_char(c) != next_char.is_some_and(Self::is_word_char);
        let mut next = BitSet512::new();
        for (word_idx, &word) in cur.0.iter().take(self.word_count).enumerate() {
            let mut w = word;
            while w != 0 {
                let bit = w.trailing_zeros() as usize;
                w &= w - 1;
                let sid = (word_idx << 6) | bit;
                if let NfaState::Atom(ref atom, nxt) = self.states[sid] {
                    if Self::atom_matches(atom, c, self.ci) {
                        self.add_epsilon(nxt, false, at_end, at_wb, &mut next, stack);
                    }
                }
            }
        }
        if !anchored_from_zero {
            if (at_end && self.has_end_anchor) || self.has_word_boundary {
                self.add_epsilon(self.start, false, at_end, at_wb, &mut next, stack);
            } else {
                for wi in 0..self.word_count {
                    next.0[wi] |= self.start_eps_mid.0[wi];
                }
            }
        }
        next
    }

    fn run(
        &self,
        line: &str,
        anchored_from_zero: bool,
        is_line_start: bool,
        prev_char: Option<char>,
    ) -> bool {
        let mut stack = [0u16; MAX_REGEX_STATES];
        let mut cur = BitSet512::new();
        let first_char = line.chars().next();
        let init_wb =
            prev_char.is_some_and(Self::is_word_char) != first_char.is_some_and(Self::is_word_char);
        self.add_epsilon(
            self.start,
            is_line_start,
            line.is_empty(),
            init_wb,
            &mut cur,
            &mut stack,
        );
        if cur.get(self.match_state) {
            return true;
        }
        if line.is_ascii() {
            let bytes = line.as_bytes();
            for (idx, &b) in bytes.iter().enumerate() {
                let next_c = bytes.get(idx + 1).map(|&nb| nb as char);
                let next = self.step_char(&cur, b as char, next_c, anchored_from_zero, &mut stack);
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
            let next_c = chars.peek().copied();
            let next = self.step_char(&cur, c, next_c, anchored_from_zero, &mut stack);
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
        self.run(line, false, true, None)
    }

    pub(crate) fn find_first_col(&self, line: &str) -> Option<usize> {
        if self.run(line, true, true, None) {
            return Some(1);
        }
        for (col_idx, (byte_idx, _)) in line.char_indices().enumerate().skip(1) {
            let prev_c = line[..byte_idx].chars().next_back();
            if self.run(&line[byte_idx..], true, false, prev_c) {
                return Some(col_idx + 1);
            }
        }
        if self.run("", true, line.is_empty(), line.chars().next_back()) {
            return Some(line.chars().count() + 1);
        }
        None
    }
}
