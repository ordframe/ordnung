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
