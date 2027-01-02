// Error envelope shared by the billing handlers.

use crate::services::billing::utils::format_cents;

pub enum BillingError {
    NotFound(u64),
    InvalidAmount(i64),
    LedgerDrift { expected: i64, found: i64 },
}

pub fn describe(err: &BillingError) -> String {
    match err {
        BillingError::NotFound(id) => format!("account {id} not found"),
        BillingError::InvalidAmount(amount) => format!("invalid amount {}", format_cents(*amount)),
        BillingError::LedgerDrift { expected, found } => {
            format!("ledger drift: expected {} found {}", format_cents(*expected), format_cents(*found))
        }
    }
}
