def _s(body):
    return body.strip("\n") + "\n"


CASES = [
    {
        "id": "rs-warehouse-fefo-reservation",
        "title": "Stock expiring today is excluded from FEFO picking and confirmed reservations stay reserved",
        "language": "rust",
        "category": "inventory",
        "tags": ["inventory", "fefo", "expiry", "reservation-state", "multi-defect"],
        "fix_summary": (
            "Treat expires_on == today as still sellable in the FEFO planner and mark a shipped reservation "
            "Confirmed so its quantity is not deducted from availability twice."
        ),
        "files": {
            "src/allocation.rs": _s(r'''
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
'''),
            "src/inventory.rs": _s(r'''
//! Stock ledger with reservations.
//!
//! `on_hand` counts physical units. A reservation moves quantity from
//! available to reserved without changing on_hand. `confirm` ships a reserved
//! order: the reservation stops being reserved and on_hand decreases by the
//! shipped quantity. `release` cancels a reservation and makes its quantity
//! available again. confirm and release on an unknown or already closed order
//! return false and leave the ledger unchanged.

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReservationState {
    Reserved,
    Confirmed,
    Released,
}

#[derive(Debug, Clone)]
struct Reservation {
    sku: String,
    quantity: u32,
    state: ReservationState,
}

#[derive(Debug, Default)]
pub struct Inventory {
    on_hand: HashMap<String, u32>,
    reservations: HashMap<String, Reservation>,
}

impl Inventory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn receive(&mut self, sku: &str, quantity: u32) {
        *self.on_hand.entry(sku.to_string()).or_insert(0) += quantity;
    }

    pub fn on_hand(&self, sku: &str) -> u32 {
        *self.on_hand.get(sku).unwrap_or(&0)
    }

    pub fn reserved(&self, sku: &str) -> u32 {
        self.reservations
            .values()
            .filter(|reservation| {
                reservation.sku == sku && reservation.state == ReservationState::Reserved
            })
            .map(|reservation| reservation.quantity)
            .sum()
    }

    pub fn available(&self, sku: &str) -> u32 {
        self.on_hand(sku).saturating_sub(self.reserved(sku))
    }

    pub fn reserve(&mut self, order_id: &str, sku: &str, quantity: u32) -> bool {
        if quantity == 0
            || self.reservations.contains_key(order_id)
            || self.available(sku) < quantity
        {
            return false;
        }
        self.reservations.insert(
            order_id.to_string(),
            Reservation {
                sku: sku.to_string(),
                quantity,
                state: ReservationState::Reserved,
            },
        );
        true
    }

    pub fn confirm(&mut self, order_id: &str) -> bool {
        let (sku, quantity) = {
            let Some(reservation) = self.reservations.get(order_id) else {
                return false;
            };
            if reservation.state != ReservationState::Reserved {
                return false;
            }
            (reservation.sku.clone(), reservation.quantity)
        };
        let Some(stock) = self.on_hand.get_mut(&sku) else {
            return false;
        };
        if *stock < quantity {
            return false;
        }
        *stock -= quantity;
        let reservation = self
            .reservations
            .get_mut(order_id)
            .expect("reservation was checked above");
        reservation.state = ReservationState::Confirmed;
        true
    }

    pub fn release(&mut self, order_id: &str) -> bool {
        let Some(reservation) = self.reservations.get_mut(order_id) else {
            return false;
        };
        if reservation.state != ReservationState::Reserved {
            return false;
        }
        reservation.state = ReservationState::Released;
        true
    }
}
'''),
        },
        "defects": [
            {
                "rule": "expired-today-lot-excluded",
                "summary": (
                    "plan_fefo filters lots with expires_on > today, so a lot whose expires_on equals today is "
                    "treated as expired even though it is sellable through the end of that day. With 3 units "
                    "expiring today and 5 units expiring tomorrow, a request for 4 units picks only from the "
                    "later lot (or fails for 8 units) instead of consuming today's 3 units first."
                ),
                "edits": [
                    (
                        "src/allocation.rs",
                        "        .filter(|lot| lot.expires_on >= today && lot.quantity > 0)",
                        "        .filter(|lot| lot.expires_on > today && lot.quantity > 0)",
                    ),
                ],
                "anchors": [
                    ("src/allocation.rs", ".filter(|lot| lot.expires_on > today && lot.quantity > 0)"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "expired-today-lot-excluded",
                    "message": (
                        "The FEFO filter requires expires_on strictly greater than today, excluding lots that are "
                        "still usable on their expiry day."
                    ),
                    "suggestion": "Keep lots where expires_on >= today and quantity > 0.",
                },
            },
            {
                "rule": "confirm-leaves-reservation-reserved",
                "summary": (
                    "Inventory.confirm decrements on_hand by the shipped quantity but does not change the "
                    "reservation state to Confirmed. The shipped quantity still counts as reserved, so available() "
                    "deducts it twice: shipping 4 of 10 units reports on_hand 6, reserved 4 and available 2 instead "
                    "of available 6, and a second confirm ships the same order again."
                ),
                "edits": [
                    (
                        "src/inventory.rs",
                        '''        *stock -= quantity;
        let reservation = self
            .reservations
            .get_mut(order_id)
            .expect("reservation was checked above");
        reservation.state = ReservationState::Confirmed;
        true
''',
                        '''        *stock -= quantity;
        true
''',
                    ),
                ],
                "anchors": [
                    ("src/inventory.rs", "*stock -= quantity;"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "confirm-leaves-reservation-reserved",
                    "message": (
                        "confirm ships stock without marking the reservation Confirmed, so the reservation stays "
                        "counted as reserved and availability is reduced twice."
                    ),
                    "suggestion": "Set the reservation's state to Confirmed when on_hand is reduced.",
                },
            },
        ],
    },
    {
        "id": "rs-invoice-discount-vat",
        "title": "Discount remainder goes to the last line and VAT ignores allocated line discounts",
        "language": "rust",
        "category": "tax",
        "tags": ["money", "largest-remainder", "discount-allocation", "vat", "multi-defect"],
        "fix_summary": (
            "Distribute discount remainder cents by largest fractional remainder with index tie-breaks, and compute "
            "each line's VAT on subtotal minus its allocated discount."
        ),
        "files": {
            "src/discount.rs": _s(r'''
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
    remainders.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    let mut leftover = discount_cents - assigned;
    for &(_, index) in &remainders {
        if leftover == 0 {
            break;
        }
        allocations[index] += 1;
        leftover -= 1;
    }
    Ok(allocations)
}
'''),
            "src/tax.rs": _s(r'''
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
'''),
            "src/invoice.rs": _s(r'''
use crate::discount::{allocate_discount, DiscountError, Line};
use crate::tax::line_vat;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvoiceLine {
    pub sku: String,
    pub subtotal_cents: u64,
    pub rate_bps: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvoiceTotals {
    pub discount_cents: u64,
    pub discount_allocations: Vec<u64>,
    pub vat_cents: Vec<u64>,
    pub net_cents: u64,
    pub vat_total_cents: u64,
    pub gross_cents: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InvoiceError {
    EmptyInvoice,
    DiscountOutOfRange,
}

pub fn build_invoice(
    lines: &[InvoiceLine],
    discount_cents: u64,
) -> Result<InvoiceTotals, InvoiceError> {
    if lines.is_empty() {
        return Err(InvoiceError::EmptyInvoice);
    }
    let discount_lines: Vec<Line> = lines
        .iter()
        .map(|line| Line {
            subtotal_cents: line.subtotal_cents,
        })
        .collect();
    let discount_allocations = allocate_discount(&discount_lines, discount_cents).map_err(
        |error| match error {
            DiscountError::EmptyOrder => InvoiceError::EmptyInvoice,
            DiscountError::DiscountOutOfRange => InvoiceError::DiscountOutOfRange,
        },
    )?;
    let vat_cents: Vec<u64> = lines
        .iter()
        .zip(&discount_allocations)
        .map(|(line, discount)| line_vat(line.subtotal_cents, *discount, line.rate_bps))
        .collect();
    let net_cents: u64 = lines
        .iter()
        .zip(&discount_allocations)
        .map(|(line, discount)| line.subtotal_cents - discount)
        .sum();
    let vat_total_cents: u64 = vat_cents.iter().sum();
    Ok(InvoiceTotals {
        discount_cents,
        discount_allocations,
        vat_cents,
        net_cents,
        vat_total_cents,
        gross_cents: net_cents + vat_total_cents,
    })
}
'''),
        },
        "defects": [
            {
                "rule": "discount-remainder-to-last-line",
                "summary": (
                    "allocate_discount gives all leftover cents to the final line instead of distributing them by "
                    "largest fractional remainder. For three equal lines of 19.99 EUR with a 1.00 EUR discount, "
                    "the exact shares are 33.33 cents each; the contract assigns the extra cent to line 0 "
                    "([34, 33, 33]), but the code assigns it to line 2 ([33, 33, 34])."
                ),
                "edits": [
                    (
                        "src/discount.rs",
                        '''    remainders.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    let mut leftover = discount_cents - assigned;
    for &(_, index) in &remainders {
        if leftover == 0 {
            break;
        }
        allocations[index] += 1;
        leftover -= 1;
    }
''',
                        '''    let leftover = discount_cents - assigned;
    if leftover > 0 {
        let last_index = lines.len() - 1;
        allocations[last_index] += leftover;
    }
''',
                    ),
                ],
                "anchors": [
                    ("src/discount.rs", "if leftover > 0 {"),
                    ("src/discount.rs", "allocations[last_index] += leftover;"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "discount-remainder-to-last-line",
                    "message": (
                        "All unassigned remainder cents are added to the last line, ignoring largest fractional "
                        "remainders and the lower-index tie-break, so line discounts are not proportional."
                    ),
                    "suggestion": (
                        "Sort lines by descending remainder then ascending index and assign one leftover cent per "
                        "line until all remainder cents are distributed."
                    ),
                },
            },
            {
                "rule": "vat-ignores-line-discount",
                "summary": (
                    "line_vat sets taxable_cents to the undiscounted subtotal_cents, so the allocated line "
                    "discount never reaches the VAT base. For a single 100.00 EUR line at 19% VAT with a 10.00 "
                    "EUR discount, VAT is 19.00 EUR instead of 17.10 EUR on the 90.00 EUR taxable amount."
                ),
                "edits": [
                    (
                        "src/tax.rs",
                        "    let taxable_cents = subtotal_cents.saturating_sub(discount_cents);",
                        "    let taxable_cents = subtotal_cents;",
                    ),
                ],
                "anchors": [
                    ("src/tax.rs", "let taxable_cents = subtotal_cents;"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "vat-ignores-line-discount",
                    "message": (
                        "VAT is calculated on the pre-discount subtotal because discount_cents is not subtracted "
                        "from the taxable base."
                    ),
                    "suggestion": (
                        "Compute taxable_cents as subtotal_cents.saturating_sub(discount_cents) before applying rate_bps."
                    ),
                },
            },
        ],
    },
    {
        "id": "rs-moving-average-cogs-drift",
        "title": "Moving-average cost of goods sold uses a rounded average unit cost and leaves cost in an empty pool",
        "language": "rust",
        "category": "accounting",
        "tags": ["inventory", "accounting", "rounding", "cost-pool"],
        "fix_summary": "Recognise issue cost as the rounded proportional share of the whole cost pool, so clearing all units empties the pool exactly.",
        "files": {
            "src/cost_pool.rs": _s(r'''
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
'''),
            "src/inventory_valuation.rs": _s(r'''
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
    let cogs_cents = round_ratio_half_up(
        u128::from(pool.cost_pool_cents()) * u128::from(quantity),
        u128::from(on_hand),
    );
    pool.apply_issue(quantity, cogs_cents);
    Ok(cogs_cents)
}
'''),
        },
        "defects": [
            {
                "rule": "average-cost-drifts-from-pool",
                "summary": (
                    "issue_inventory rounds cost_pool_cents / on_hand to an average unit cost and multiplies it by "
                    "the issued quantity, instead of rounding the proportional share of the whole pool. Receiving "
                    "3 units for 1.00 EUR and issuing all 3 recognises only 0.99 EUR of cost and leaves 0.01 EUR "
                    "in the pool with zero units on hand; issuing 2 of 5 units from a 10.02 EUR pool also "
                    "understates cost by 0.01 EUR."
                ),
                "edits": [
                    (
                        "src/inventory_valuation.rs",
                        '''    let cogs_cents = round_ratio_half_up(
        u128::from(pool.cost_pool_cents()) * u128::from(quantity),
        u128::from(on_hand),
    );
    pool.apply_issue(quantity, cogs_cents);
''',
                        '''    let average_unit_cents =
        round_ratio_half_up(u128::from(pool.cost_pool_cents()), u128::from(on_hand));
    let cogs_cents = average_unit_cents * u64::from(quantity);
    pool.apply_issue(quantity, cogs_cents);
''',
                    ),
                ],
                "anchors": [
                    ("src/inventory_valuation.rs", "round_ratio_half_up(u128::from(pool.cost_pool_cents()), u128::from(on_hand));"),
                    ("src/inventory_valuation.rs", "let cogs_cents = average_unit_cents * u64::from(quantity);"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "average-cost-drifts-from-pool",
                    "message": (
                        "Issue cost is computed by rounding an average unit cost and multiplying by quantity, "
                        "causing rounding drift against the proportional share of the whole pool and leaving "
                        "residual cost when all units are issued."
                    ),
                    "suggestion": (
                        "Compute COGS as round_half_up(cost_pool_cents * quantity / on_hand) directly from the pool."
                    ),
                },
            },
        ],
    },
]
