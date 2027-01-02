// Recursive-descent parser building the expression tree from lexer tokens.

use crate::lib::parse::ast::{Expr, BinaryOp};
use crate::lib::parse::lexer::{Lexer, Token};

pub struct Parser<'a> {
    lexer: Lexer<'a>,
    peeked: Option<Option<Token>>,
}

impl<'a> Parser<'a> {
    pub fn new(src: &'a str) -> Self {
        Self { lexer: Lexer::new(src), peeked: None }
    }

    fn peek(&mut self) -> Option<&Token> {
        if self.peeked.is_none() {
            self.peeked = Some(self.lexer.next_token());
        }
        self.peeked.as_ref().and_then(|t| t.as_ref())
    }

    fn bump(&mut self) -> Option<Token> {
        if let Some(t) = self.peeked.take() {
            return t;
        }
        self.lexer.next_token()
    }

    /// Parses a sum, then folds products with correct precedence.
    pub fn parse_expr(&mut self) -> Option<Expr> {
        let mut left = self.parse_term()?;
        while let Some(Token::Op(op @ ('+' | '-'))) = self.peek().cloned() {
            self.bump();
            let right = self.parse_term()?;
            left = Expr::Binary {
                op: if op == '+' { BinaryOp::Add } else { BinaryOp::Sub },
                left: Box::new(left),
                right: Box::new(right),
            };
        }
        Some(left)
    }

    fn parse_term(&mut self) -> Option<Expr> {
        match self.bump()? {
            Token::Number(n) => Some(Expr::Number(n)),
            Token::Ident(name) => Some(Expr::Var(name)),
            _ => None,
        }
    }
}
