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
