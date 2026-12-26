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
  const grossTotalCents = groups.reduce((sum, group) => sum + group.grossCents, 0);
  const vatTotalCents = groups.reduce((sum, group) => sum + group.vatCents, 0);
  return {
    groups,
    grossTotalCents,
    vatTotalCents,
    netTotalCents: grossTotalCents - vatTotalCents,
  };
}
