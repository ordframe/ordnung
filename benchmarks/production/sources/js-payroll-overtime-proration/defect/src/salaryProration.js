import { roundRatioHalfUp } from "./overtimePolicy.js";

/**
 * Salaried monthly pay for an employee with unpaid whole days of leave.
 *
 * The monthly salary covers scheduled working days only. The payable amount
 * is salary multiplied by attended scheduled days divided by scheduled days
 * in the month, rounded once, half-up, to whole cents at the final amount.
 */
export function prorateSalaryCents(monthlyBaseCents, scheduledDays, attendedDays) {
  if (!Number.isInteger(monthlyBaseCents) || monthlyBaseCents < 0) {
    throw new RangeError("monthlyBaseCents must be a non-negative integer");
  }
  if (!Number.isInteger(scheduledDays) || scheduledDays <= 0) {
    throw new RangeError("scheduledDays must be a positive integer");
  }
  if (!Number.isInteger(attendedDays) || attendedDays < 0 || attendedDays > scheduledDays) {
    throw new RangeError("attendedDays must be an integer between 0 and scheduledDays");
  }
  const dailyRateCents = roundRatioHalfUp(monthlyBaseCents, scheduledDays);
  return dailyRateCents * attendedDays;
}
