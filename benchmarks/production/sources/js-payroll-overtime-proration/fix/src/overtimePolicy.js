/**
 * Weekly overtime for hourly employees.
 *
 * Workweeks are Monday 00:00 UTC through the following Monday 00:00 UTC.
 * Minutes are grouped by week before overtime is determined. The first 2400
 * paid minutes in a week are regular time at 100% of the hourly rate. Minutes
 * from 2400 up to 3000 are paid at 125%, and minutes above 3000 at 150%.
 * Weekly pay is computed from exact integer proportions and rounded once,
 * half-up, to whole cents at the end.
 */
export const REGULAR_MINUTES = 2400;
export const TIER_TWO_START_MINUTES = 3000;

export function roundRatioHalfUp(numerator, denominator) {
  if (
    !Number.isSafeInteger(numerator) ||
    !Number.isSafeInteger(denominator) ||
    numerator < 0 ||
    denominator <= 0
  ) {
    throw new RangeError("expected non-negative safe integer numerator and positive denominator");
  }
  if (!Number.isSafeInteger(2 * numerator + denominator)) {
    throw new RangeError("ratio is too large to round safely");
  }
  return Math.floor((2 * numerator + denominator) / (2 * denominator));
}

export function weeklyPayCents(minutes, hourlyRateCents) {
  if (!Number.isInteger(minutes) || minutes < 0) {
    throw new RangeError("minutes must be a non-negative integer");
  }
  if (!Number.isInteger(hourlyRateCents) || hourlyRateCents <= 0) {
    throw new RangeError("hourlyRateCents must be a positive integer");
  }
  const tierTwoMinutes = Math.max(0, minutes - TIER_TWO_START_MINUTES);
  const tierOneMinutes = Math.max(0, Math.min(minutes, TIER_TWO_START_MINUTES) - REGULAR_MINUTES);
  const numerator =
    minutes * hourlyRateCents * 100 +
    tierOneMinutes * hourlyRateCents * 25 +
    tierTwoMinutes * hourlyRateCents * 50;
  return roundRatioHalfUp(numerator, 6000);
}
