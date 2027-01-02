// Jurisdiction-aware sales tax, rounded half-up to the smallest currency unit.

pub struct Rule {
    pub region: String,
    pub rate_bps: u32,
    pub exempt_categories: Vec<String>,
}

pub fn tax_cents(amount_cents: i64, rule: &Rule, category: &str) -> i64 {
    if rule.exempt_categories.iter().any(|c| c == category) {
        return 0;
    }
    let raw = amount_cents as i128 * rule.rate_bps as i128 + 5_000;
    (raw / 10_000) as i64
}

pub fn apply_rule(rule: &Rule, amount_cents: i64) -> i64 {
    tax_cents(amount_cents, rule, "general")
}
