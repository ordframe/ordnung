def _s(body):
    return body.strip("\n") + "\n"


CASES = [
    {
        "id": "js-webhook-inbox-outbox",
        "title": "Duplicate payment webhook delivery and an outbox relay that marks rows published too early",
        "language": "javascript",
        "category": "async",
        "tags": ["async", "concurrency", "idempotency", "outbox", "multi-defect"],
        "fix_summary": (
            "Track in-flight webhook deliveries so concurrent duplicates never invoke the handler twice, "
            "and mark outbox rows published only after the publisher acknowledges them."
        ),
        "files": {
            "src/paymentLedger.js": _s(r'''
/**
 * Records settled invoice payments and queues one outbox envelope per accepted
 * payment. Repeated paymentId values are ignored. The outbox write is part of
 * the ledger operation.
 */
export class PaymentLedger {
  constructor(outbox) {
    this.outbox = outbox;
    this.entries = [];
    this.paidByInvoice = new Map();
  }

  applyPayment(payment) {
    const { paymentId, invoiceId, amountCents, currency } = payment;
    if (this.entries.some((entry) => entry.paymentId === paymentId)) {
      return { applied: false, duplicate: true };
    }
    if (!Number.isInteger(amountCents) || amountCents <= 0) {
      throw new RangeError("amountCents must be a positive integer");
    }
    const entry = Object.freeze({ paymentId, invoiceId, amountCents, currency });
    this.entries.push(entry);
    this.paidByInvoice.set(invoiceId, (this.paidByInvoice.get(invoiceId) ?? 0) + amountCents);
    this.outbox.enqueue({
      eventId: `payment:${paymentId}`,
      type: "payment.applied",
      payload: { paymentId, invoiceId, amountCents, currency },
    });
    return { applied: true, duplicate: false };
  }

  paidTotal(invoiceId) {
    return this.paidByInvoice.get(invoiceId) ?? 0;
  }
}
'''),
            "src/webhookInbox.js": _s(r'''
/**
 * Inbox for gateway webhook deliveries.
 *
 * deliver(eventId, handler) runs handler at most once per eventId, including
 * when deliveries arrive concurrently. A duplicate delivery, whether the
 * original attempt is still running or already finished, returns "duplicate"
 * without invoking handler again. If handler rejects, the event is not
 * recorded, the rejection is propagated, and a later delivery may retry it.
 */
export class WebhookInbox {
  constructor() {
    this.completed = new Set();
    this.inFlight = new Map();
  }

  async deliver(eventId, handler) {
    if (this.completed.has(eventId)) {
      return "duplicate";
    }
    const running = this.inFlight.get(eventId);
    if (running) {
      await running;
      return "duplicate";
    }
    const attempt = (async () => {
      await handler();
      this.completed.add(eventId);
    })();
    this.inFlight.set(eventId, attempt);
    try {
      await attempt;
      return "processed";
    } finally {
      if (this.inFlight.get(eventId) === attempt) {
        this.inFlight.delete(eventId);
      }
    }
  }
}
'''),
            "src/eventOutbox.js": _s(r'''
/**
 * Transactional outbox relay.
 *
 * enqueue stores an envelope as un-published. relay(limit) synchronously
 * reserves up to limit oldest rows that are neither published nor currently
 * reserved, before its first await, so an overlapping relay never receives a
 * row that another relay is publishing. All reservations made by a relay call
 * are released together in that call's finally block when it finishes, so a
 * failed row stays reserved while the same call is still publishing later
 * rows. A row is marked published only after publisher.publish(envelope)
 * resolves without throwing; a thrown error leaves the row un-published for a
 * later relay, with attempts incremented and lastError set. pending(limit)
 * returns un-published rows that are not currently reserved. A published row
 * is never offered again.
 */
export class EventOutbox {
  constructor(publisher) {
    this.publisher = publisher;
    this.rows = [];
    this.sequence = 0;
    this.inFlight = new Set();
  }

  enqueue(envelope) {
    this.rows.push({
      eventId: envelope.eventId,
      type: envelope.type,
      payload: envelope.payload,
      sequence: ++this.sequence,
      attempts: 0,
      lastError: null,
      publishedAt: null,
    });
  }

  pending(limit = 50) {
    return this.rows
      .filter((row) => row.publishedAt === null && !this.inFlight.has(row.sequence))
      .slice(0, limit);
  }

  async relay(limit = 50) {
    const due = this.pending(limit);
    for (const row of due) {
      this.inFlight.add(row.sequence);
    }
    const delivered = [];
    try {
      for (const row of due) {
        row.attempts += 1;
        const envelope = {
          eventId: row.eventId,
          type: row.type,
          payload: row.payload,
        };
        try {
          await this.publisher.publish(envelope);
        } catch (error) {
          row.lastError = error instanceof Error ? error.message : String(error);
          continue;
        }
        row.publishedAt = new Date().toISOString();
        delivered.push(row.eventId);
      }
      return delivered;
    } finally {
      for (const row of due) {
        this.inFlight.delete(row.sequence);
      }
    }
  }
}
'''),
        },
        "defects": [
            {
                "rule": "concurrent-webhook-duplicate",
                "summary": (
                    "WebhookInbox records an event as completed only after awaiting the handler and keeps no "
                    "in-flight marker. Two concurrent deliveries for the same eventId both pass the completed "
                    "check and invoke the handler, so the handler runs twice for one event instead of the "
                    "second delivery returning duplicate while the first is still running."
                ),
                "edits": [
                    (
                        "src/webhookInbox.js",
                        '''  constructor() {
    this.completed = new Set();
    this.inFlight = new Map();
  }
''',
                        '''  constructor() {
    this.completed = new Set();
  }
''',
                    ),
                    (
                        "src/webhookInbox.js",
                        '''  async deliver(eventId, handler) {
    if (this.completed.has(eventId)) {
      return "duplicate";
    }
    const running = this.inFlight.get(eventId);
    if (running) {
      await running;
      return "duplicate";
    }
    const attempt = (async () => {
      await handler();
      this.completed.add(eventId);
    })();
    this.inFlight.set(eventId, attempt);
    try {
      await attempt;
      return "processed";
    } finally {
      if (this.inFlight.get(eventId) === attempt) {
        this.inFlight.delete(eventId);
      }
    }
  }
''',
                        '''  async deliver(eventId, handler) {
    if (this.completed.has(eventId)) {
      return "duplicate";
    }
    await handler();
    this.completed.add(eventId);
    return "processed";
  }
''',
                    ),
                ],
                "anchors": [
                    ("src/webhookInbox.js", "await handler();"),
                    ("src/webhookInbox.js", "this.completed.add(eventId);"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "concurrent-webhook-duplicate",
                    "message": (
                        "Completion is recorded only after the awaited handler and there is no in-flight entry, "
                        "so concurrent deliveries of the same event both run the handler."
                    ),
                    "suggestion": (
                        "Reserve the event in an in-flight map before awaiting, let concurrent duplicates await "
                        "that attempt and return duplicate, and clear the in-flight entry on failure."
                    ),
                },
            },
            {
                "rule": "outbox-marks-published-before-ack",
                "summary": (
                    "EventOutbox.relay sets publishedAt before calling publisher.publish. When the publisher "
                    "throws a transient error, the row is already excluded from pending() and is never retried, "
                    "so the payment event is permanently lost while attempts only equals one."
                ),
                "edits": [
                    (
                        "src/eventOutbox.js",
                        '''      for (const row of due) {
        row.attempts += 1;
        const envelope = {
          eventId: row.eventId,
          type: row.type,
          payload: row.payload,
        };
        try {
          await this.publisher.publish(envelope);
        } catch (error) {
          row.lastError = error instanceof Error ? error.message : String(error);
          continue;
        }
        row.publishedAt = new Date().toISOString();
        delivered.push(row.eventId);
      }
      return delivered;
    } finally {
      for (const row of due) {
        this.inFlight.delete(row.sequence);
      }
    }
''',
                        '''      for (const row of due) {
        row.attempts += 1;
        row.publishedAt = new Date().toISOString();
        const envelope = {
          eventId: row.eventId,
          type: row.type,
          payload: row.payload,
        };
        try {
          await this.publisher.publish(envelope);
        } catch (error) {
          row.lastError = error instanceof Error ? error.message : String(error);
          continue;
        }
        delivered.push(row.eventId);
      }
      return delivered;
    } finally {
      for (const row of due) {
        this.inFlight.delete(row.sequence);
      }
    }
''',
                    ),
                ],
                "anchors": [
                    ("src/eventOutbox.js", "row.publishedAt = new Date().toISOString();"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "outbox-marks-published-before-ack",
                    "message": (
                        "publishedAt is set before publisher.publish is awaited, so a failed publish leaves the "
                        "row looking published and pending() never retries it."
                    ),
                    "suggestion": (
                        "Set publishedAt and record delivery only after publisher.publish resolves; release the "
                        "in-flight reservation and leave the row un-published when the publisher throws."
                    ),
                },
            },
        ],
    },
    {
        "id": "js-payroll-overtime-proration",
        "title": "Weekly overtime pays every premium hour at the top tier and salary leave is rounded twice",
        "language": "javascript",
        "category": "payroll",
        "tags": ["payroll", "money", "rounding", "tiers", "multi-defect"],
        "fix_summary": (
            "Pay overtime progressively at 125% for minutes 2400-3000 and 150% above 3000, and prorate "
            "salaried leave with a single half-up rounding of the final amount."
        ),
        "files": {
            "src/overtimePolicy.js": _s(r'''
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
'''),
            "src/salaryProration.js": _s(r'''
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
  return roundRatioHalfUp(monthlyBaseCents * attendedDays, scheduledDays);
}
'''),
            "src/payrollRun.js": _s(r'''
import { weeklyPayCents } from "./overtimePolicy.js";
import { prorateSalaryCents } from "./salaryProration.js";

/**
 * Builds one pay run from hourly and salaried employee records. Each record
 * contributes one pay line and the run total is the sum of all pay lines.
 */
export function runPayroll({ hourly = [], salaried = [] } = {}) {
  const lines = [];
  let totalCents = 0;
  for (const employee of hourly) {
    const payCents = weeklyPayCents(employee.minutes, employee.hourlyRateCents);
    lines.push({ employeeId: employee.employeeId, kind: "hourly", payCents });
    totalCents += payCents;
  }
  for (const employee of salaried) {
    const payCents = prorateSalaryCents(
      employee.monthlyBaseCents,
      employee.scheduledDays,
      employee.attendedDays,
    );
    lines.push({ employeeId: employee.employeeId, kind: "salaried", payCents });
    totalCents += payCents;
  }
  return { totalCents, lines };
}
'''),
        },
        "defects": [
            {
                "rule": "overtime-highest-tier-cliff",
                "summary": (
                    "weeklyPayCents pays every minute beyond 40 hours with the 50% premium of the top tier. "
                    "Minutes between 40 and 50 hours should receive the 25% premium, so an employee working "
                    "50 hours is overpaid by 6000 cents at a 24.00 EUR hourly rate."
                ),
                "edits": [
                    (
                        "src/overtimePolicy.js",
                        '''  const tierTwoMinutes = Math.max(0, minutes - TIER_TWO_START_MINUTES);
  const tierOneMinutes = Math.max(0, Math.min(minutes, TIER_TWO_START_MINUTES) - REGULAR_MINUTES);
  const numerator =
    minutes * hourlyRateCents * 100 +
    tierOneMinutes * hourlyRateCents * 25 +
    tierTwoMinutes * hourlyRateCents * 50;
''',
                        '''  const overtimeMinutes = Math.max(0, minutes - REGULAR_MINUTES);
  const numerator =
    minutes * hourlyRateCents * 100 +
    overtimeMinutes * hourlyRateCents * 50;
''',
                    ),
                ],
                "anchors": [
                    ("src/overtimePolicy.js", "const overtimeMinutes = Math.max(0, minutes - REGULAR_MINUTES);"),
                    ("src/overtimePolicy.js", "overtimeMinutes * hourlyRateCents * 50;"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "overtime-highest-tier-cliff",
                    "message": (
                        "All minutes above 2400 receive the top-tier 50% premium, ignoring the 25% tier for "
                        "minutes 2400 through 3000."
                    ),
                    "suggestion": (
                        "Split overtime into the 2400-3000 tier at a 25% premium and the minutes above 3000 at "
                        "a 50% premium before rounding the weekly total."
                    ),
                },
            },
            {
                "rule": "proration-rounded-daily-rate",
                "summary": (
                    "prorateSalaryCents rounds the daily rate to whole cents and then multiplies by attended "
                    "days. For a 5000.01 EUR salary over 21 scheduled days with 18 attended days it pays 4285.80 "
                    "EUR instead of the correctly rounded 4285.72 EUR, because rounding happens twice."
                ),
                "edits": [
                    (
                        "src/salaryProration.js",
                        '''  return roundRatioHalfUp(monthlyBaseCents * attendedDays, scheduledDays);
''',
                        '''  const dailyRateCents = roundRatioHalfUp(monthlyBaseCents, scheduledDays);
  return dailyRateCents * attendedDays;
''',
                    ),
                ],
                "anchors": [
                    ("src/salaryProration.js", "const dailyRateCents = roundRatioHalfUp(monthlyBaseCents, scheduledDays);"),
                    ("src/salaryProration.js", "return dailyRateCents * attendedDays;"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "proration-rounded-daily-rate",
                    "message": (
                        "The daily rate is rounded before multiplication, so proration incurs a second rounding "
                        "and drifts from round-half-up(salary * attended / scheduled)."
                    ),
                    "suggestion": (
                        "Multiply the monthly base by attendedDays first and round the final ratio once, half-up."
                    ),
                },
            },
        ],
    },
    {
        "id": "js-membership-pause-month-end",
        "title": "Pausing a membership on the 31st rolls billing into the month after next",
        "language": "javascript",
        "category": "calendar",
        "tags": ["calendar", "month-end", "billing", "boundary"],
        "fix_summary": "Clamp the moved billing day to the last day of the target month when a pause adds one calendar month.",
        "files": {
            "src/billingCalendar.js": _s(r'''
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
'''),
            "src/membershipService.js": _s(r'''
import { addMonthsClamped, dayBefore, parseBillingDay } from "./billingCalendar.js";

/**
 * Membership billing with one-month pauses.
 *
 * pauseMonthly(memberId) freezes monthly billing for one calendar month. The
 * member's nextBillingDay moves forward by one calendar month using the
 * clamped month-end rule. pauseEndsOn is the day before the new billing day.
 * While paused, another pause throws ALREADY_PAUSED. resume(memberId) clears
 * the pause and leaves the billing day unchanged. A paused member is resumed
 * automatically on nextBillingDay when pauseStatus(memberId, asOfDay) is read.
 */
export class MembershipService {
  constructor(members = []) {
    this.members = new Map(members.map((member) => [member.id, { ...member, paused: false, pauseEndsOn: null }]));
  }

  pauseMonthly(memberId) {
    const member = this.members.get(memberId);
    if (!member) throw new Error("UNKNOWN_MEMBER");
    if (member.paused) throw new Error("ALREADY_PAUSED");
    const nextBillingDay = addMonthsClamped(member.nextBillingDay, 1);
    member.nextBillingDay = nextBillingDay;
    member.pauseEndsOn = dayBefore(nextBillingDay);
    member.paused = true;
    return { memberId, nextBillingDay, pauseEndsOn: member.pauseEndsOn };
  }

  resume(memberId) {
    const member = this.members.get(memberId);
    if (!member) throw new Error("UNKNOWN_MEMBER");
    member.paused = false;
    member.pauseEndsOn = null;
    return { memberId, nextBillingDay: member.nextBillingDay };
  }

  pauseStatus(memberId, asOfDay) {
    const member = this.members.get(memberId);
    if (!member) throw new Error("UNKNOWN_MEMBER");
    if (member.paused && parseBillingDay(asOfDay) >= parseBillingDay(member.nextBillingDay)) {
      member.paused = false;
      member.pauseEndsOn = null;
    }
    return { paused: member.paused, nextBillingDay: member.nextBillingDay };
  }
}
'''),
        },
        "defects": [
            {
                "rule": "pause-month-end-overflow",
                "summary": (
                    "addMonthsClamped uses Date.setUTCMonth, which overflows short months instead of clamping. "
                    "A member billed on 2026-01-31 who pauses one month is moved to 2026-03-03 rather than "
                    "2026-02-28, delaying the next billing by three extra days and breaking leap-year February too."
                ),
                "edits": [
                    (
                        "src/billingCalendar.js",
                        '''  const date = new Date(parseBillingDay(day));
  const year = date.getUTCFullYear();
  const month = date.getUTCMonth();
  const dayOfMonth = date.getUTCDate();
  const targetIndex = year * 12 + month + months;
  const targetYear = Math.floor(targetIndex / 12);
  const targetMonth = ((targetIndex % 12) + 12) % 12;
  const lastDay = new Date(Date.UTC(targetYear, targetMonth + 1, 0)).getUTCDate();
  return formatBillingDay(Date.UTC(targetYear, targetMonth, Math.min(dayOfMonth, lastDay)));
''',
                        '''  const date = new Date(parseBillingDay(day));
  date.setUTCMonth(date.getUTCMonth() + months);
  return formatBillingDay(date.getTime());
''',
                    ),
                ],
                "anchors": [
                    ("src/billingCalendar.js", "date.setUTCMonth(date.getUTCMonth() + months);"),
                    ("src/billingCalendar.js", "return formatBillingDay(date.getTime());"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "pause-month-end-overflow",
                    "message": (
                        "setUTCMonth rolls a day that does not exist in the target month into the next month, "
                        "so month-end billing dates advance several days too far instead of clamping."
                    ),
                    "suggestion": (
                        "Compute the target year and month, cap the original day-of-month at the target "
                        "month's last day, and format that UTC date."
                    ),
                },
            },
        ],
    },
    {
        "id": "js-reorder-lead-time-business-days",
        "title": "Reorder point treats a business-day lead time as calendar days across the weekend",
        "language": "javascript",
        "category": "forecasting",
        "tags": ["calendar", "business-days", "inventory", "boundary"],
        "fix_summary": "Compute the delivery day with addBusinessDays and count business days in the half-open [today, deliveryDay) interval.",
        "files": {
            "src/calendar.js": _s(r'''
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
'''),
            "src/reorderPolicy.js": _s(r'''
import { addBusinessDays, businessDaysBetween } from "./calendar.js";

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
  const deliveryDay = addBusinessDays(today, leadTimeBusinessDays);
  const demandDays = businessDaysBetween(today, deliveryDay);
  const leadTimeDemandUnits = demandDays * dailyDemandUnits;
  return {
    deliveryDay,
    demandDays,
    leadTimeDemandUnits,
    reorder: onHandUnits - leadTimeDemandUnits <= safetyStockUnits,
  };
}
'''),
        },
        "defects": [
            {
                "rule": "lead-time-uses-calendar-days",
                "summary": (
                    "planReorder adds leadTimeBusinessDays as calendar days via addCalendarDays and then counts "
                    "business days until that earlier date. For an order placed Friday with a two-day lead time, "
                    "delivery is computed as Sunday and only Friday's demand is covered; the weekend shortens the "
                    "projected lead-time demand, so the SKU falls below safety stock without triggering a reorder."
                ),
                "edits": [
                    (
                        "src/reorderPolicy.js",
                        'import { addBusinessDays, businessDaysBetween } from "./calendar.js";',
                        'import { addCalendarDays, businessDaysBetween } from "./calendar.js";',
                    ),
                    (
                        "src/reorderPolicy.js",
                        "  const deliveryDay = addBusinessDays(today, leadTimeBusinessDays);",
                        "  const deliveryDay = addCalendarDays(today, leadTimeBusinessDays);",
                    ),
                ],
                "anchors": [
                    ("src/reorderPolicy.js", "const deliveryDay = addCalendarDays(today, leadTimeBusinessDays);"),
                    ("src/reorderPolicy.js", 'import { addCalendarDays, businessDaysBetween } from "./calendar.js";'),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "lead-time-uses-calendar-days",
                    "message": (
                        "The delivery day is advanced by calendar days, so weekend days shorten the business-day "
                        "window used for lead-time demand and understate the reorder point."
                    ),
                    "suggestion": (
                        "Use addBusinessDays(today, leadTimeBusinessDays) before counting business days in "
                        "[today, deliveryDay)."
                    ),
                },
            },
        ],
    },
    {
        "id": "js-store-credit-tender-expiry",
        "title": "Store-credit tender consumes grants by issue date instead of earliest expiry",
        "language": "javascript",
        "category": "ordering",
        "tags": ["ordering", "expiry", "store-credit", "boundary"],
        "fix_summary": "Order usable store-credit grants by expiresOn, then issuedOn, then id before consuming them.",
        "files": {
            "src/creditWallet.js": _s(r'''
const DAY_PATTERN = /^\d{4}-\d{2}-\d{2}$/;

/**
 * Store-credit wallets.
 *
 * Each grant has id, remainingCents, issuedOn and expiresOn (UTC days as
 * YYYY-MM-DD). A grant is usable through its expiresOn date: it is expired
 * only when expiresOn < asOfDay. Grants with no remaining balance are never
 * usable. consume() debits one grant and returns its new balance.
 */
export function assertUtcDay(day) {
  if (typeof day !== "string" || !DAY_PATTERN.test(day)) {
    throw new RangeError(`invalid UTC day: ${day}`);
  }
  const ms = Date.parse(`${day}T00:00:00Z`);
  if (Number.isNaN(ms) || new Date(ms).toISOString().slice(0, 10) !== day) {
    throw new RangeError(`invalid UTC day: ${day}`);
  }
}

export class CreditWallet {
  constructor(grants = []) {
    this.grants = grants.map((grant) => {
      assertUtcDay(grant.issuedOn);
      assertUtcDay(grant.expiresOn);
      if (!Number.isInteger(grant.remainingCents) || grant.remainingCents < 0) {
        throw new RangeError("remainingCents must be a non-negative integer");
      }
      return { ...grant };
    });
  }

  usable(asOfDay) {
    assertUtcDay(asOfDay);
    return this.grants.filter((grant) => grant.remainingCents > 0 && grant.expiresOn >= asOfDay);
  }

  balance(asOfDay) {
    return this.usable(asOfDay).reduce((total, grant) => total + grant.remainingCents, 0);
  }

  consume(grantId, amountCents) {
    if (!Number.isInteger(amountCents) || amountCents <= 0) {
      throw new RangeError("amountCents must be a positive integer");
    }
    const grant = this.grants.find((candidate) => candidate.id === grantId);
    if (!grant) throw new Error("UNKNOWN_GRANT");
    if (amountCents > grant.remainingCents) throw new Error("INSUFFICIENT_GRANT_BALANCE");
    grant.remainingCents -= amountCents;
    return grant.remainingCents;
  }

  remainingOf(grantId) {
    const grant = this.grants.find((candidate) => candidate.id === grantId);
    if (!grant) throw new Error("UNKNOWN_GRANT");
    return grant.remainingCents;
  }
}
'''),
            "src/tenderPlanner.js": _s(r'''
import { assertUtcDay } from "./creditWallet.js";

/**
 * Plans a store-credit tender for a purchase.
 *
 * Only grants usable on asOfDay (expiresOn >= asOfDay and remainingCents > 0)
 * may be consumed. Grants are consumed in ascending expiresOn order; ties go
 * to the earlier issuedOn, then ascending id. Each grant covers at most its
 * remaining balance. Consumption stops when amountDueCents is covered or
 * usable credit is exhausted. The returned allocations are consumed from the
 * wallet exactly as planned, even when the wallet was constructed with grants
 * in a different order.
 */
export function planStoreCreditTender(wallet, amountDueCents, asOfDay) {
  if (!Number.isInteger(amountDueCents) || amountDueCents <= 0) {
    throw new RangeError("amountDueCents must be a positive integer");
  }
  assertUtcDay(asOfDay);
  const ordered = wallet.usable(asOfDay).slice().sort((left, right) => {
    return (
      left.expiresOn.localeCompare(right.expiresOn) ||
      left.issuedOn.localeCompare(right.issuedOn) ||
      left.id.localeCompare(right.id)
    );
  });
  const allocations = [];
  let remainingDueCents = amountDueCents;
  for (const grant of ordered) {
    if (remainingDueCents === 0) break;
    const amountCents = Math.min(grant.remainingCents, remainingDueCents);
    wallet.consume(grant.id, amountCents);
    allocations.push({ grantId: grant.id, amountCents });
    remainingDueCents -= amountCents;
  }
  return {
    allocations,
    paidCents: amountDueCents - remainingDueCents,
    remainingDueCents,
  };
}
'''),
        },
        "defects": [
            {
                "rule": "store-credit-consumes-by-issue-date",
                "summary": (
                    "planStoreCreditTender sorts usable grants by issuedOn and id, ignoring expiresOn. Credit "
                    "issued earlier but valid for months is consumed first, while a later-issued grant expiring "
                    "this month is left unused and then expires, destroying customer credit even though the "
                    "earliest-expiring grant should have been spent first."
                ),
                "edits": [
                    (
                        "src/tenderPlanner.js",
                        '''  const ordered = wallet.usable(asOfDay).slice().sort((left, right) => {
    return (
      left.expiresOn.localeCompare(right.expiresOn) ||
      left.issuedOn.localeCompare(right.issuedOn) ||
      left.id.localeCompare(right.id)
    );
  });
''',
                        '''  const ordered = wallet.usable(asOfDay).slice().sort((left, right) => {
    return left.issuedOn.localeCompare(right.issuedOn) || left.id.localeCompare(right.id);
  });
''',
                    ),
                ],
                "anchors": [
                    ("src/tenderPlanner.js", "left.issuedOn.localeCompare(right.issuedOn) || left.id.localeCompare(right.id);"),
                    ("src/tenderPlanner.js", "const ordered = wallet.usable(asOfDay).slice().sort((left, right) => {"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "store-credit-consumes-by-issue-date",
                    "message": (
                        "Usable grants are ordered by issue date rather than expiry date, so a longer-lived grant "
                        "is consumed while an earlier-expiring grant is left to expire."
                    ),
                    "suggestion": (
                        "Sort usable grants by expiresOn ascending, breaking ties by issuedOn and then id."
                    ),
                },
            },
        ],
    },
]
