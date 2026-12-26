mod allocation;
mod inventory;

use allocation::{plan_fefo, AllocationError, Lot, Pick};
use inventory::Inventory;

fn require(condition: bool, message: String) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message)
    }
}

fn probe_expired_today() -> Result<(), String> {
    let lots = vec![
        Lot { lot_id: "LOT-TODAY".into(), quantity: 3, expires_on: 100 },
        Lot { lot_id: "LOT-TOMORROW".into(), quantity: 5, expires_on: 101 },
        Lot { lot_id: "LOT-EXPIRED".into(), quantity: 9, expires_on: 99 },
    ];

    let picks = plan_fefo(4, &lots, 100)
        .map_err(|error| format!("request for 4 units should succeed, got {:?}", error))?;
    require(
        picks
            == vec![
                Pick { lot_id: "LOT-TODAY".into(), quantity: 3 },
                Pick { lot_id: "LOT-TOMORROW".into(), quantity: 1 },
            ],
        format!("request for 4 should take 3 from today's lot then 1 from tomorrow, got {:?}", picks),
    )?;

    let all_usable = plan_fefo(8, &lots, 100)
        .map_err(|error| format!("request for 8 usable units should succeed, got {:?}", error))?;
    require(
        all_usable
            == vec![
                Pick { lot_id: "LOT-TODAY".into(), quantity: 3 },
                Pick { lot_id: "LOT-TOMORROW".into(), quantity: 5 },
            ],
        format!("request for 8 should consume both usable lots, got {:?}", all_usable),
    )?;

    let too_many = plan_fefo(9, &lots, 100);
    require(
        too_many == Err(AllocationError::InsufficientStock { requested: 9, available: 8 }),
        format!("request for 9 should fail with 8 usable units, got {:?}", too_many),
    )?;

    require(
        plan_fefo(0, &lots, 100) == Err(AllocationError::InvalidQuantity),
        "zero requested quantity must be rejected".into(),
    )?;

    let only_expired = plan_fefo(1, &[Lot { lot_id: "OLD".into(), quantity: 4, expires_on: 99 }], 100);
    require(
        only_expired == Err(AllocationError::InsufficientStock { requested: 1, available: 0 }),
        format!("lot that expired yesterday must be unsellable, got {:?}", only_expired),
    )?;

    let tie_lots = vec![
        Lot { lot_id: "LOT-B".into(), quantity: 2, expires_on: 100 },
        Lot { lot_id: "LOT-C".into(), quantity: 5, expires_on: 100 },
        Lot { lot_id: "LOT-A".into(), quantity: 2, expires_on: 100 },
    ];
    let tie_picks = plan_fefo(3, &tie_lots, 100)
        .map_err(|error| format!("tie request should succeed, got {:?}", error))?;
    require(
        tie_picks
            == vec![
                Pick { lot_id: "LOT-A".into(), quantity: 2 },
                Pick { lot_id: "LOT-B".into(), quantity: 1 },
            ],
        format!("equal expiry lots must be picked by ascending lot_id, got {:?}", tie_picks),
    )?;

    Ok(())
}

fn probe_confirm_state() -> Result<(), String> {
    let mut inventory = Inventory::new();
    inventory.receive("SKU-1", 10);
    require(
        inventory.on_hand("SKU-1") == 10 && inventory.available("SKU-1") == 10,
        "fresh receipt of 10 should have 10 available".into(),
    )?;
    require(inventory.reserve("ORD-1", "SKU-1", 4), "reserving 4 of 10 should succeed".into())?;
    require(
        inventory.on_hand("SKU-1") == 10
            && inventory.reserved("SKU-1") == 4
            && inventory.available("SKU-1") == 6,
        format!(
            "after reserving 4: on_hand={} reserved={} available={}, expected 10/4/6",
            inventory.on_hand("SKU-1"),
            inventory.reserved("SKU-1"),
            inventory.available("SKU-1")
        ),
    )?;
    require(inventory.confirm("ORD-1"), "confirming reserved ORD-1 should succeed".into())?;
    require(
        inventory.on_hand("SKU-1") == 6,
        format!("shipping 4 should leave 6 on hand, got {}", inventory.on_hand("SKU-1")),
    )?;
    require(
        inventory.reserved("SKU-1") == 0,
        format!("confirmed order must not stay reserved, got {} reserved", inventory.reserved("SKU-1")),
    )?;
    require(
        inventory.available("SKU-1") == 6,
        format!("after shipping 4, 6 units should be available, got {}", inventory.available("SKU-1")),
    )?;
    require(!inventory.confirm("ORD-1"), "second confirm on ORD-1 must return false".into())?;
    require(!inventory.release("ORD-1"), "release after confirm must return false".into())?;
    require(
        inventory.on_hand("SKU-1") == 6
            && inventory.reserved("SKU-1") == 0
            && inventory.available("SKU-1") == 6,
        "closed order must not change stock".into(),
    )?;

    require(!inventory.confirm("missing"), "confirm of unknown order must return false".into())?;
    require(!inventory.release("missing"), "release of unknown order must return false".into())?;
    require(!inventory.reserve("ORD-X", "SKU-1", 0), "zero-quantity reservation must fail".into())?;
    require(!inventory.reserve("ORD-X", "SKU-1", 7), "reservation above available stock must fail".into())?;
    require(!inventory.reserve("ORD-X", "SKU-9", 1), "reservation without stock must fail".into())?;

    inventory.receive("SKU-2", 5);
    require(inventory.reserve("ORD-2", "SKU-2", 2), "reserve 2 of SKU-2 should succeed".into())?;
    require(inventory.release("ORD-2"), "release of reserved order should succeed".into())?;
    require(
        inventory.on_hand("SKU-2") == 5
            && inventory.reserved("SKU-2") == 0
            && inventory.available("SKU-2") == 5,
        format!(
            "released SKU-2 reservation should restore 5 available, got on_hand={} reserved={} available={}",
            inventory.on_hand("SKU-2"),
            inventory.reserved("SKU-2"),
            inventory.available("SKU-2")
        ),
    )?;
    require(!inventory.confirm("ORD-2"), "confirm after release must return false".into())?;

    inventory.receive("SKU-3", 5);
    require(inventory.reserve("ORD-3", "SKU-3", 2), "reserve ORD-3 2 units".into())?;
    require(inventory.reserve("ORD-4", "SKU-3", 2), "reserve ORD-4 2 units".into())?;
    require(inventory.confirm("ORD-3"), "confirm ORD-3".into())?;
    require(
        inventory.on_hand("SKU-3") == 3
            && inventory.reserved("SKU-3") == 2
            && inventory.available("SKU-3") == 1,
        format!(
            "with ORD-3 shipped and ORD-4 open: on_hand={} reserved={} available={}, expected 3/2/1",
            inventory.on_hand("SKU-3"),
            inventory.reserved("SKU-3"),
            inventory.available("SKU-3")
        ),
    )?;

    Ok(())
}

fn main() {
    let selected = std::env::var("ORDNUNG_CHECK_RULE").unwrap_or_default();
    let probes: Vec<(&str, fn() -> Result<(), String>)> = vec![
        ("expired-today-lot-excluded", probe_expired_today),
        ("confirm-leaves-reservation-reserved", probe_confirm_state),
    ];
    let mut ran = 0usize;
    for (rule, probe) in probes {
        if !selected.is_empty() && selected != rule {
            continue;
        }
        ran += 1;
        match std::panic::catch_unwind(probe) {
            Ok(Ok(())) => {}
            Ok(Err(message)) => {
                println!("CHECK_FAIL: {}: {}", rule, message);
                std::process::exit(1);
            }
            Err(_) => {
                println!("CHECK_ERROR: {}: unexpected panic", rule);
                std::process::exit(2);
            }
        }
    }
    if !selected.is_empty() {
        if ran == 0 {
            println!("CHECK_ERROR: {}: no such probe", selected);
            std::process::exit(2);
        }
        println!("CHECK_NO_FAILURE: {}", selected);
        return;
    }
    println!("CHECK_OK");
}
