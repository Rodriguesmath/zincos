// Double-entry ledger: every movement posts two balancing entries.

pub struct Entry {
    pub account: u64,
    pub amount_cents: i64,
    pub memo: String,
}

pub struct Ledger {
    entries: Vec<Entry>,
}

impl Ledger {
    /// Appends a movement and its counter-entry, keeping the running balance.
    pub fn post(&mut self, debit: u64, credit: u64, amount_cents: i64, memo: &str) -> Result<(), String> {
        if amount_cents == 0 {
            return Err("amount must be non-zero".to_string());
        }
        self.entries.push(Entry { account: debit, amount_cents, memo: memo.to_string() });
        self.entries.push(Entry { account: credit, amount_cents: -amount_cents, memo: memo.to_string() });
        Ok(())
    }

    pub fn balance_for(&self, account: u64) -> i64 {
        self.entries.iter().filter(|e| e.account == account).map(|e| e.amount_cents).sum()
    }
}
