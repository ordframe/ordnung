import { runPayroll } from "./src/payrollRun.js";
import { prorateSalaryCents } from "./src/salaryProration.js";
import { weeklyPayCents } from "./src/overtimePolicy.js";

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

probe("overtime-highest-tier-cliff", async () => {
  const rule = "overtime-highest-tier-cliff";
  const rate = 2400;
  check(rule, weeklyPayCents(0, rate) === 0, "zero minutes should pay zero");
  check(rule, weeklyPayCents(2400, rate) === 96000, "first 40 hours should be straight time (96000 cents)");
  check(rule, weeklyPayCents(3000, rate) === 126000, `50-hour week should pay 126000 cents, got ${weeklyPayCents(3000, rate)}`);
  check(rule, weeklyPayCents(3001, rate) === 126060, `3001 minutes should pay 126060 cents, got ${weeklyPayCents(3001, rate)}`);
  check(rule, weeklyPayCents(3300, rate) === 144000, `55-hour week should pay 144000 cents, got ${weeklyPayCents(3300, rate)}`);
  check(rule, weeklyPayCents(1, 90) === 2, "1.5 cents should round half-up to 2 cents");
  check(rule, throws(() => weeklyPayCents(-1, rate)), "negative minutes must throw");
  check(rule, throws(() => weeklyPayCents(60, 0)), "zero hourly rate must throw");

  const run = runPayroll({
    hourly: [
      { employeeId: "e-1", minutes: 3000, hourlyRateCents: rate },
      { employeeId: "e-2", minutes: 2400, hourlyRateCents: 1800 },
    ],
  });
  check(rule, run.lines[0].payCents === 126000, `payroll run hourly line should be 126000, got ${run.lines[0].payCents}`);
  check(rule, run.lines[1].payCents === 72000, "40 hours at 18.00 should pay 72000 cents");
  check(rule, run.totalCents === 198000, `payroll run total should be 198000, got ${run.totalCents}`);
});

probe("proration-rounded-daily-rate", async () => {
  const rule = "proration-rounded-daily-rate";
  check(rule, prorateSalaryCents(500001, 21, 18) === 428572, `18/21 of 500001 should be 428572 cents, got ${prorateSalaryCents(500001, 21, 18)}`);
  check(rule, prorateSalaryCents(500001, 21, 21) === 500001, "a full month should pay the full base salary");
  check(rule, prorateSalaryCents(500001, 21, 0) === 0, "zero attended days should pay zero");
  check(rule, prorateSalaryCents(101, 2, 1) === 51, "50.5 cents should round half-up to 51");
  check(rule, prorateSalaryCents(100, 3, 1) === 33, "33.333 cents should round to 33");
  check(rule, throws(() => prorateSalaryCents(500001, 0, 0)), "zero scheduled days must throw");
  check(rule, throws(() => prorateSalaryCents(500001, 21, 22)), "more attended days than scheduled must throw");

  const run = runPayroll({
    salaried: [
      { employeeId: "s-1", monthlyBaseCents: 500001, scheduledDays: 21, attendedDays: 18 },
      { employeeId: "s-2", monthlyBaseCents: 420000, scheduledDays: 20, attendedDays: 20 },
    ],
  });
  check(rule, run.lines[0].payCents === 428572, `salaried payroll line should be 428572, got ${run.lines[0].payCents}`);
  check(rule, run.lines[1].payCents === 420000, "full-attendance salaried line should equal base salary");
  check(rule, run.totalCents === 848572, `salaried run total should be 848572, got ${run.totalCents}`);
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
