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
