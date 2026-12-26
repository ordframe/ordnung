import { summarizeVat } from "./src/vatSummary.ts";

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

probe("vat-rounded-per-line", async () => {
  const rule = "vat-rounded-per-line";
  const lines = [
    { description: "Coffee A", grossCents: 100, rateBps: 700 },
    { description: "Coffee B", grossCents: 100, rateBps: 700 },
    { description: "Coffee C", grossCents: 100, rateBps: 700 },
    { description: "Pen 1", grossCents: 33, rateBps: 1900 },
    { description: "Pen 2", grossCents: 33, rateBps: 1900 },
    { description: "Pen 3", grossCents: 33, rateBps: 1900 },
    { description: "Pen 4", grossCents: 33, rateBps: 1900 },
    { description: "Pen 5", grossCents: 33, rateBps: 1900 },
  ];
  const summary = summarizeVat(lines);
  check(rule, summary.groups.length === 2, `expected two rate groups, got ${summary.groups.length}`);
  const seven = summary.groups[0];
  const nineteen = summary.groups[1];
  check(rule, seven.rateBps === 700 && seven.grossCents === 300, "first group should be 300 cents at 7%");
  check(rule, seven.vatCents === 20, `7% group VAT on 300 cents should be 20, got ${seven.vatCents}`);
  check(rule, seven.netCents === 280, `7% group net should be 280, got ${seven.netCents}`);
  check(rule, nineteen.rateBps === 1900 && nineteen.grossCents === 165, "second group should be 165 cents at 19%");
  check(rule, nineteen.vatCents === 26, `19% group VAT on 165 cents should be 26, got ${nineteen.vatCents}`);
  check(rule, nineteen.netCents === 139, `19% group net should be 139, got ${nineteen.netCents}`);
  check(rule, summary.grossTotalCents === 465, `gross total should be 465, got ${summary.grossTotalCents}`);
  check(rule, summary.vatTotalCents === 46, `VAT total should be 46, got ${summary.vatTotalCents}`);
  check(rule, summary.netTotalCents === 419, `net total should be 419, got ${summary.netTotalCents}`);

  const single = summarizeVat([{ description: "Lamp", grossCents: 1234, rateBps: 1900 }]);
  check(rule, single.groups[0].vatCents === 197 && single.groups[0].netCents === 1037, `single 1234-cent line at 19% should have VAT 197, got ${single.groups[0].vatCents}`);

  const halfUp = summarizeVat([{ description: "Half", grossCents: 101, rateBps: 10000 }]);
  check(rule, halfUp.groups[0].vatCents === 51 && halfUp.groups[0].netCents === 50, `50.5 cents VAT should round half-up to 51, got ${halfUp.groups[0].vatCents}`);

  const mixedOrder = summarizeVat([
    { description: "Luxury", grossCents: 1000, rateBps: 1900 },
    { description: "Zero", grossCents: 500, rateBps: 0 },
    { description: "Food", grossCents: 2000, rateBps: 700 },
    { description: "Snack", grossCents: 500, rateBps: 700 },
  ]);
  check(
    rule,
    mixedOrder.groups.map((group) => group.rateBps).join(",") === "0,700,1900",
    `groups must be ordered by ascending rate, got ${mixedOrder.groups.map((group) => group.rateBps).join(",")}`,
  );
  const zero = mixedOrder.groups[0];
  const food = mixedOrder.groups[1];
  const luxury = mixedOrder.groups[2];
  check(rule, zero.vatCents === 0 && zero.netCents === 500, "zero-rated group has no VAT");
  check(rule, food.grossCents === 2500 && food.vatCents === 164 && food.netCents === 2336, `7% group on 2500 should have VAT 164, got ${food.vatCents}`);
  check(rule, luxury.grossCents === 1000 && luxury.vatCents === 160 && luxury.netCents === 840, `19% group on 1000 should have VAT 160, got ${luxury.vatCents}`);
  check(rule, mixedOrder.grossTotalCents === 4000 && mixedOrder.vatTotalCents === 324 && mixedOrder.netTotalCents === 3676, `mixed invoice totals should be 4000/324/3676, got ${JSON.stringify(mixedOrder)}`);

  const empty = summarizeVat([]);
  check(rule, empty.groups.length === 0 && empty.grossTotalCents === 0 && empty.vatTotalCents === 0 && empty.netTotalCents === 0, "empty invoice has zero totals");
  check(rule, throws(() => summarizeVat([{ description: "Bad", grossCents: -1, rateBps: 700 }])), "negative gross must throw");
  check(rule, throws(() => summarizeVat([{ description: "Bad", grossCents: 100, rateBps: 10001 }])), "rate above 10000 bps must throw");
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
