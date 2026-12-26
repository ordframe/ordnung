import { addCalendarDays, businessDaysBetween } from "./calendar.js";

/**
 * Reorder-point check for one SKU.
 *
 * dailyDemandUnits is forecast demand per business day; weekends have zero
 * demand. A replenishment order placed today arrives after
 * leadTimeBusinessDays business days, so
 * deliveryDay = addBusinessDays(today, leadTimeBusinessDays). Demand during
 * the lead time covers every business day in [today, deliveryDay), i.e. that
 * business-day count multiplied by dailyDemandUnits. A new order is placed
 * when onHandUnits minus leadTimeDemandUnits is at or below safetyStockUnits.
 */
export function planReorder({
  onHandUnits,
  dailyDemandUnits,
  safetyStockUnits,
  leadTimeBusinessDays,
  today,
}) {
  for (const [name, value] of [
    ["onHandUnits", onHandUnits],
    ["dailyDemandUnits", dailyDemandUnits],
    ["safetyStockUnits", safetyStockUnits],
  ]) {
    if (!Number.isInteger(value) || value < 0) {
      throw new RangeError(`${name} must be a non-negative integer`);
    }
  }
  if (!Number.isInteger(leadTimeBusinessDays) || leadTimeBusinessDays < 1) {
    throw new RangeError("leadTimeBusinessDays must be a positive integer");
  }
  const deliveryDay = addCalendarDays(today, leadTimeBusinessDays);
  const demandDays = businessDaysBetween(today, deliveryDay);
  const leadTimeDemandUnits = demandDays * dailyDemandUnits;
  return {
    deliveryDay,
    demandDays,
    leadTimeDemandUnits,
    reorder: onHandUnits - leadTimeDemandUnits <= safetyStockUnits,
  };
}
