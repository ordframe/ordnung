mod cost_pool;
mod inventory_valuation;

use cost_pool::{CostPool, ValuationError};
use inventory_valuation::issue_inventory;

fn require(condition: bool, message: String) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message)
    }
}

fn probe_average_cost_drift() -> Result<(), String> {
    let mut pool = CostPool::new();
    pool.receive(3, 100)
        .map_err(|error| format!("receiving 3 units for 100 cents should succeed, got {:?}", error))?;
    require(
        pool.on_hand() == 3 && pool.cost_pool_cents() == 100,
        format!("after receipt expected 3 units and 100 cents in pool, got {} and {}", pool.on_hand(), pool.cost_pool_cents()),
    )?;
    let cogs = issue_inventory(&mut pool, 3)
        .map_err(|error| format!("issuing all 3 units should succeed, got {:?}", error))?;
    require(
        cogs == 100,
        format!("issuing all 3 units from a 100-cent pool must recognise 100 cents of COGS, got {}", cogs),
    )?;
    require(
        pool.on_hand() == 0 && pool.cost_pool_cents() == 0,
        format!("clearing all units must leave an empty zero-cost pool, got {} units and {} cents", pool.on_hand(), pool.cost_pool_cents()),
    )?;

    let mut mixed = CostPool::new();
    mixed.receive(5, 1002)
        .map_err(|error| format!("receiving 5 units for 1002 cents should succeed, got {:?}", error))?;
    let first = issue_inventory(&mut mixed, 2)
        .map_err(|error| format!("issuing 2 of 5 should succeed, got {:?}", error))?;
    require(
        first == 401,
        format!("2 of a 1002-cent pool (5 units) must cost round(400.8) = 401, got {}", first),
    )?;
    require(
        mixed.on_hand() == 3 && mixed.cost_pool_cents() == 601,
        format!("after issuing 2, pool should hold 3 units and 601 cents, got {} and {}", mixed.on_hand(), mixed.cost_pool_cents()),
    )?;
    let second = issue_inventory(&mut mixed, 3)
        .map_err(|error| format!("issuing remaining 3 should succeed, got {:?}", error))?;
    require(
        second == 601 && mixed.cost_pool_cents() == 0 && mixed.on_hand() == 0,
        format!("remaining 3 units must recognise all 601 cents, got COGS {} pool {} units {}", second, mixed.cost_pool_cents(), mixed.on_hand()),
    )?;

    let mut half = CostPool::new();
    half.receive(2, 101).map_err(|error| format!("half-up receipt should succeed, got {:?}", error))?;
    let half_first = issue_inventory(&mut half, 1)
        .map_err(|error| format!("half-up issue should succeed, got {:?}", error))?;
    require(half_first == 51, format!("50.5 cents must round half-up to 51, got {}", half_first))?;
    require(half.cost_pool_cents() == 50, format!("pool after half-up issue should be 50, got {}", half.cost_pool_cents()))?;
    let half_second = issue_inventory(&mut half, 1)
        .map_err(|error| format!("final half-up issue should succeed, got {:?}", error))?;
    require(half_second == 50 && half.cost_pool_cents() == 0, "final unit must recognise remaining 50 cents".into())?;

    let mut guarded = CostPool::new();
    guarded.receive(4, 1001).map_err(|error| format!("guarded receipt should succeed, got {:?}", error))?;
    require(
        issue_inventory(&mut guarded, 0) == Err(ValuationError::InvalidQuantity),
        "issuing zero units must fail with InvalidQuantity".into(),
    )?;
    require(
        issue_inventory(&mut guarded, 5)
            == Err(ValuationError::InsufficientStock { on_hand: 4, requested: 5 }),
        "issuing more than on hand must fail with InsufficientStock".into(),
    )?;
    require(
        guarded.on_hand() == 4 && guarded.cost_pool_cents() == 1001,
        format!("failed issues must leave 4 units and 1001 cents, got {} and {}", guarded.on_hand(), guarded.cost_pool_cents()),
    )?;
    let partial = issue_inventory(&mut guarded, 1)
        .map_err(|error| format!("partial issue should succeed, got {:?}", error))?;
    require(
        partial == 250,
        format!("1 of 4 units from a 1001-cent pool must cost round(250.25) = 250, got {}", partial),
    )?;
    require(guarded.on_hand() == 3 && guarded.cost_pool_cents() == 751, "partial issue should leave 3 units and 751 cents".into())?;
    let rest = issue_inventory(&mut guarded, 3)
        .map_err(|error| format!("rest issue should succeed, got {:?}", error))?;
    require(
        rest == 751 && guarded.on_hand() == 0 && guarded.cost_pool_cents() == 0,
        format!("rest issue must recognise 751 cents and empty pool, got COGS {} pool {} units {}", rest, guarded.cost_pool_cents(), guarded.on_hand()),
    )?;
    require(
        guarded.receive(0, 50) == Err(ValuationError::InvalidQuantity),
        "zero-quantity receipt must fail".into(),
    )?;
    require(
        guarded.receive(1, 0).is_ok() && guarded.on_hand() == 1 && guarded.cost_pool_cents() == 0,
        "free sample receipt of 1 unit at zero cost should succeed".into(),
    )?;
    let free = issue_inventory(&mut guarded, 1)
        .map_err(|error| format!("free unit issue should succeed, got {:?}", error))?;
    require(free == 0 && guarded.on_hand() == 0 && guarded.cost_pool_cents() == 0, "zero-cost unit must recognise zero COGS".into())?;

    Ok(())
}

fn main() {
    let selected = std::env::var("ORDNUNG_CHECK_RULE").unwrap_or_default();
    let probes: Vec<(&str, fn() -> Result<(), String>)> = vec![
        ("average-cost-drifts-from-pool", probe_average_cost_drift),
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
