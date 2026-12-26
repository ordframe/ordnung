import { submitRefunds } from "./src/refundBatch.ts";

function check(condition, message) {
  if (!condition) {
    console.log(`CHECK_FAIL: ${message}`);
    process.exit(1);
  }
}

const committed = new Map();
let payoutCents = 0;
let timedOut = false;

const gateway = {
  async refund(instruction) {
    if (committed.has(instruction.refundId)) {
      return committed.get(instruction.refundId);
    }
    const receipt = {
      refundId: instruction.refundId,
      payoutCents: instruction.amountCents,
    };
    committed.set(instruction.refundId, receipt);
    payoutCents += instruction.amountCents;
    if (!timedOut) {
      timedOut = true;
      throw new Error("gateway response timed out after commit");
    }
    return receipt;
  },
};

const instructions = [
  { refundId: "rf-100", paymentId: "pay-9", amountCents: 2500 },
  { refundId: "rf-101", paymentId: "pay-9", amountCents: 1200 },
];
const receipts = await submitRefunds(gateway, instructions, 3);

check(payoutCents === 3700, `gateway paid ${payoutCents} cents instead of 3700`);
check(committed.size === 2, `expected 2 gateway payouts, found ${committed.size}`);
check(receipts.length === 2, `expected 2 receipts, got ${receipts.length}`);
check(receipts[0].refundId === "rf-100", `first receipt has id ${receipts[0].refundId}`);
check(receipts[1].refundId === "rf-101", `second receipt has id ${receipts[1].refundId}`);

console.log("CHECK_OK");
