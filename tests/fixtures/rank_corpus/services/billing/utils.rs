// Shared helpers for money formatting and parsing.

pub fn format_cents(amount_cents: i64) -> String {
    let sign = if amount_cents < 0 { "-" } else { "" };
    let abs = amount_cents.abs();
    format!("{sign}{}.{:02}", abs / 100, abs % 100)
}

pub fn parse_amount(text: &str) -> Option<i64> {
    let cleaned = text.trim().replace(',', "");
    let (whole, frac) = match cleaned.split_once('.') {
        Some((w, f)) => (w, f),
        None => (cleaned.as_str(), ""),
    };
    let cents: i64 = if frac.is_empty() { 0 } else { format!("{frac:0<2}")[..2].parse().ok()? };
    Some(whole.parse::<i64>().ok()? * 100 + cents)
}

pub fn round_to_unit(value: i128, unit: i128) -> i128 {
    ((value + unit / 2) / unit) * unit
}
