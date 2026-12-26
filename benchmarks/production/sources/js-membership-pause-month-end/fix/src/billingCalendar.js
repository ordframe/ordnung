const DAY_PATTERN = /^\d{4}-\d{2}-\d{2}$/;
const DAY_MS = 24 * 60 * 60 * 1000;

/**
 * Billing dates are UTC calendar days encoded as YYYY-MM-DD.
 *
 * addMonthsClamped(day, months) advances by whole calendar months and keeps
 * the original day-of-month where possible. If the target month is shorter,
 * the result is its last day: 2026-01-31 plus one month is 2026-02-28, and
 * 2028-01-31 plus one month is 2028-02-29. Months may be positive or negative.
 */
export function parseBillingDay(day) {
  if (typeof day !== "string" || !DAY_PATTERN.test(day)) {
    throw new RangeError(`invalid billing day: ${day}`);
  }
  const ms = Date.parse(`${day}T00:00:00Z`);
  if (Number.isNaN(ms) || new Date(ms).toISOString().slice(0, 10) !== day) {
    throw new RangeError(`invalid billing day: ${day}`);
  }
  return ms;
}

export function formatBillingDay(ms) {
  return new Date(ms).toISOString().slice(0, 10);
}

export function addMonthsClamped(day, months) {
  if (!Number.isInteger(months)) {
    throw new RangeError("months must be an integer");
  }
  const date = new Date(parseBillingDay(day));
  const year = date.getUTCFullYear();
  const month = date.getUTCMonth();
  const dayOfMonth = date.getUTCDate();
  const targetIndex = year * 12 + month + months;
  const targetYear = Math.floor(targetIndex / 12);
  const targetMonth = ((targetIndex % 12) + 12) % 12;
  const lastDay = new Date(Date.UTC(targetYear, targetMonth + 1, 0)).getUTCDate();
  return formatBillingDay(Date.UTC(targetYear, targetMonth, Math.min(dayOfMonth, lastDay)));
}

export function dayBefore(day) {
  return formatBillingDay(parseBillingDay(day) - DAY_MS);
}
