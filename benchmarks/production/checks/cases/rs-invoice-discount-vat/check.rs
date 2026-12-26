mod discount;
mod invoice;
mod tax;

use discount::{allocate_discount, DiscountError, Line};
use invoice::{build_invoice, InvoiceError, InvoiceLine};
use tax::line_vat;

fn require(condition: bool, message: String) -> Result<(), String> {
    if condition {
        Ok(())
    } else {
        Err(message)
    }
}

fn probe_discount_remainder() -> Result<(), String> {
    let three_equal = vec![
        Line { subtotal_cents: 1999 },
        Line { subtotal_cents: 1999 },
        Line { subtotal_cents: 1999 },
    ];

    let allocations = allocate_discount(&three_equal, 100)
        .map_err(|error| format!("100-cent discount on 5997 cents should succeed, got {:?}", error))?;
    require(
        allocations == vec![34, 33, 33],
        format!("three equal lines with a 100-cent discount must split [34, 33, 33], got {:?}", allocations),
    )?;

    let full = allocate_discount(&three_equal, 5997)
        .map_err(|error| format!("full discount should succeed, got {:?}", error))?;
    require(
        full == vec![1999, 1999, 1999],
        format!("full discount must equal each line subtotal, got {:?}", full),
    )?;

    let tie_lines = vec![
        Line { subtotal_cents: 100 },
        Line { subtotal_cents: 100 },
        Line { subtotal_cents: 100 },
    ];
    let tie = allocate_discount(&tie_lines, 1)
        .map_err(|error| format!("one-cent discount should succeed, got {:?}", error))?;
    require(
        tie == vec![1, 0, 0],
        format!("equal fractional remainders must give the cent to the lower index, got {:?}", tie),
    )?;

    let mixed = allocate_discount(
        &[
            Line { subtotal_cents: 500 },
            Line { subtotal_cents: 300 },
            Line { subtotal_cents: 200 },
        ],
        101,
    )
    .map_err(|error| format!("mixed discount should succeed, got {:?}", error))?;
    require(
        mixed == vec![51, 30, 20],
        format!("discount 101 over [500, 300, 200] must allocate [51, 30, 20], got {:?}", mixed),
    )?;

    let tax_free_lines = vec![
        InvoiceLine { sku: "A".into(), subtotal_cents: 1999, rate_bps: 0 },
        InvoiceLine { sku: "B".into(), subtotal_cents: 1999, rate_bps: 0 },
        InvoiceLine { sku: "C".into(), subtotal_cents: 1999, rate_bps: 0 },
    ];
    let totals = build_invoice(&tax_free_lines, 100)
        .map_err(|error| format!("zero-rated invoice should succeed, got {:?}", error))?;
    require(
        totals.discount_allocations == vec![34, 33, 33]
            && totals.vat_cents == vec![0, 0, 0]
            && totals.net_cents == 5897
            && totals.gross_cents == 5897,
        format!("zero-rated invoice totals are wrong: {:?}", totals),
    )?;

    require(
        allocate_discount(&[], 100) == Err(DiscountError::EmptyOrder),
        "empty order must be rejected".into(),
    )?;
    require(
        allocate_discount(&three_equal, 0) == Err(DiscountError::DiscountOutOfRange),
        "zero discount must be rejected".into(),
    )?;
    require(
        allocate_discount(&three_equal, 5998) == Err(DiscountError::DiscountOutOfRange),
        "discount above subtotal must be rejected".into(),
    )?;
    require(
        build_invoice(&[], 100) == Err(InvoiceError::EmptyInvoice),
        "build_invoice must reject an empty invoice".into(),
    )?;
    require(
        build_invoice(&tax_free_lines, 0).is_err(),
        "build_invoice must reject a zero discount".into(),
    )?;

    Ok(())
}

fn probe_vat_base() -> Result<(), String> {
    let discounted_vat = line_vat(10000, 1000, 1900);
    require(
        discounted_vat == 1710,
        format!("19% VAT on 10000 - 1000 = 9000 must be 1710, got {}", discounted_vat),
    )?;

    let single_line = vec![InvoiceLine { sku: "L-1".into(), subtotal_cents: 10000, rate_bps: 1900 }];
    let totals = build_invoice(&single_line, 1000)
        .map_err(|error| format!("single-line invoice should succeed, got {:?}", error))?;
    require(
        totals.discount_allocations == vec![1000]
            && totals.vat_cents == vec![1710]
            && totals.net_cents == 9000
            && totals.vat_total_cents == 1710
            && totals.gross_cents == 10710,
        format!("single-line discounted invoice totals are wrong: {:?}", totals),
    )?;

    require(line_vat(110, 0, 500) == 6, format!("5.5 cents VAT must round half-up to 6, got {}", line_vat(110, 0, 500)))?;
    require(line_vat(105, 0, 500) == 5, format!("5.25 cents VAT must round to 5, got {}", line_vat(105, 0, 500)))?;
    require(line_vat(5000, 1000, 1900) == 760, format!("19% of 4000 must be 760, got {}", line_vat(5000, 1000, 1900)))?;
    require(line_vat(1000, 1000, 1900) == 0, format!("VAT on a fully discounted line must be 0, got {}", line_vat(1000, 1000, 1900)))?;
    require(line_vat(10000, 0, 1900) == 1900, format!("VAT without discount must be 1900, got {}", line_vat(10000, 0, 1900)))?;
    require(line_vat(10000, 1000, 0) == 0, "zero-rated line must have zero VAT".into())?;

    Ok(())
}

fn main() {
    let selected = std::env::var("ORDNUNG_CHECK_RULE").unwrap_or_default();
    let probes: Vec<(&str, fn() -> Result<(), String>)> = vec![
        ("discount-remainder-to-last-line", probe_discount_remainder),
        ("vat-ignores-line-discount", probe_vat_base),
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
