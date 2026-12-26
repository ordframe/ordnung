import { CheckoutRatePolicy } from "./src/checkoutRatePolicy.ts";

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

probe("sliding-window-retains-cutoff", async () => {
  const rule = "sliding-window-retains-cutoff";
  const policy = new CheckoutRatePolicy(
    { limit: 2, windowMs: 1000 },
    { "m-large": { limit: 3, windowMs: 1000 } },
  );

  const at0 = policy.acquire("m-default", 0);
  check(rule, at0.allowed === true && at0.remaining === 1 && at0.retryAfterMs === 0, `t=0 should be allowed with one slot left, got ${JSON.stringify(at0)}`);
  const at500 = policy.acquire("m-default", 500);
  check(rule, at500.allowed === true && at500.remaining === 0, `t=500 should fill the second slot, got ${JSON.stringify(at500)}`);
  const at1000 = policy.acquire("m-default", 1000);
  check(
    rule,
    at1000.allowed === true && at1000.remaining === 0 && at1000.retryAfterMs === 0,
    `t=1000 must evict t=0 at cutoff and admit the request, got ${JSON.stringify(at1000)}`,
  );
  const at1499 = policy.acquire("m-default", 1499);
  check(
    rule,
    at1499.allowed === false && at1499.remaining === 0 && at1499.retryAfterMs === 1,
    `t=1499 should be denied with retryAfterMs 1, got ${JSON.stringify(at1499)}`,
  );
  const at1500 = policy.acquire("m-default", 1500);
  check(
    rule,
    at1500.allowed === true && at1500.remaining === 0,
    `t=1500 should evict t=500 at cutoff and be admitted, got ${JSON.stringify(at1500)}`,
  );

  const largeFirst = policy.acquire("m-large", 1500);
  check(rule, largeFirst.allowed === true && largeFirst.remaining === 2, `m-large has its own limit of 3, got ${JSON.stringify(largeFirst)}`);
  const otherMerchant = policy.acquire("m-other", 1500);
  check(rule, otherMerchant.allowed === true && otherMerchant.remaining === 1, "other merchants have independent default windows");
  const largeSecond = policy.acquire("m-large", 2200);
  check(rule, largeSecond.allowed === true && largeSecond.remaining === 1, `m-large t=2200 should keep only t=1500 in window, got ${JSON.stringify(largeSecond)}`);

  const single = new CheckoutRatePolicy({ limit: 1, windowMs: 100 });
  const s0 = single.acquire("m-one", 0);
  const s99 = single.acquire("m-one", 99);
  const s100 = single.acquire("m-one", 100);
  check(rule, s0.allowed === true, "limit-1 window admits t=0");
  check(rule, s99.allowed === false && s99.retryAfterMs === 1, `t=99 should be denied with retryAfterMs 1, got ${JSON.stringify(s99)}`);
  check(rule, s100.allowed === true, `t=100 should evict t=0 at cutoff and be admitted, got ${JSON.stringify(s100)}`);
});

probe("sliding-window-retains-cutoff-extra", async () => {
  const rule = "sliding-window-retains-cutoff";
  const errorPolicy = new CheckoutRatePolicy({ limit: 1, windowMs: 50 });
  errorPolicy.acquire("m-order", 100);
  check(rule, throws(() => errorPolicy.acquire("m-order", 99)), "decreasing timestamps must throw");
  check(rule, throws(() => new CheckoutRatePolicy({ limit: 0, windowMs: 50 })), "zero limit must throw");
  check(rule, throws(() => new CheckoutRatePolicy({ limit: 1, windowMs: 0 })), "zero window must throw");
  check(rule, throws(() => new CheckoutRatePolicy({ limit: 1, windowMs: 50 }, { bad: { limit: 1, windowMs: -1 } })), "invalid override must throw");
  check(rule, throws(() => errorPolicy.acquire("", 100)), "empty merchant id must throw");
  check(rule, throws(() => errorPolicy.acquire("m-order", Number.NaN)), "NaN timestamp must throw");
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
