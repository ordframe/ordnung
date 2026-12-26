import { addMonthsClamped } from "./src/billingCalendar.js";
import { MembershipService } from "./src/membershipService.js";

const SELECTED_RULE = process.env.ORDNUNG_CHECK_RULE ?? "";

function check(rule, condition, message) {
  if (SELECTED_RULE && rule !== SELECTED_RULE) return;
  if (!condition) {
    console.log(`CHECK_FAIL: ${rule}: ${message}`);
    process.exit(1);
  }
}

function throwsWith(fn, expectedMessage) {
  try {
    fn();
    return false;
  } catch (error) {
    return error.message === expectedMessage;
  }
}

const probes = [];
function probe(rule, run) {
  probes.push({ rule, run });
}

probe("pause-month-end-overflow", async () => {
  const rule = "pause-month-end-overflow";
  check(rule, addMonthsClamped("2026-01-31", 1) === "2026-02-28", `2026-01-31 + 1 month = ${addMonthsClamped("2026-01-31", 1)}`);
  check(rule, addMonthsClamped("2028-01-31", 1) === "2028-02-29", `2028-01-31 + 1 month = ${addMonthsClamped("2028-01-31", 1)}`);
  check(rule, addMonthsClamped("2026-08-31", 1) === "2026-09-30", `2026-08-31 + 1 month = ${addMonthsClamped("2026-08-31", 1)}`);
  check(rule, addMonthsClamped("2026-03-31", -1) === "2026-02-28", `2026-03-31 - 1 month = ${addMonthsClamped("2026-03-31", -1)}`);
  check(rule, addMonthsClamped("2026-12-31", 1) === "2027-01-31", `2026-12-31 + 1 month = ${addMonthsClamped("2026-12-31", 1)}`);
  check(rule, addMonthsClamped("2026-01-15", 1) === "2026-02-15", "mid-month dates keep their day");
  check(rule, addMonthsClamped("2026-01-31", 0) === "2026-01-31", "zero months is the identity");
  check(rule, throwsWith(() => addMonthsClamped("2026-02-30", 1), "invalid billing day: 2026-02-30"), "invalid dates must throw");

  const service = new MembershipService([{ id: "m-1", nextBillingDay: "2026-01-31" }]);
  const paused = service.pauseMonthly("m-1");
  check(
    rule,
    paused.nextBillingDay === "2026-02-28" && paused.pauseEndsOn === "2026-02-27",
    `January 31 pause should resume 2026-02-28 after pause end 2026-02-27, got ${JSON.stringify(paused)}`,
  );
  check(rule, throwsWith(() => service.pauseMonthly("m-1"), "ALREADY_PAUSED"), "second pause while paused must throw");
  const stillPaused = service.pauseStatus("m-1", "2026-02-27");
  check(rule, stillPaused.paused === true && stillPaused.nextBillingDay === "2026-02-28", "member remains paused through pauseEndsOn");
  const resumed = service.pauseStatus("m-1", "2026-02-28");
  check(rule, resumed.paused === false && resumed.nextBillingDay === "2026-02-28", "pause ends on the new billing day");

  const leap = new MembershipService([{ id: "m-2", nextBillingDay: "2028-01-31" }]);
  const leapPause = leap.pauseMonthly("m-2");
  check(
    rule,
    leapPause.nextBillingDay === "2028-02-29" && leapPause.pauseEndsOn === "2028-02-28",
    `leap-year January 31 pause should resume 2028-02-29, got ${JSON.stringify(leapPause)}`,
  );
  const manual = leap.resume("m-2");
  check(rule, manual.nextBillingDay === "2028-02-29", "resume must leave the new billing day in place");
  check(rule, throwsWith(() => leap.pauseMonthly("missing"), "UNKNOWN_MEMBER"), "unknown member must throw");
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
