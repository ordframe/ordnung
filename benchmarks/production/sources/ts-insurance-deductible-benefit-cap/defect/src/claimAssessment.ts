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
  const coinsuredCents = roundRatioHalfUp(eligibleCents * terms.coverageBps, 10000);
  const rawBenefitCents = Math.max(0, coinsuredCents - deductibleAppliedCents);
  return { deductibleAppliedCents, coveredCents, rawBenefitCents };
}
