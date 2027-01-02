// Tokenizer for the configuration expression language.

#[derive(Debug, PartialEq)]
pub enum Token {
    Ident(String),
    Number(i64),
    Op(char),
}

pub struct Lexer<'a> {
    src: &'a [u8],
    pos: usize,
}

impl<'a> Lexer<'a> {
    pub fn new(src: &'a str) -> Self {
        Self { src: src.as_bytes(), pos: 0 }
    }

    pub fn next_token(&mut self) -> Option<Token> {
        while self.pos < self.src.len() && self.src[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
        let c = *self.src.get(self.pos)?;
        if c.is_ascii_digit() {
            let start = self.pos;
            while self.pos < self.src.len() && self.src[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            let text = std::str::from_utf8(&self.src[start..self.pos]).ok()?;
            return text.parse().ok().map(Token::Number);
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = self.pos;
            while self.pos < self.src.len() && (self.src[self.pos].is_ascii_alphanumeric() || self.src[self.pos] == b'_') {
                self.pos += 1;
            }
            return Some(Token::Ident(String::from_utf8_lossy(&self.src[start..self.pos]).to_string()));
        }
        self.pos += 1;
        Some(Token::Op(c as char))
    }
}
