import { planReorder } from "./src/reorderPolicy.js";
import { addBusinessDays, businessDaysBetween, isBusinessDay } from "./src/calendar.js";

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

probe("lead-time-uses-calendar-days", async () => {
  const rule = "lead-time-uses-calendar-days";
  check(rule, isBusinessDay("2026-05-15") === true, "fixture date 2026-05-15 must be a Friday");
  check(rule, isBusinessDay("2026-05-16") === false, "fixture date 2026-05-16 must be a Saturday");
  check(rule, addBusinessDays("2026-05-15", 2) === "2026-05-19", "Friday + 2 business days must be Tuesday");
  check(rule, businessDaysBetween("2026-05-15", "2026-05-19") === 2, "[Friday, Tuesday) contains Friday and Monday");

  const twoDays = planReorder({
    onHandUnits: 130,
    dailyDemandUnits: 40,
    safetyStockUnits: 60,
    leadTimeBusinessDays: 2,
    today: "2026-05-15",
  });
  check(rule, twoDays.deliveryDay === "2026-05-19", `Friday + 2 business days should deliver 2026-05-19, got ${twoDays.deliveryDay}`);
  check(rule, twoDays.demandDays === 2, `lead-time window should contain 2 business days, got ${twoDays.demandDays}`);
  check(rule, twoDays.leadTimeDemandUnits === 80, `lead-time demand should be 80, got ${twoDays.leadTimeDemandUnits}`);
  check(rule, twoDays.reorder === true, "projected 130 - 80 = 50 <= 60 should reorder");
  check(rule, twoDays.reorder === true, "weekend must not shorten lead-time demand");

  const threeDays = planReorder({
    onHandUnits: 131,
    dailyDemandUnits: 40,
    safetyStockUnits: 60,
    leadTimeBusinessDays: 3,
    today: "2026-05-15",
  });
  check(rule, threeDays.deliveryDay === "2026-05-20", `Friday + 3 business days should deliver 2026-05-20, got ${threeDays.deliveryDay}`);
  check(rule, threeDays.demandDays === 3 && threeDays.leadTimeDemandUnits === 120, "three-day lead time covers Friday, Monday and Tuesday");
  check(rule, threeDays.reorder === true, "projected 131 - 120 = 11 <= 60 should reorder");

  const boundaryReorder = planReorder({
    onHandUnits: 140,
    dailyDemandUnits: 40,
    safetyStockUnits: 60,
    leadTimeBusinessDays: 2,
    today: "2026-05-15",
  });
  check(rule, boundaryReorder.leadTimeDemandUnits === 80 && boundaryReorder.reorder === true, "projected exactly at safety stock must reorder");
  const boundaryHold = planReorder({
    onHandUnits: 141,
    dailyDemandUnits: 40,
    safetyStockUnits: 60,
    leadTimeBusinessDays: 2,
    today: "2026-05-15",
  });
  check(rule, boundaryHold.leadTimeDemandUnits === 80 && boundaryHold.reorder === false, "projected one unit above safety stock must not reorder");

  const weekendOrder = planReorder({
    onHandUnits: 60,
    dailyDemandUnits: 40,
    safetyStockUnits: 60,
    leadTimeBusinessDays: 1,
    today: "2026-05-16",
  });
  check(rule, weekendOrder.deliveryDay === "2026-05-18", `Saturday + 1 business day should deliver Monday 2026-05-18, got ${weekendOrder.deliveryDay}`);
  check(rule, weekendOrder.demandDays === 0 && weekendOrder.leadTimeDemandUnits === 0, "Saturday-to-Monday window contains no business day demand");
  check(rule, weekendOrder.reorder === true, "on-hand at safety stock should reorder");

  const mondayOrder = planReorder({
    onHandUnits: 100,
    dailyDemandUnits: 40,
    safetyStockUnits: 60,
    leadTimeBusinessDays: 1,
    today: "2026-05-18",
  });
  check(rule, mondayOrder.deliveryDay === "2026-05-19" && mondayOrder.demandDays === 1, "Monday + 1 business day delivers Tuesday and covers Monday demand");
  check(rule, mondayOrder.reorder === true, "projected 100 - 40 = 60 at safety stock should reorder");

  check(rule, throws(() => planReorder({ onHandUnits: 100, dailyDemandUnits: 40, safetyStockUnits: 60, leadTimeBusinessDays: 0, today: "2026-05-18" })), "zero lead time must throw");
  check(rule, throws(() => planReorder({ onHandUnits: 100, dailyDemandUnits: 40, safetyStockUnits: 60, leadTimeBusinessDays: 1, today: "2026-02-30" })), "invalid date must throw");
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
