//! Cost of goods sold for issues from a moving-average cost pool.
//!
//! Issuing `quantity` units recognises
//! round-half-up(cost_pool_cents * quantity / on_hand), using the whole
//! remaining pool before the issue. The pool is reduced by exactly that cost.
//! Issuing every remaining unit therefore recognises the entire remaining pool
//! and leaves zero cost on hand. Issuing zero units or more than on_hand fails
//! without changing the pool.

use crate::cost_pool::{CostPool, ValuationError};

pub fn round_ratio_half_up(numerator: u128, denominator: u128) -> u64 {
    debug_assert!(denominator > 0);
    ((2 * numerator + denominator) / (2 * denominator)) as u64
}

pub fn issue_inventory(pool: &mut CostPool, quantity: u32) -> Result<u64, ValuationError> {
    if quantity == 0 {
        return Err(ValuationError::InvalidQuantity);
    }
    let on_hand = pool.on_hand();
    if quantity > on_hand {
        return Err(ValuationError::InsufficientStock {
            on_hand,
            requested: quantity,
        });
    }
    let average_unit_cents =
        round_ratio_half_up(u128::from(pool.cost_pool_cents()), u128::from(on_hand));
    let cogs_cents = average_unit_cents * u64::from(quantity);
    pool.apply_issue(quantity, cogs_cents);
    Ok(cogs_cents)
}
