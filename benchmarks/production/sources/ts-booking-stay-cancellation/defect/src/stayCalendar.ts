const DAY_PATTERN = /^\d{4}-\d{2}-\d{2}$/;
const DAY_MS = 24 * 60 * 60 * 1000;

/**
 * Stay dates are UTC calendar days encoded as YYYY-MM-DD.
 *
 * A stay occupies nights from checkIn (inclusive) until checkOut (exclusive).
 * The checkOut day is free for another arrival. Two stays overlap only when
 * each starts before the other ends.
 */
export interface Stay {
  readonly checkIn: string;
  readonly checkOut: string;
}

export function parseDay(day: string): number {
  if (typeof day !== "string" || !DAY_PATTERN.test(day)) {
    throw new RangeError(`invalid UTC day: ${String(day)}`);
  }
  const ms = Date.parse(`${day}T00:00:00Z`);
  if (Number.isNaN(ms) || new Date(ms).toISOString().slice(0, 10) !== day) {
    throw new RangeError(`invalid UTC day: ${day}`);
  }
  return ms;
}

export function nights(stay: Stay): number {
  const count = (parseDay(stay.checkOut) - parseDay(stay.checkIn)) / DAY_MS;
  if (!Number.isInteger(count) || count < 1) {
    throw new RangeError("checkOut must be at least one day after checkIn");
  }
  return count;
}

export function staysOverlap(a: Stay, b: Stay): boolean {
  return (
    parseDay(a.checkIn) <= parseDay(b.checkOut) &&
    parseDay(b.checkIn) <= parseDay(a.checkOut)
  );
}
