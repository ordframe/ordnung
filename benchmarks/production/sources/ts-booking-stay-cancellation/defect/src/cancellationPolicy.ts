import { nights, parseDay, type Stay } from "./stayCalendar.ts";

export interface Booking {
  readonly stay: Stay;
  readonly nightlyRateCents: number;
}

/**
 * Cancellation fee for a confirmed booking.
 *
 * - A request at or before checkIn minus 48 hours is free (fee 0).
 * - A request after that deadline but before checkIn is charged one night at
 *   nightlyRateCents.
 * - A request at or after checkIn is charged the full stay
 *   (nightlyRateCents times the number of nights).
 * The 48-hour cutoff is inclusive: exactly 48 hours before check-in is free.
 */
export function cancellationFeeCents(booking: Booking, requestedAtMs: number): number {
  if (!Number.isFinite(requestedAtMs)) {
    throw new RangeError("requestedAtMs must be a finite timestamp");
  }
  if (!Number.isInteger(booking.nightlyRateCents) || booking.nightlyRateCents <= 0) {
    throw new RangeError("nightlyRateCents must be a positive integer");
  }
  const checkInMs = parseDay(booking.stay.checkIn);
  const freeUntilMs = checkInMs - 48 * 60 * 60 * 1000;
  const totalCents = booking.nightlyRateCents * nights(booking.stay);
  if (requestedAtMs <= freeUntilMs) return 0;
  if (requestedAtMs < checkInMs) {
    const lateFeeCents = booking.nightlyRateCents * nights(booking.stay);
    return lateFeeCents;
  }
  return totalCents;
}
