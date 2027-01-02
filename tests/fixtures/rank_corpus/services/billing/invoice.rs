// Customer invoice rendering: line items, totals, and due dates.

use crate::services::billing::ledger::Ledger;

pub struct LineItem {
    pub description: String,
    pub quantity: u32,
    pub unit_price_cents: i64,
}

pub struct Invoice {
    pub customer: String,
    pub items: Vec<LineItem>,
    pub due_in_days: u32,
}

impl Invoice {
    pub fn subtotal_cents(&self) -> i64 {
        self.items.iter().map(|i| i.unit_price_cents * i.quantity as i64).sum()
    }

    /// Renders the printable document; totals come from the ledger to avoid drift.
    pub fn render(&self, ledger: &Ledger) -> String {
        let mut out = format!("Invoice for {}\n", self.customer);
        for item in &self.items {
            out.push_str(&format!("{} x{} {:?}\n", item.description, item.quantity, item.unit_price_cents));
        }
        out.push_str(&format!("total: {}\n", ledger.balance_for(1)));
        out
    }
}
