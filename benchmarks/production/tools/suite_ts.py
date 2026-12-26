def _s(body):
    return body.strip("\n") + "\n"


CASES = [
    {
        "id": "ts-booking-stay-cancellation",
        "title": "Back-to-back hotel stays conflict and late cancellation charges the whole stay",
        "language": "typescript",
        "category": "bookings",
        "tags": ["dates", "half-open-interval", "cancellation", "multi-defect"],
        "fix_summary": (
            "Use strict overlap comparisons for half-open stays so checkout day can be the next check-in, "
            "and charge one night (not the full stay) for cancellations after the 48-hour deadline but before check-in."
        ),
        "files": {
            "src/stayCalendar.ts": _s(r'''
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
    parseDay(a.checkIn) < parseDay(b.checkOut) &&
    parseDay(b.checkIn) < parseDay(a.checkOut)
  );
}
'''),
            "src/cancellationPolicy.ts": _s(r'''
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
    return booking.nightlyRateCents;
  }
  return totalCents;
}
'''),
            "src/bookingService.ts": _s(r'''
import { staysOverlap, nights, type Stay } from "./stayCalendar.ts";
import { cancellationFeeCents, type Booking } from "./cancellationPolicy.ts";

export interface RoomBooking extends Booking {
  readonly totalCents: number;
}

/**
 * Room inventory and cancellation quotes.
 *
 * reserve() rejects an overlapping stay with ROOM_UNAVAILABLE and leaves the
 * inventory unchanged. It returns totalCents for all nights. cancellationFee()
 * applies the cancellation policy to a booking.
 */
export class BookingService {
  private readonly stays: Stay[];

  constructor(existingStays: readonly Stay[] = []) {
    this.stays = existingStays.map((stay) => ({ ...stay }));
  }

  quote(stay: Stay, nightlyRateCents: number): number {
    if (!Number.isInteger(nightlyRateCents) || nightlyRateCents <= 0) {
      throw new RangeError("nightlyRateCents must be a positive integer");
    }
    return nightlyRateCents * nights(stay);
  }

  reserve(request: Stay, nightlyRateCents: number): RoomBooking {
    const totalCents = this.quote(request, nightlyRateCents);
    if (this.stays.some((stay) => staysOverlap(stay, request))) {
      throw new Error("ROOM_UNAVAILABLE");
    }
    const booking: RoomBooking = {
      stay: { ...request },
      nightlyRateCents,
      totalCents,
    };
    this.stays.push(booking.stay);
    return booking;
  }

  cancellationFee(booking: Booking, requestedAtMs: number): number {
    return cancellationFeeCents(booking, requestedAtMs);
  }
}
'''),
        },
        "defects": [
            {
                "rule": "stay-overlap-includes-checkout",
                "summary": (
                    "staysOverlap uses <= for both comparisons, so a stay is treated as overlapping another when "
                    "one checks out on the day the other checks in. A room with a 2026-05-10 to 2026-05-13 booking "
                    "rejects a valid 2026-05-13 to 2026-05-15 arrival with ROOM_UNAVAILABLE."
                ),
                "edits": [
                    (
                        "src/stayCalendar.ts",
                        '''  return (
    parseDay(a.checkIn) < parseDay(b.checkOut) &&
    parseDay(b.checkIn) < parseDay(a.checkOut)
  );
''',
                        '''  return (
    parseDay(a.checkIn) <= parseDay(b.checkOut) &&
    parseDay(b.checkIn) <= parseDay(a.checkOut)
  );
''',
                    ),
                ],
                "anchors": [
                    ("src/stayCalendar.ts", "parseDay(a.checkIn) <= parseDay(b.checkOut) &&"),
                    ("src/stayCalendar.ts", "parseDay(b.checkIn) <= parseDay(a.checkOut)"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "stay-overlap-includes-checkout",
                    "message": (
                        "Overlap is tested inclusively at checkOut, so back-to-back stays where one checks out on "
                        "the other's check-in day are reported as conflicting."
                    ),
                    "suggestion": (
                        "Use strict inequalities: a.checkIn < b.checkOut && b.checkIn < a.checkOut."
                    ),
                },
            },
            {
                "rule": "late-cancellation-charges-total-stay",
                "summary": (
                    "For a cancellation after the 48-hour free window but before check-in, cancellationFeeCents "
                    "returns the full stay total instead of one night. A three-night booking cancelled 47 hours "
                    "before arrival is charged three nights' fee rather than the contracted one-night fee."
                ),
                "edits": [
                    (
                        "src/cancellationPolicy.ts",
                        '''  if (requestedAtMs < checkInMs) {
    return booking.nightlyRateCents;
  }
  return totalCents;
''',
                        '''  if (requestedAtMs < checkInMs) {
    const lateFeeCents = booking.nightlyRateCents * nights(booking.stay);
    return lateFeeCents;
  }
  return totalCents;
''',
                    ),
                ],
                "anchors": [
                    ("src/cancellationPolicy.ts", "const lateFeeCents = booking.nightlyRateCents * nights(booking.stay);"),
                    ("src/cancellationPolicy.ts", "return lateFeeCents;"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "late-cancellation-charges-total-stay",
                    "message": (
                        "The after-deadline, before-check-in branch charges the total price of all nights instead "
                        "of the single-night late cancellation fee."
                    ),
                    "suggestion": "Return booking.nightlyRateCents for requests strictly before check-in after the free window.",
                },
            },
        ],
    },
    {
        "id": "ts-insurance-deductible-benefit-cap",
        "title": "Claim coinsurance is applied before the deductible and the annual benefit cap is overwritten per claim",
        "language": "typescript",
        "category": "insurance",
        "tags": ["money", "deductible", "aggregate-cap", "state", "multi-defect"],
        "fix_summary": (
            "Subtract the remaining deductible from eligible expense before applying coinsurance, and add each "
            "paid benefit to (rather than replace) the policy-year paid total."
        ),
        "files": {
            "src/policyTerms.ts": _s(r'''
/**
 * Annual benefit terms for one policy year. Amounts are whole cents.
 * coverageBps is the insurer's share of eligible expense above the deductible
 * (8000 means 80%; 10000 means 100%).
 */
export interface PolicyTerms {
  readonly annualLimitCents: number;
  readonly annualDeductibleCents: number;
  readonly coverageBps: number;
}

export function roundRatioHalfUp(numerator: number, denominator: number): number {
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

export function validateTerms(terms: PolicyTerms): void {
  if (!Number.isInteger(terms.annualLimitCents) || terms.annualLimitCents <= 0) {
    throw new RangeError("annualLimitCents must be a positive integer");
  }
  if (!Number.isInteger(terms.annualDeductibleCents) || terms.annualDeductibleCents < 0) {
    throw new RangeError("annualDeductibleCents must be a non-negative integer");
  }
  if (!Number.isInteger(terms.coverageBps) || terms.coverageBps < 0 || terms.coverageBps > 10000) {
    throw new RangeError("coverageBps must be an integer between 0 and 10000");
  }
}
'''),
            "src/claimAssessment.ts": _s(r'''
import { roundRatioHalfUp, validateTerms, type PolicyTerms } from "./policyTerms.ts";

export interface ClaimAssessment {
  readonly deductibleAppliedCents: number;
  readonly coveredCents: number;
  readonly rawBenefitCents: number;
}

/**
 * Assesses eligible expense for one claim before the annual limit is applied.
 *
 * The member first absorbs eligible expense up to remainingDeductibleCents.
 * The insurer then pays coverageBps of the excess above that deductible,
 * rounded half-up once to whole cents. If the claim is smaller than the
 * remaining deductible, no benefit is payable.
 */
export function assessClaim(
  eligibleCents: number,
  remainingDeductibleCents: number,
  terms: PolicyTerms,
): ClaimAssessment {
  if (!Number.isInteger(eligibleCents) || eligibleCents < 0) {
    throw new RangeError("eligibleCents must be a non-negative integer");
  }
  if (!Number.isInteger(remainingDeductibleCents) || remainingDeductibleCents < 0) {
    throw new RangeError("remainingDeductibleCents must be a non-negative integer");
  }
  validateTerms(terms);
  const deductibleAppliedCents = Math.min(eligibleCents, remainingDeductibleCents);
  const coveredCents = eligibleCents - deductibleAppliedCents;
  const rawBenefitCents = roundRatioHalfUp(coveredCents * terms.coverageBps, 10000);
  return { deductibleAppliedCents, coveredCents, rawBenefitCents };
}
'''),
            "src/benefitLedger.ts": _s(r'''
import { assessClaim } from "./claimAssessment.ts";
import { validateTerms, type PolicyTerms } from "./policyTerms.ts";

export interface ClaimDecision {
  readonly eligibleCents: number;
  readonly deductibleAppliedCents: number;
  readonly coveredCents: number;
  readonly rawBenefitCents: number;
  readonly paidBenefitCents: number;
  readonly memberShareCents: number;
}

/**
 * Tracks one policy year.
 *
 * Each adjudicated claim consumes the remaining annual deductible and adds its
 * paid benefit to the year-to-date total. Cumulative benefits paid across all
 * claims in the year never exceed annualLimitCents: a claim whose raw benefit
 * exceeds the remaining limit is paid only up to that remaining limit. The
 * member share is eligible expense minus the benefit actually paid. Claims are
 * processed in the order adjudicate() is called.
 */
export class BenefitLedger {
  private readonly terms: PolicyTerms;
  private paidCents = 0;
  private deductibleMetCents = 0;

  constructor(terms: PolicyTerms) {
    validateTerms(terms);
    this.terms = { ...terms };
  }

  get paidToDateCents(): number {
    return this.paidCents;
  }

  get remainingLimitCents(): number {
    return this.terms.annualLimitCents - this.paidCents;
  }

  get remainingDeductibleCents(): number {
    return Math.max(0, this.terms.annualDeductibleCents - this.deductibleMetCents);
  }

  adjudicate(eligibleCents: number): ClaimDecision {
    if (!Number.isInteger(eligibleCents) || eligibleCents < 0) {
      throw new RangeError("eligibleCents must be a non-negative integer");
    }
    const assessment = assessClaim(eligibleCents, this.remainingDeductibleCents, this.terms);
    const paidBenefitCents = Math.min(assessment.rawBenefitCents, this.remainingLimitCents);
    this.deductibleMetCents += assessment.deductibleAppliedCents;
    this.paidCents += paidBenefitCents;
    return {
      eligibleCents,
      ...assessment,
      paidBenefitCents,
      memberShareCents: eligibleCents - paidBenefitCents,
    };
  }
}
'''),
        },
        "defects": [
            {
                "rule": "coinsurance-before-deductible",
                "summary": (
                    "assessClaim computes coinsurance on the full eligible expense and then subtracts the "
                    "deductible, instead of subtracting the deductible before applying the coverage percentage. "
                    "On a 2000.00 EUR claim with a 500.00 EUR deductible and 80% coverage, it approves 1100.00 EUR "
                    "instead of 1200.00 EUR."
                ),
                "edits": [
                    (
                        "src/claimAssessment.ts",
                        '''  const coveredCents = eligibleCents - deductibleAppliedCents;
  const rawBenefitCents = roundRatioHalfUp(coveredCents * terms.coverageBps, 10000);
''',
                        '''  const coveredCents = eligibleCents - deductibleAppliedCents;
  const coinsuredCents = roundRatioHalfUp(eligibleCents * terms.coverageBps, 10000);
  const rawBenefitCents = Math.max(0, coinsuredCents - deductibleAppliedCents);
''',
                    ),
                ],
                "anchors": [
                    ("src/claimAssessment.ts", "const coinsuredCents = roundRatioHalfUp(eligibleCents * terms.coverageBps, 10000);"),
                    ("src/claimAssessment.ts", "const rawBenefitCents = Math.max(0, coinsuredCents - deductibleAppliedCents);"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "coinsurance-before-deductible",
                    "message": (
                        "Coinsurance is calculated on eligibleCents before the deductible is removed, so the "
                        "member share and insurer benefit are wrong whenever coverage is below 100%."
                    ),
                    "suggestion": (
                        "Apply coverageBps to coveredCents (eligible minus deductible applied), then round half-up."
                    ),
                },
            },
            {
                "rule": "annual-cap-overwritten-not-accumulated",
                "summary": (
                    "BenefitLedger.adjudicate assigns this.paidCents = paidBenefitCents instead of adding to it. "
                    "After an initial 600.00 EUR benefit and a second claim limited to the remaining 400.00 EUR, "
                    "paidToDateCents falls back to 400.00 EUR and a third claim is paid another 300.00 EUR, "
                    "exceeding the 1000.00 EUR annual limit."
                ),
                "edits": [
                    (
                        "src/benefitLedger.ts",
                        "    this.paidCents += paidBenefitCents;",
                        "    this.paidCents = paidBenefitCents;",
                    ),
                ],
                "anchors": [
                    ("src/benefitLedger.ts", "this.paidCents = paidBenefitCents;"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "annual-cap-overwritten-not-accumulated",
                    "message": (
                        "The year-to-date paid amount is replaced by the current claim's payment rather than "
                        "incremented, so the remaining annual limit resets and total benefits exceed the cap."
                    ),
                    "suggestion": "Accumulate this.paidCents += paidBenefitCents before computing later remaining limits.",
                },
            },
        ],
    },
    {
        "id": "ts-vat-group-rounding",
        "title": "VAT on gross prices is rounded line by line instead of once per rate group",
        "language": "typescript",
        "category": "tax",
        "tags": ["tax", "rounding", "grouping", "money"],
        "fix_summary": "Pool gross amounts by VAT rate and round VAT once per rate group before deriving net amounts.",
        "files": {
            "src/invoiceLines.ts": _s(r'''
/**
 * Gross (VAT-inclusive) invoice lines.
 *
 * rateBps is the VAT rate in basis points (1900 = 19%, 700 = 7%). A rate group
 * contains every line sharing the same rateBps.
 */
export interface GrossLine {
  readonly description: string;
  readonly grossCents: number;
  readonly rateBps: number;
}

export interface VatGroup {
  readonly rateBps: number;
  readonly grossCents: number;
  readonly netCents: number;
  readonly vatCents: number;
}

export function validateLines(lines: readonly GrossLine[]): void {
  if (!Array.isArray(lines)) {
    throw new TypeError("lines must be an array");
  }
  for (const line of lines) {
    if (!line || typeof line.description !== "string" || line.description.length === 0) {
      throw new TypeError("each invoice line needs a description");
    }
    if (!Number.isInteger(line.grossCents) || line.grossCents < 0) {
      throw new RangeError("grossCents must be a non-negative integer");
    }
    if (!Number.isInteger(line.rateBps) || line.rateBps < 0 || line.rateBps > 10000) {
      throw new RangeError("rateBps must be an integer between 0 and 10000");
    }
  }
}

export function groupGrossByRate(lines: readonly GrossLine[]): Map<number, number> {
  const grouped = new Map<number, number>();
  for (const line of lines) {
    grouped.set(line.rateBps, (grouped.get(line.rateBps) ?? 0) + line.grossCents);
  }
  return grouped;
}
'''),
            "src/vatSummary.ts": _s(r'''
import { groupGrossByRate, validateLines, type GrossLine, type VatGroup } from "./invoiceLines.ts";

export interface VatSummary {
  readonly groups: VatGroup[];
  readonly grossTotalCents: number;
  readonly vatTotalCents: number;
  readonly netTotalCents: number;
}

/**
 * VAT summary for gross (VAT-inclusive) prices.
 *
 * Lines are pooled by rateBps. For each rate group, VAT is computed once on
 * the group's combined gross amount:
 *
 *   vat = round-half-up(gross * rateBps / (10000 + rateBps))
 *   net = gross - vat
 *
 * Groups are returned in ascending rateBps order. Totals are sums of the
 * group values; an empty invoice has no groups and zero totals.
 */
export function roundRatioHalfUp(numerator: number, denominator: number): number {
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

export function summarizeVat(lines: readonly GrossLine[]): VatSummary {
  validateLines(lines);
  const grouped = groupGrossByRate(lines);
  const groups: VatGroup[] = [];
  for (const rateBps of [...grouped.keys()].sort((left, right) => left - right)) {
    const grossCents = grouped.get(rateBps)!;
    const vatCents = roundRatioHalfUp(grossCents * rateBps, 10000 + rateBps);
    groups.push({ rateBps, grossCents, vatCents, netCents: grossCents - vatCents });
  }
  const grossTotalCents = groups.reduce((sum, group) => sum + group.grossCents, 0);
  const vatTotalCents = groups.reduce((sum, group) => sum + group.vatCents, 0);
  return {
    groups,
    grossTotalCents,
    vatTotalCents,
    netTotalCents: grossTotalCents - vatTotalCents,
  };
}
'''),
        },
        "defects": [
            {
                "rule": "vat-rounded-per-line",
                "summary": (
                    "summarizeVat calculates and rounds VAT for each line separately, then adds the rounded "
                    "amounts per rate. Three 1.00 EUR lines at 7% yield 0.21 EUR VAT line by line but only "
                    "0.20 EUR when the 3.00 EUR group is rounded once, so group VAT, net and the customer "
                    "invoice differ from the contracted group calculation."
                ),
                "edits": [
                    (
                        "src/vatSummary.ts",
                        '''  const grouped = groupGrossByRate(lines);
  const groups: VatGroup[] = [];
  for (const rateBps of [...grouped.keys()].sort((left, right) => left - right)) {
    const grossCents = grouped.get(rateBps)!;
    const vatCents = roundRatioHalfUp(grossCents * rateBps, 10000 + rateBps);
    groups.push({ rateBps, grossCents, vatCents, netCents: grossCents - vatCents });
  }
''',
                        '''  const grouped = groupGrossByRate(lines);
  const vatByRate = new Map<number, number>();
  for (const line of lines) {
    const vatCents = roundRatioHalfUp(line.grossCents * line.rateBps, 10000 + line.rateBps);
    vatByRate.set(line.rateBps, (vatByRate.get(line.rateBps) ?? 0) + vatCents);
  }
  const groups: VatGroup[] = [];
  for (const rateBps of [...grouped.keys()].sort((left, right) => left - right)) {
    const grossCents = grouped.get(rateBps)!;
    const vatCents = vatByRate.get(rateBps)!;
    groups.push({ rateBps, grossCents, vatCents, netCents: grossCents - vatCents });
  }
''',
                    ),
                ],
                "anchors": [
                    ("src/vatSummary.ts", "const vatCents = roundRatioHalfUp(line.grossCents * line.rateBps, 10000 + line.rateBps);"),
                    ("src/vatSummary.ts", "vatByRate.set(line.rateBps, (vatByRate.get(line.rateBps) ?? 0) + vatCents);"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "vat-rounded-per-line",
                    "message": (
                        "VAT is rounded for each invoice line and the rounded values are accumulated, instead of "
                        "pooling each VAT rate group and rounding the group VAT once."
                    ),
                    "suggestion": (
                        "Use each rate group's combined grossCents in the VAT formula, round once per group, and "
                        "derive netCents as grossCents minus vatCents."
                    ),
                },
            },
        ],
    },
    {
        "id": "ts-checkout-rate-limit-boundary",
        "title": "Sliding-window rate limiter keeps requests that sit exactly on the window boundary",
        "language": "typescript",
        "category": "rate-limiting",
        "tags": ["time", "boundary", "sliding-window", "rate-limit"],
        "fix_summary": "Evict admitted timestamps at or before nowMs - windowMs so the window is half-open (cutoff, nowMs].",
        "files": {
            "src/slidingWindow.ts": _s(r'''
export interface RateRule {
  readonly limit: number;
  readonly windowMs: number;
}

export interface AdmissionDecision {
  readonly allowed: boolean;
  readonly retryAfterMs: number;
  readonly remaining: number;
}

/**
 * Sliding-window admission log for one key.
 *
 * A request at monotonic timestamp nowMs is admitted only when fewer than
 * limit requests have been admitted in the half-open window
 * (nowMs - windowMs, nowMs]. A timestamp exactly equal to nowMs - windowMs
 * has left the window and does not count. Timestamps must be non-decreasing.
 * A denied request reports the milliseconds until the oldest retained entry
 * leaves the window, and does not itself enter the log.
 */
export class SlidingWindow {
  private readonly limit: number;
  private readonly windowMs: number;
  private readonly admitted: number[] = [];

  constructor(limit: number, windowMs: number) {
    if (!Number.isInteger(limit) || limit < 1) {
      throw new RangeError("limit must be a positive integer");
    }
    if (!Number.isInteger(windowMs) || windowMs < 1) {
      throw new RangeError("windowMs must be a positive integer");
    }
    this.limit = limit;
    this.windowMs = windowMs;
  }

  tryAcquire(nowMs: number): AdmissionDecision {
    if (!Number.isFinite(nowMs)) {
      throw new RangeError("nowMs must be a finite timestamp");
    }
    if (this.admitted.length > 0 && nowMs < this.admitted[this.admitted.length - 1]) {
      throw new RangeError("nowMs must be non-decreasing");
    }
    const cutoff = nowMs - this.windowMs;
    while (this.admitted.length > 0 && this.admitted[0] <= cutoff) {
      this.admitted.shift();
    }
    if (this.admitted.length < this.limit) {
      this.admitted.push(nowMs);
      return { allowed: true, retryAfterMs: 0, remaining: this.limit - this.admitted.length };
    }
    const oldest = this.admitted[0];
    return { allowed: false, retryAfterMs: oldest + this.windowMs - nowMs, remaining: 0 };
  }
}
'''),
            "src/checkoutRatePolicy.ts": _s(r'''
import { SlidingWindow, type AdmissionDecision, type RateRule } from "./slidingWindow.ts";

/**
 * Per-merchant checkout admission.
 *
 * Each merchant has an independent sliding window. Merchants listed in
 * overrides use their own limit and windowMs; all others use defaultRule.
 * Window semantics are exactly those of SlidingWindow.tryAcquire: the retained
 * window is (nowMs - windowMs, nowMs]. A request denied for a merchant does
 * not consume capacity for that merchant or any other merchant.
 */
export class CheckoutRatePolicy {
  private readonly defaultRule: RateRule;
  private readonly overrides: Map<string, RateRule>;
  private readonly windows: Map<string, SlidingWindow>;

  constructor(defaultRule: RateRule, overrides: Record<string, RateRule> = {}) {
    new SlidingWindow(defaultRule.limit, defaultRule.windowMs);
    this.defaultRule = { ...defaultRule };
    const entries: Array<[string, RateRule]> = [];
    for (const [merchantId, rule] of Object.entries(overrides)) {
      new SlidingWindow(rule.limit, rule.windowMs);
      entries.push([merchantId, { ...rule }]);
    }
    this.overrides = new Map(entries);
    this.windows = new Map();
  }

  acquire(merchantId: string, nowMs: number): AdmissionDecision {
    if (typeof merchantId !== "string" || merchantId.length === 0) {
      throw new TypeError("merchantId must be a non-empty string");
    }
    let window = this.windows.get(merchantId);
    if (!window) {
      const rule = this.overrides.get(merchantId) ?? this.defaultRule;
      window = new SlidingWindow(rule.limit, rule.windowMs);
      this.windows.set(merchantId, window);
    }
    return window.tryAcquire(nowMs);
  }
}
'''),
        },
        "defects": [
            {
                "rule": "sliding-window-retains-cutoff",
                "summary": (
                    "SlidingWindow evicts only timestamps strictly older than cutoff (shift while < cutoff), "
                    "so an entry exactly windowMs old still occupies a slot. With limit 2 and a 1000 ms window, "
                    "requests at t=0 and t=500 cause a valid request at t=1000 to be denied with retryAfterMs 0, "
                    "although t=0 has just left the half-open window (0, 1000]."
                ),
                "edits": [
                    (
                        "src/slidingWindow.ts",
                        "    while (this.admitted.length > 0 && this.admitted[0] <= cutoff) {",
                        "    while (this.admitted.length > 0 && this.admitted[0] < cutoff) {",
                    ),
                ],
                "anchors": [
                    ("src/slidingWindow.ts", "while (this.admitted.length > 0 && this.admitted[0] < cutoff) {"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "sliding-window-retains-cutoff",
                    "message": (
                        "Entries equal to the cutoff are retained even though the window (nowMs - windowMs, nowMs] "
                        "excludes them, so requests at the boundary are wrongly rejected (with a zero retry delay)."
                    ),
                    "suggestion": "Evict every admitted timestamp <= nowMs - windowMs before checking capacity.",
                },
            },
        ],
    },
    {
        "id": "ts-document-acl-deny-precedence",
        "title": "Document authorizer grants access on the first allow rule and bypasses explicit deny",
        "language": "typescript",
        "category": "authorization",
        "tags": ["access-control", "wildcards", "expiry", "deny-overrides"],
        "fix_summary": "Scan every matching rule, reject immediately on any matching deny, and grant only if at least one allow matched.",
        "files": {
            "src/accessPolicy.ts": _s(r'''
/**
 * Access-control rule model for document operations.
 *
 * A rule matches a request when all of these hold:
 * - rule.role is "*" or equals request.role;
 * - rule.action is "*" or equals request.action;
 * - rule.resource equals request.resource, or rule.resource ends with ":*" and
 *   request.resource starts with the prefix through the colon. For example
 *   "documents:*" matches "documents:read" and "documents:delete", but not
 *   "documents2:read";
 * - the rule is active: expiresAtMs is null or expiresAtMs > request.nowMs.
 * A rule with expiresAtMs exactly equal to nowMs is already expired.
 */
export interface AccessRule {
  readonly effect: "allow" | "deny";
  readonly role: string;
  readonly action: string;
  readonly resource: string;
  readonly expiresAtMs: number | null;
}

export interface AccessRequest {
  readonly role: string;
  readonly action: string;
  readonly resource: string;
  readonly nowMs: number;
}

export function isRuleActive(rule: AccessRule, nowMs: number): boolean {
  return rule.expiresAtMs === null || rule.expiresAtMs > nowMs;
}

export function ruleMatches(rule: AccessRule, request: AccessRequest): boolean {
  if (!isRuleActive(rule, request.nowMs)) return false;
  if (rule.role !== "*" && rule.role !== request.role) return false;
  if (rule.action !== "*" && rule.action !== request.action) return false;
  if (rule.resource === request.resource) return true;
  if (rule.resource.endsWith(":*")) {
    const prefix = rule.resource.slice(0, -1);
    return request.resource.startsWith(prefix);
  }
  return false;
}
'''),
            "src/documentAuthorizer.ts": _s(r'''
import { ruleMatches, type AccessRequest, type AccessRule } from "./accessPolicy.ts";

/**
 * Evaluates document access with explicit deny precedence.
 *
 * Access is granted only when at least one active matching rule has effect
 * "allow" and no active matching rule has effect "deny". Any matching deny
 * wins over every matching allow, regardless of rule order. A request with
 * no matching active rule is denied.
 */
export class DocumentAuthorizer {
  private readonly rules: AccessRule[];

  constructor(rules: readonly AccessRule[]) {
    this.rules = rules.map((rule) => ({ ...rule }));
  }

  canAccess(request: AccessRequest): boolean {
    let hasAllow = false;
    for (const rule of this.rules) {
      if (!ruleMatches(rule, request)) continue;
      if (rule.effect === "deny") return false;
      hasAllow = true;
    }
    return hasAllow;
  }
}
'''),
        },
        "defects": [
            {
                "rule": "allow-short-circuits-before-deny",
                "summary": (
                    "DocumentAuthorizer.canAccess returns true as soon as any matching allow rule is seen and "
                    "never evaluates later or competing deny rules. An editor with a wildcard allow on "
                    "documents:* and an explicit deny on documents:delete is therefore allowed to delete, even "
                    "when the deny rule appears before or after the allow."
                ),
                "edits": [
                    (
                        "src/documentAuthorizer.ts",
                        '''  canAccess(request: AccessRequest): boolean {
    let hasAllow = false;
    for (const rule of this.rules) {
      if (!ruleMatches(rule, request)) continue;
      if (rule.effect === "deny") return false;
      hasAllow = true;
    }
    return hasAllow;
  }
''',
                        '''  canAccess(request: AccessRequest): boolean {
    for (const rule of this.rules) {
      if (ruleMatches(rule, request) && rule.effect === "allow") {
        return true;
      }
    }
    return false;
  }
''',
                    ),
                ],
                "anchors": [
                    ("src/documentAuthorizer.ts", "if (ruleMatches(rule, request) && rule.effect === \"allow\") {"),
                    ("src/documentAuthorizer.ts", "return true;"),
                ],
                "oracle": {
                    "severity": "error",
                    "rule": "allow-short-circuits-before-deny",
                    "message": (
                        "The loop returns true on the first matching allow and ignores all deny rules, so "
                        "explicit denies fail to block allowed roles and actions."
                    ),
                    "suggestion": (
                        "Evaluate every matching rule, return false on any matching deny, and return true only "
                        "after the loop if at least one allow matched."
                    ),
                },
            },
        ],
    },
]
