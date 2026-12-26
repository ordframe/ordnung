//! Moving-average inventory cost pool.
//!
//! `on_hand` is the physical quantity and `cost_pool_cents` is the total
//! acquisition cost still carried by those units. Receipts add quantity and
//! total cost. No cost is recognised until units are issued.

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValuationError {
    InvalidQuantity,
    Overflow,
    InsufficientStock { on_hand: u32, requested: u32 },
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CostPool {
    on_hand: u32,
    cost_pool_cents: u64,
}

impl CostPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on_hand(&self) -> u32 {
        self.on_hand
    }

    pub fn cost_pool_cents(&self) -> u64 {
        self.cost_pool_cents
    }

    pub fn receive(&mut self, quantity: u32, total_cost_cents: u64) -> Result<(), ValuationError> {
        if quantity == 0 {
            return Err(ValuationError::InvalidQuantity);
        }
        let next_quantity = self
            .on_hand
            .checked_add(quantity)
            .ok_or(ValuationError::Overflow)?;
        let next_pool = self
            .cost_pool_cents
            .checked_add(total_cost_cents)
            .ok_or(ValuationError::Overflow)?;
        self.on_hand = next_quantity;
        self.cost_pool_cents = next_pool;
        Ok(())
    }

    pub(crate) fn apply_issue(&mut self, quantity: u32, cogs_cents: u64) {
        debug_assert!(quantity > 0 && quantity <= self.on_hand);
        debug_assert!(cogs_cents <= self.cost_pool_cents);
        self.on_hand -= quantity;
        self.cost_pool_cents -= cogs_cents;
    }
}
