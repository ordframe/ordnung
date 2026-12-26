import { CreditWallet } from "./src/creditWallet.js";
import { planStoreCreditTender } from "./src/tenderPlanner.js";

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

function grants() {
  return [
    { id: "cr-a", issuedOn: "2026-01-05", expiresOn: "2026-03-31", remainingCents: 10000 },
    { id: "cr-b", issuedOn: "2026-02-01", expiresOn: "2026-02-28", remainingCents: 6000 },
    { id: "cr-c", issuedOn: "2026-02-02", expiresOn: "2026-02-28", remainingCents: 2000 },
    { id: "cr-d", issuedOn: "2026-02-02", expiresOn: "2026-02-28", remainingCents: 1500 },
    { id: "cr-e", issuedOn: "2026-01-20", expiresOn: "2026-02-09", remainingCents: 5000 },
    { id: "cr-f", issuedOn: "2026-01-21", expiresOn: "2026-02-10", remainingCents: 1000 },
  ];
}

function expectAllocations(rule, actual, expected) {
  check(
    rule,
    actual.length === expected.length,
    `expected ${expected.length} allocations ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`,
  );
  for (let index = 0; index < expected.length; index += 1) {
    check(
      rule,
      actual[index].grantId === expected[index][0] && actual[index].amountCents === expected[index][1],
      `allocation ${index} should be ${expected[index][0]}:${expected[index][1]}, got ${actual[index].grantId}:${actual[index].amountCents}`,
    );
  }
}

const probes = [];
function probe(rule, run) {
  probes.push({ rule, run });
}

probe("store-credit-consumes-by-issue-date", async () => {
  const rule = "store-credit-consumes-by-issue-date";
  const wallet = new CreditWallet(grants());
  check(rule, wallet.balance("2026-02-09") === 25500, `usable balance on 2026-02-09 should include cr-e and cr-f: ${wallet.balance("2026-02-09")}`);
  check(rule, wallet.balance("2026-02-10") === 20500, `usable balance on 2026-02-10 should include cr-f and exclude cr-e: ${wallet.balance("2026-02-10")}`);
  check(rule, wallet.balance("2026-02-11") === 19500, `cr-f expires after 2026-02-10: ${wallet.balance("2026-02-11")}`);

  const plan = planStoreCreditTender(wallet, 9500, "2026-02-10");
  expectAllocations(rule, plan.allocations, [
    ["cr-f", 1000],
    ["cr-b", 6000],
    ["cr-c", 2000],
    ["cr-d", 500],
  ]);
  check(rule, plan.paidCents === 9500 && plan.remainingDueCents === 0, `plan should cover 9500 cents, got ${JSON.stringify(plan)}`);
  check(
    rule,
    plan.allocations.reduce((sum, item) => sum + item.amountCents, 0) === 9500,
    "allocations should sum to paid cents",
  );
  check(rule, wallet.remainingOf("cr-f") === 0, "earliest-expiring value-1000 grant should be exhausted");
  check(rule, wallet.remainingOf("cr-b") === 0, "cr-b should be exhausted");
  check(rule, wallet.remainingOf("cr-c") === 0, "cr-c should be exhausted");
  check(rule, wallet.remainingOf("cr-d") === 1000, `cr-d should keep 1000 cents, got ${wallet.remainingOf("cr-d")}`);
  check(rule, wallet.remainingOf("cr-a") === 10000, `cr-a should remain untouched, got ${wallet.remainingOf("cr-a")}`);
  check(rule, wallet.remainingOf("cr-e") === 5000, "expired cr-e must remain untouched");
  check(rule, wallet.balance("2026-02-10") === 11000, `remaining usable balance on 2026-02-10 should be 11000, got ${wallet.balance("2026-02-10")}`);
  check(rule, wallet.balance("2026-03-01") === 10000, `after February grants expire, only cr-a should remain: ${wallet.balance("2026-03-01")}`);

  const partialWallet = new CreditWallet(grants());
  const insufficient = planStoreCreditTender(partialWallet, 50000, "2026-02-10");
  expectAllocations(rule, insufficient.allocations, [
    ["cr-f", 1000],
    ["cr-b", 6000],
    ["cr-c", 2000],
    ["cr-d", 1500],
    ["cr-a", 10000],
  ]);
  check(rule, insufficient.paidCents === 20500 && insufficient.remainingDueCents === 29500, `insufficient plan should pay 20500 and leave 29500, got ${JSON.stringify(insufficient)}`);
  check(rule, partialWallet.remainingOf("cr-e") === 5000, "expired grant must not be consumed even when credit is short");
  check(rule, partialWallet.balance("2026-02-10") === 0, "all usable credit should be consumed");

  const tieWallet = new CreditWallet([
    { id: "tie-b", issuedOn: "2026-02-02", expiresOn: "2026-02-28", remainingCents: 300 },
    { id: "tie-a", issuedOn: "2026-02-02", expiresOn: "2026-02-28", remainingCents: 300 },
    { id: "tie-older", issuedOn: "2026-02-01", expiresOn: "2026-02-28", remainingCents: 300 },
  ]);
  const tiePlan = planStoreCreditTender(tieWallet, 700, "2026-02-10");
  expectAllocations(rule, tiePlan.allocations, [
    ["tie-older", 300],
    ["tie-a", 300],
    ["tie-b", 100],
  ]);

  const emptyWallet = new CreditWallet(grants());
  check(rule, emptyWallet.balance("2026-04-01") === 0, "all grants should be expired by April");
  const noCredit = planStoreCreditTender(emptyWallet, 2500, "2026-04-01");
  check(rule, noCredit.allocations.length === 0 && noCredit.paidCents === 0 && noCredit.remainingDueCents === 2500, "expired wallet cannot pay");
  check(rule, throws(() => planStoreCreditTender(emptyWallet, 0, "2026-04-01")), "zero due must throw");
  check(rule, throws(() => planStoreCreditTender(emptyWallet, 100, "2026-02-30")), "invalid date must throw");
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
