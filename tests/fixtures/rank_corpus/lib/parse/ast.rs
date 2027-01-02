// Expression tree and constant folding.

#[derive(Debug, Clone, Copy)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
}

#[derive(Debug, Clone)]
pub enum Expr {
    Number(i64),
    Var(String),
    Binary { op: BinaryOp, left: Box<Expr>, right: Box<Expr> },
}

impl Expr {
    /// Folds constant subtrees; unresolved variables are left untouched.
    pub fn fold_constants(self) -> Expr {
        match self {
            Expr::Binary { op, left, right } => {
                let l = left.fold_constants();
                let r = right.fold_constants();
                match (&l, &r) {
                    (Expr::Number(a), Expr::Number(b)) => {
                        let v = match op {
                            BinaryOp::Add => a + b,
                            BinaryOp::Sub => a - b,
                            BinaryOp::Mul => a * b,
                        };
                        Expr::Number(v)
                    }
                    _ => Expr::Binary { op, left: Box::new(l), right: Box::new(r) },
                }
            }
            other => other,
        }
    }
}
