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
