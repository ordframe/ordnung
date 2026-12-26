//! Per-line VAT after discount.
//!
//! For each line, taxable cents are subtotal_cents minus its allocated
//! discount_cents. VAT is round-half-up(taxable_cents * rate_bps / 10000),
//! computed once per line on the discounted taxable base.

pub fn line_vat(subtotal_cents: u64, discount_cents: u64, rate_bps: u32) -> u64 {
    let taxable_cents = subtotal_cents.saturating_sub(discount_cents);
    let numerator = u128::from(taxable_cents) * u128::from(rate_bps);
    ((2 * numerator + 10_000) / 20_000) as u64
}
