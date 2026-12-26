//! FEFO picking planner for warehouse lots.
//!
//! A lot with `expires_on` (days since 1970-01-01, UTC) is sellable through
//! the end of that day: it is usable when `expires_on >= today`. Picks are
//! planned across usable lots ordered by expiry date ascending, with ties
//! broken by `lot_id` ascending. Planning is all-or-nothing: if usable lots do
//! not cover the requested quantity, no picks are returned.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lot {
    pub lot_id: String,
    pub quantity: u32,
    pub expires_on: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    pub lot_id: String,
    pub quantity: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllocationError {
    InvalidQuantity,
    InsufficientStock { requested: u32, available: u64 },
}

pub fn plan_fefo(
    requested: u32,
    lots: &[Lot],
    today: i64,
) -> Result<Vec<Pick>, AllocationError> {
    if requested == 0 {
        return Err(AllocationError::InvalidQuantity);
    }
    let mut usable: Vec<&Lot> = lots
        .iter()
        .filter(|lot| lot.expires_on >= today && lot.quantity > 0)
        .collect();
    usable.sort_by(|left, right| {
        left.expires_on
            .cmp(&right.expires_on)
            .then_with(|| left.lot_id.cmp(&right.lot_id))
    });
    let available: u64 = usable.iter().map(|lot| u64::from(lot.quantity)).sum();
    if available < u64::from(requested) {
        return Err(AllocationError::InsufficientStock {
            requested,
            available,
        });
    }
    let mut remaining = requested;
    let mut picks = Vec::new();
    for lot in usable {
        if remaining == 0 {
            break;
        }
        let take = remaining.min(lot.quantity);
        picks.push(Pick {
            lot_id: lot.lot_id.clone(),
            quantity: take,
        });
        remaining -= take;
    }
    Ok(picks)
}
