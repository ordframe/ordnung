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
