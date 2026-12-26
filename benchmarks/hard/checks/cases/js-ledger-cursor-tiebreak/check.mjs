import { exportLedger } from "./src/ledgerExport.js";

function check(condition, message) {
  if (!condition) {
    console.log(`CHECK_FAIL: ${message}`);
    process.exit(1);
  }
}

const entries = [
  { id: 4, bookedAt: 200, amountCents: 400 },
  { id: 2, bookedAt: 100, amountCents: 200 },
  { id: 7, bookedAt: 200, amountCents: 700 },
  { id: 5, bookedAt: 200, amountCents: 500 },
  { id: 9, bookedAt: 100, amountCents: 900 },
  { id: 1, bookedAt: 100, amountCents: 100 },
  { id: 8, bookedAt: 200, amountCents: 800 },
];

const pages = [];
const delivered = await exportLedger(entries, 2, async (page) => {
  pages.push(page.map((entry) => entry.id));
  page.length = 0;
});

check(
  JSON.stringify(pages) === JSON.stringify([[8, 7], [5, 4], [9, 2], [1]]),
  `unexpected page sequence: ${JSON.stringify(pages)}`,
);
check(
  JSON.stringify(delivered.map((entry) => entry.id)) === JSON.stringify([8, 7, 5, 4, 9, 2, 1]),
  `entry ids were skipped or duplicated: ${JSON.stringify(delivered.map((entry) => entry.id))}`,
);

const smallerPages = [];
const all = await exportLedger(entries, 3, async (page) => {
  smallerPages.push(page.map((entry) => entry.id));
});
check(
  JSON.stringify(smallerPages) === JSON.stringify([[8, 7, 5], [4, 9, 2], [1]]),
  `unexpected page sequence for size 3: ${JSON.stringify(smallerPages)}`,
);
check(all.length === entries.length, `expected ${entries.length} entries, got ${all.length}`);

console.log("CHECK_OK");
