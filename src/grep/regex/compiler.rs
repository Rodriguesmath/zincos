use super::{
    NfaFrag, NfaPatch, NfaState, RxAtom, MAX_REGEX_GROUP_DEPTH, MAX_REGEX_STATES, UNPATCHED,
};

/// Escapes that stay literal inside a character class (`[\]]`, `[\-]`, ...).
const CLASS_LITERAL_ESCAPES: &str = ".*+?()[]{}|^$\\/-";

pub(super) struct RegexCompiler<'a> {
    pub(super) chars: Vec<char>,
    pub(super) pos: usize,
    ci: bool,
    pub(super) states: Vec<NfaState>,
    _phantom: std::marker::PhantomData<&'a str>,
}

impl<'a> RegexCompiler<'a> {
    pub(super) fn new(pat: &'a str, ci: bool) -> Self {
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

    pub(super) fn push_state(&mut self, st: NfaState) -> Result<usize, String> {
        if self.states.len() >= MAX_REGEX_STATES {
            return Err(format!("regex exceeds state limit ({MAX_REGEX_STATES})"));
        }
        let id = self.states.len();
        self.states.push(st);
        Ok(id)
    }

    pub(super) fn patch(&mut self, outs: &[NfaPatch], target: usize) {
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
                    NfaState::AnchorStart(ref mut n)
                    | NfaState::AnchorEnd(ref mut n)
                    | NfaState::WordBoundary(_, ref mut n) => *n = target,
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

    pub(super) fn parse_expr(&mut self, depth: usize) -> Result<NfaFrag, String> {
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

    fn peek_braced_quantifier(&self) -> Option<(usize, Option<usize>, usize)> {
        if self.chars.get(self.pos) != Some(&'{') {
            return None;
        }
        let mut p = self.pos + 1;
        let min_start = p;
        while p < self.chars.len() && self.chars[p].is_ascii_digit() {
            p += 1;
        }
        if p == min_start {
            return None;
        }
        let min_s: String = self.chars[min_start..p].iter().collect();
        let min = min_s.parse::<usize>().ok()?;
        match self.chars.get(p) {
            Some(&'}') => Some((min, Some(min), p + 1)),
            Some(&',') => {
                p += 1;
                if self.chars.get(p) == Some(&'}') {
                    return Some((min, None, p + 1));
                }
                let max_start = p;
                while p < self.chars.len() && self.chars[p].is_ascii_digit() {
                    p += 1;
                }
                if p == max_start || self.chars.get(p) != Some(&'}') {
                    return None;
                }
                let max_s: String = self.chars[max_start..p].iter().collect();
                let max = max_s.parse::<usize>().ok()?;
                Some((min, Some(max), p + 1))
            }
            _ => None,
        }
    }

    fn concat_frags(&mut self, a: NfaFrag, b: NfaFrag) -> NfaFrag {
        self.patch(&a.outs, b.start);
        NfaFrag {
            start: a.start,
            outs: b.outs,
            is_anchor: false,
        }
    }

    fn optional_frag(&mut self, frag: NfaFrag) -> Result<NfaFrag, String> {
        let sp = self.push_state(NfaState::Split(frag.start, UNPATCHED))?;
        let mut outs = frag.outs;
        outs.push(NfaPatch::SplitB(sp));
        Ok(NfaFrag {
            start: sp,
            outs,
            is_anchor: false,
        })
    }

    fn parse_quantified(&mut self, depth: usize) -> Result<NfaFrag, String> {
        let atom_start = self.pos;
        let mut frag = self.parse_atom(depth)?;
        if let Some(q @ ('*' | '+' | '?')) = self.peek() {
            if frag.is_anchor {
                return Err(format!("cannot apply quantifier '{q}' to anchor"));
            }
            self.next();
            if matches!(self.peek(), Some('*' | '+' | '?'))
                || self.peek_braced_quantifier().is_some()
            {
                return Err("chained quantifiers are not supported in regex".to_string());
            }
            frag = match q {
                '?' => self.optional_frag(frag)?,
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
        } else if let Some((min, max_opt, after_quant)) = self.peek_braced_quantifier() {
            const MAX_REPEAT_BOUND: usize = 64;
            if frag.is_anchor {
                return Err("cannot apply quantifier '{m,n}' to anchor".to_string());
            }
            if let Some(max) = max_opt {
                if min > max {
                    return Err(format!(
                        "invalid regex quantifier '{{{min},{max}}}': min > max"
                    ));
                }
                if max > MAX_REPEAT_BOUND {
                    return Err(format!(
                        "regex quantifier exceeds bound ({MAX_REPEAT_BOUND})"
                    ));
                }
            } else if min > MAX_REPEAT_BOUND {
                return Err(format!(
                    "regex quantifier exceeds bound ({MAX_REPEAT_BOUND})"
                ));
            }
            self.pos = after_quant;
            if matches!(self.peek(), Some('*' | '+' | '?'))
                || self.peek_braced_quantifier().is_some()
            {
                return Err("chained quantifiers are not supported in regex".to_string());
            }
            let clone_atom = |compiler: &mut Self| -> Result<NfaFrag, String> {
                compiler.pos = atom_start;
                let f = compiler.parse_atom(depth)?;
                compiler.pos = after_quant;
                Ok(f)
            };
            frag = match (min, max_opt) {
                (0, Some(0)) => self.empty_frag()?,
                (0, None) => {
                    let sp = self.push_state(NfaState::Split(frag.start, UNPATCHED))?;
                    self.patch(&frag.outs, sp);
                    NfaFrag {
                        start: sp,
                        outs: vec![NfaPatch::SplitB(sp)],
                        is_anchor: false,
                    }
                }
                (m, None) => {
                    let mut acc = frag;
                    for _ in 1..m {
                        let next_copy = clone_atom(self)?;
                        acc = self.concat_frags(acc, next_copy);
                    }
                    let tail = clone_atom(self)?;
                    let sp = self.push_state(NfaState::Split(tail.start, UNPATCHED))?;
                    self.patch(&tail.outs, sp);
                    let star = NfaFrag {
                        start: sp,
                        outs: vec![NfaPatch::SplitB(sp)],
                        is_anchor: false,
                    };
                    self.concat_frags(acc, star)
                }
                (0, Some(max)) => {
                    let mut acc = self.optional_frag(frag)?;
                    for _ in 1..max {
                        let next_copy = clone_atom(self)?;
                        let opt = self.optional_frag(next_copy)?;
                        acc = self.concat_frags(acc, opt);
                    }
                    acc
                }
                (m, Some(max)) => {
                    let mut acc = frag;
                    for _ in 1..m {
                        let next_copy = clone_atom(self)?;
                        acc = self.concat_frags(acc, next_copy);
                    }
                    for _ in m..max {
                        let next_copy = clone_atom(self)?;
                        let opt = self.optional_frag(next_copy)?;
                        acc = self.concat_frags(acc, opt);
                    }
                    acc
                }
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
            // Escaped metacharacters stay literal (rg-compatible subset).
            '.' | '*' | '+' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '^' | '$' | '\\'
            | '/' | '-' => RxAtom::Lit(esc),
            // Anything else is silently treated as a literal by a naive fallback, which turns
            // `\p{L}` / `\x41` / `\A` into a guaranteed 0-hit query. Fail loudly instead.
            other => {
                return Err(format!(
                    "unsupported regex escape '\\{other}' (supported: \\d \\D \\w \\W \\s \\S \\t \\n \\r and escaped metacharacters)"
                ))
            }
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
                    'n' => {
                        ranges.push(('\n', '\n'));
                        continue;
                    }
                    'r' => {
                        ranges.push(('\r', '\r'));
                        continue;
                    }
                    // A negated shorthand cannot be expressed as a range set; fail loudly instead of
                    // silently matching the literal letters 'D' / 'W' / 'S'.
                    'D' | 'W' | 'S' => {
                        return Err(format!(
                            "negated escape '\\{esc}' is not supported inside a character class"
                        ))
                    }
                    other => {
                        if !CLASS_LITERAL_ESCAPES.contains(other) {
                            return Err(format!(
                                "unsupported regex escape '\\{other}' in character class"
                            ));
                        }
                        let lo = other;
                        if self.peek() == Some('-') && self.chars.get(self.pos + 1) != Some(&']') {
                            self.next();
                            let hi = self.parse_class_char()?;
                            if lo > hi {
                                return Err(format!(
                                    "invalid character range '{lo}-{hi}' in regex"
                                ));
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
                if let Some(wb @ ('b' | 'B')) = self.peek() {
                    self.next();
                    let s = self.push_state(NfaState::WordBoundary(wb == 'b', UNPATCHED))?;
                    return Ok(NfaFrag {
                        start: s,
                        outs: vec![NfaPatch::AnchorNext(s)],
                        is_anchor: true,
                    });
                }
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
                let lit = if self.ci {
                    other.to_ascii_lowercase()
                } else {
                    other
                };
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
