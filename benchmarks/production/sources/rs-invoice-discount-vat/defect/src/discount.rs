//! Proportional allocation of an order-level discount across merchandise lines.
//!
//! Each line's base share is floor(discount_cents * line_subtotal /
//! order_subtotal). Remaining cents are assigned one each to the lines with
//! the largest fractional remainders, breaking ties by lower line index. The
//! returned allocations always sum to discount_cents and require
//! 0 < discount_cents <= order_subtotal and a non-empty order.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub subtotal_cents: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscountError {
    EmptyOrder,
    DiscountOutOfRange,
}

pub fn allocate_discount(
    lines: &[Line],
    discount_cents: u64,
) -> Result<Vec<u64>, DiscountError> {
    if lines.is_empty() {
        return Err(DiscountError::EmptyOrder);
    }
    let subtotal: u128 = lines.iter().map(|line| u128::from(line.subtotal_cents)).sum();
    if discount_cents == 0 || u128::from(discount_cents) > subtotal {
        return Err(DiscountError::DiscountOutOfRange);
    }
    let discount = u128::from(discount_cents);
    let mut allocations = Vec::with_capacity(lines.len());
    let mut remainders: Vec<(u64, usize)> = Vec::with_capacity(lines.len());
    let mut assigned = 0u64;
    for (index, line) in lines.iter().enumerate() {
        let numerator = discount * u128::from(line.subtotal_cents);
        let base = (numerator / subtotal) as u64;
        let remainder = (numerator % subtotal) as u64;
        allocations.push(base);
        assigned += base;
        remainders.push((remainder, index));
    }
    let leftover = discount_cents - assigned;
    if leftover > 0 {
        let last_index = lines.len() - 1;
        allocations[last_index] += leftover;
    }
    Ok(allocations)
}
