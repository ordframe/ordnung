import { BenefitLedger } from "./src/benefitLedger.ts";
import { assessClaim } from "./src/claimAssessment.ts";

const SELECTED_RULE = process.env.ORDNUNG_CHECK_RULE ?? "";

function check(rule, condition, message) {
  if (SELECTED_RULE && rule !== SELECTED_RULE) return;
  if (!condition) {
    console.log(`CHECK_FAIL: ${rule}: ${message}`);
    process.exit(1);
  }
}

function throws(fn) {
  try {
    fn();
    return false;
  } catch {
    return true;
  }
}

const probes = [];
function probe(rule, run) {
  probes.push({ rule, run });
}

probe("coinsurance-before-deductible", async () => {
  const rule = "coinsurance-before-deductible";
  const terms = { annualLimitCents: 1_000_000, annualDeductibleCents: 50_000, coverageBps: 8_000 };
  const assessment = assessClaim(200_000, 50_000, terms);
  check(rule, assessment.deductibleAppliedCents === 50_000, "deductible applied should be 50000");
  check(rule, assessment.coveredCents === 150_000, `covered cents should be 150000, got ${assessment.coveredCents}`);
  check(rule, assessment.rawBenefitCents === 120_000, `80% of 150000 should be 120000, got ${assessment.rawBenefitCents}`);

  const ledger = new BenefitLedger(terms);
  const decision = ledger.adjudicate(200_000);
  check(rule, decision.deductibleAppliedCents === 50_000, "ledger should apply the remaining deductible");
  check(rule, decision.rawBenefitCents === 120_000, `ledger raw benefit should be 120000, got ${decision.rawBenefitCents}`);
  check(rule, decision.paidBenefitCents === 120_000, `ledger paid benefit should be 120000, got ${decision.paidBenefitCents}`);
  check(rule, decision.memberShareCents === 80_000, `member share should be 80000, got ${decision.memberShareCents}`);
  check(rule, ledger.paidToDateCents === 120_000 && ledger.remainingDeductibleCents === 0, "one claim should meet the deductible and record 120000 paid");

  const belowDeductible = assessClaim(30_000, 50_000, terms);
  check(rule, belowDeductible.deductibleAppliedCents === 30_000 && belowDeductible.rawBenefitCents === 0, "claim below remaining deductible pays nothing");
  const afterDeductible = assessClaim(100_000, 0, terms);
  check(rule, afterDeductible.rawBenefitCents === 80_000, "once deductible is met, 80% of eligible expense is payable");
  const roundingTerms = { annualLimitCents: 1_000_000, annualDeductibleCents: 0, coverageBps: 5_000 };
  check(rule, assessClaim(33_333, 0, roundingTerms).rawBenefitCents === 16_667, "16666.5 cents of coinsurance should round half-up to 16667");
  check(rule, throws(() => assessClaim(-1, 0, terms)), "negative eligible expense must throw");
  check(rule, throws(() => assessClaim(1_000, -1, terms)), "negative remaining deductible must throw");
});

probe("annual-cap-overwritten-not-accumulated", async () => {
  const rule = "annual-cap-overwritten-not-accumulated";
  const terms = { annualLimitCents: 100_000, annualDeductibleCents: 50_000, coverageBps: 10_000 };
  const ledger = new BenefitLedger(terms);
  const first = ledger.adjudicate(110_000);
  check(
    rule,
    first.deductibleAppliedCents === 50_000 &&
      first.rawBenefitCents === 60_000 &&
      first.paidBenefitCents === 60_000 &&
      first.memberShareCents === 50_000,
    `first claim should pay 60000 after 50000 deductible, got ${JSON.stringify(first)}`,
  );
  check(rule, ledger.paidToDateCents === 60_000, `paid to date after first claim should be 60000, got ${ledger.paidToDateCents}`);
  check(rule, ledger.remainingLimitCents === 40_000, `remaining annual limit should be 40000, got ${ledger.remainingLimitCents}`);
  check(rule, ledger.remainingDeductibleCents === 0, "deductible should be fully met after first claim");

  const second = ledger.adjudicate(80_000);
  check(rule, second.deductibleAppliedCents === 0 && second.rawBenefitCents === 80_000, "second claim has no deductible and raw benefit 80000");
  check(rule, second.paidBenefitCents === 40_000, `second claim should be capped at 40000, got ${second.paidBenefitCents}`);
  check(rule, second.memberShareCents === 40_000, `member share on second claim should be 40000, got ${second.memberShareCents}`);
  check(rule, ledger.paidToDateCents === 100_000, `paid to date after second claim should be 100000, got ${ledger.paidToDateCents}`);
  check(rule, ledger.remainingLimitCents === 0, `remaining annual limit after second claim should be 0, got ${ledger.remainingLimitCents}`);

  const third = ledger.adjudicate(30_000);
  check(rule, third.rawBenefitCents === 30_000, "third claim raw benefit should be 30000");
  check(rule, third.paidBenefitCents === 0, `third claim after cap should pay 0, got ${third.paidBenefitCents}`);
  check(rule, third.memberShareCents === 30_000, "third claim member share should equal eligible expense once cap is exhausted");
  check(rule, ledger.paidToDateCents === 100_000, `total paid benefits must stay at 100000, got ${ledger.paidToDateCents}`);
  check(rule, first.paidBenefitCents + second.paidBenefitCents + third.paidBenefitCents === 100_000, "sum of paid benefits must not exceed annual limit");
  check(rule, throws(() => new BenefitLedger({ annualLimitCents: 0, annualDeductibleCents: 0, coverageBps: 8_000 })), "zero annual limit must throw");
  check(rule, throws(() => new BenefitLedger({ annualLimitCents: 100_000, annualDeductibleCents: 0, coverageBps: 10_001 })), "coinsurance above 100% must throw");
});

async function main() {
  let ran = 0;
  for (const { rule, run } of probes) {
    if (SELECTED_RULE && rule !== SELECTED_RULE) continue;
    ran += 1;
    try {
      await run();
    } catch (error) {
      console.log(`CHECK_ERROR: ${rule}: unexpected exception: ${error?.stack ?? error}`);
      process.exit(2);
    }
  }
  if (SELECTED_RULE) {
    if (ran === 0) {
      console.log(`CHECK_ERROR: ${SELECTED_RULE}: no such probe`);
      process.exit(2);
    }
    console.log(`CHECK_NO_FAILURE: ${SELECTED_RULE}`);
    process.exit(0);
  }
  console.log("CHECK_OK");
}

await main();
