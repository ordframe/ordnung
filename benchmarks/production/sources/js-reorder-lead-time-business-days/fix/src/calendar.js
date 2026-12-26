const DAY_PATTERN = /^\d{4}-\d{2}-\d{2}$/;
const DAY_MS = 24 * 60 * 60 * 1000;

/**
 * UTC day helpers. Business days are Monday through Friday; holidays are not
 * modelled. addBusinessDays(day, 1) returns the next business day strictly
 * after day. businessDaysBetween(start, end) counts business days in the
 * half-open interval [start, end).
 */
export function parseDay(day) {
  if (typeof day !== "string" || !DAY_PATTERN.test(day)) {
    throw new RangeError(`invalid UTC day: ${day}`);
  }
  const ms = Date.parse(`${day}T00:00:00Z`);
  if (Number.isNaN(ms) || new Date(ms).toISOString().slice(0, 10) !== day) {
    throw new RangeError(`invalid UTC day: ${day}`);
  }
  return ms;
}

export function formatDay(ms) {
  return new Date(ms).toISOString().slice(0, 10);
}

export function isBusinessDay(day) {
  const weekday = new Date(parseDay(day)).getUTCDay();
  return weekday !== 0 && weekday !== 6;
}

export function addCalendarDays(day, days) {
  if (!Number.isInteger(days)) throw new RangeError("days must be an integer");
  return formatDay(parseDay(day) + days * DAY_MS);
}

export function addBusinessDays(day, days) {
  if (!Number.isInteger(days) || days < 0) {
    throw new RangeError("days must be a non-negative integer");
  }
  let ms = parseDay(day);
  let remaining = days;
  while (remaining > 0) {
    ms += DAY_MS;
    if (isBusinessDay(formatDay(ms))) remaining -= 1;
  }
  return formatDay(ms);
}

export function businessDaysBetween(startDay, endDay) {
  const start = parseDay(startDay);
  const end = parseDay(endDay);
  if (end < start) throw new RangeError("endDay must not precede startDay");
  let count = 0;
  for (let ms = start; ms < end; ms += DAY_MS) {
    if (isBusinessDay(formatDay(ms))) count += 1;
  }
  return count;
}
