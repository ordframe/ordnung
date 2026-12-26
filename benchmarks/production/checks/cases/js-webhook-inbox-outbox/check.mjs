import { EventOutbox } from "./src/eventOutbox.js";
import { PaymentLedger } from "./src/paymentLedger.js";
import { WebhookInbox } from "./src/webhookInbox.js";

const SELECTED_RULE = process.env.ORDNUNG_CHECK_RULE ?? "";

function check(rule, condition, message) {
  if (SELECTED_RULE && rule !== SELECTED_RULE) return;
  if (!condition) {
    console.log(`CHECK_FAIL: ${rule}: ${message}`);
    process.exit(1);
  }
}

const probes = [];
function probe(rule, run) {
  probes.push({ rule, run });
}

probe("concurrent-webhook-duplicate", async () => {
  const rule = "concurrent-webhook-duplicate";
  const inbox = new WebhookInbox();
  let calls = 0;
  let releaseGate;
  const gate = new Promise((resolve) => {
    releaseGate = resolve;
  });
  const handler = async () => {
    calls += 1;
    await gate;
  };
  const first = inbox.deliver("evt-100", handler);
  const second = inbox.deliver("evt-100", handler);
  await Promise.resolve();
  await Promise.resolve();
  check(rule, calls === 1, `expected one in-flight handler call, saw ${calls}`);
  releaseGate();
  const outcomes = await Promise.all([first, second]);
  check(rule, calls === 1, `handler ran ${calls} times for one event id`);
  check(
    rule,
    outcomes.filter((outcome) => outcome === "processed").length === 1 &&
      outcomes.filter((outcome) => outcome === "duplicate").length === 1,
    `expected one processed and one duplicate outcome, saw ${JSON.stringify(outcomes)}`,
  );
  const third = await inbox.deliver("evt-100", handler);
  check(rule, third === "duplicate" && calls === 1, "completed duplicate should not run the handler");

  let attempts = 0;
  const flaky = async () => {
    attempts += 1;
    if (attempts === 1) throw new Error("temporary failure");
  };
  let rejected = false;
  try {
    await inbox.deliver("evt-200", flaky);
  } catch (error) {
    rejected = error.message === "temporary failure";
  }
  check(rule, rejected && attempts === 1, "first failed delivery should reject without completing the event");
  const retried = await inbox.deliver("evt-200", flaky);
  check(rule, retried === "processed" && attempts === 2, "failed event must be retryable");
});

probe("outbox-marks-published-before-ack", async () => {
  const rule = "outbox-marks-published-before-ack";

  const overlapPublished = [];
  const overlapOutbox = new EventOutbox({
    async publish(envelope) {
      overlapPublished.push(envelope.eventId);
    },
  });
  overlapOutbox.enqueue({ eventId: "evt-overlap-1", type: "payment.applied", payload: { sequence: 1 } });
  overlapOutbox.enqueue({ eventId: "evt-overlap-2", type: "payment.applied", payload: { sequence: 2 } });
  const firstRelay = overlapOutbox.relay();
  const secondRelay = overlapOutbox.relay();
  const [firstOverlapDelivered, secondOverlapDelivered] = await Promise.all([firstRelay, secondRelay]);
  check(
    rule,
    overlapPublished.join(",") === "evt-overlap-1,evt-overlap-2",
    `overlapping relays must publish each reserved row once in order, saw ${JSON.stringify(overlapPublished)}`,
  );
  const overlapDelivered = [...firstOverlapDelivered, ...secondOverlapDelivered].sort();
  check(
    rule,
    overlapDelivered.join(",") === "evt-overlap-1,evt-overlap-2",
    `overlapping relays together must deliver each row once, saw ${JSON.stringify([firstOverlapDelivered, secondOverlapDelivered])}`,
  );
  check(
    rule,
    firstOverlapDelivered.length === 0 || secondOverlapDelivered.length === 0,
    `only the relay that reserved the rows may deliver them, saw ${JSON.stringify([firstOverlapDelivered, secondOverlapDelivered])}`,
  );
  check(rule, overlapOutbox.pending().length === 0, "overlapping relays should drain the outbox");

  const racePublished = [];
  let failRaceFirstRow = true;
  let raceSecondPublished;
  const raceSecondStarted = new Promise((resolve) => {
    raceSecondPublished = resolve;
  });
  let releaseRaceSecond;
  const raceSecondGate = new Promise((resolve) => {
    releaseRaceSecond = resolve;
  });
  const raceOutbox = new EventOutbox({
    async publish(envelope) {
      racePublished.push(envelope.eventId);
      if (envelope.eventId === "evt-race-1" && failRaceFirstRow) {
        failRaceFirstRow = false;
        throw new Error("first row unavailable");
      }
      if (envelope.eventId === "evt-race-2" && racePublished.filter((id) => id === "evt-race-2").length === 1) {
        raceSecondPublished();
        await raceSecondGate;
      }
    },
  });
  raceOutbox.enqueue({ eventId: "evt-race-1", type: "payment.applied", payload: { sequence: 1 } });
  raceOutbox.enqueue({ eventId: "evt-race-2", type: "payment.applied", payload: { sequence: 2 } });
  const raceRelayOne = raceOutbox.relay();
  await raceSecondStarted;
  check(
    rule,
    racePublished.join(",") === "evt-race-1,evt-race-2",
    `first race relay should attempt row 1 (failed) then row 2, saw ${JSON.stringify(racePublished)}`,
  );
  check(
    rule,
    raceOutbox.pending().length === 0,
    `failed row must stay reserved while its relay is still publishing later rows, pending=${JSON.stringify(raceOutbox.pending().map((row) => row.eventId))}`,
  );
  const raceRelayTwoDelivered = await raceOutbox.relay();
  check(
    rule,
    raceRelayTwoDelivered.length === 0,
    `overlapping relay must not take rows reserved by the active relay, delivered ${JSON.stringify(raceRelayTwoDelivered)}`,
  );
  releaseRaceSecond();
  const raceFirstDelivered = await raceRelayOne;
  check(
    rule,
    raceFirstDelivered.join(",") === "evt-race-2",
    `active relay should deliver only its successful row 2, delivered ${JSON.stringify(raceFirstDelivered)}`,
  );
  const raceRetryDelivered = await raceOutbox.relay();
  check(
    rule,
    raceRetryDelivered.join(",") === "evt-race-1",
    `failed row 1 should become retryable after the first relay finishes, delivered ${JSON.stringify(raceRetryDelivered)}`,
  );
  check(
    rule,
    racePublished.join(",") === "evt-race-1,evt-race-2,evt-race-1",
    `race publisher should see row 1 fail, row 2 succeed, row 1 retry succeed, saw ${JSON.stringify(racePublished)}`,
  );
  check(
    rule,
    raceOutbox.pending().length === 0 && raceOutbox.rows.every((row) => row.publishedAt !== null),
    "race outbox should be fully published after retry",
  );

  const transientFailures = new Set(["payment:pay-1"]);
  const published = [];
  const publisher = {
    async publish(envelope) {
      if (transientFailures.has(envelope.eventId)) {
        transientFailures.delete(envelope.eventId);
        throw new Error("broker unavailable");
      }
      published.push(envelope);
    },
  };
  const outbox = new EventOutbox(publisher);
  const ledger = new PaymentLedger(outbox);
  const first = ledger.applyPayment({
    paymentId: "pay-1",
    invoiceId: "inv-9",
    amountCents: 12500,
    currency: "EUR",
  });
  const second = ledger.applyPayment({
    paymentId: "pay-2",
    invoiceId: "inv-9",
    amountCents: 5000,
    currency: "EUR",
  });
  const duplicate = ledger.applyPayment({
    paymentId: "pay-1",
    invoiceId: "inv-9",
    amountCents: 12500,
    currency: "EUR",
  });
  check(
    rule,
    first.applied && second.applied && duplicate.duplicate && duplicate.applied === false,
    "ledger should accept each paymentId once",
  );
  check(rule, ledger.paidTotal("inv-9") === 17500, "ledger paid total should be 17500");
  check(
    rule,
    outbox.pending().map((row) => row.eventId).join(",") === "payment:pay-1,payment:pay-2",
    "ledger should enqueue two pending payment envelopes in order",
  );

  const firstDelivered = await outbox.relay();
  check(
    rule,
    firstDelivered.length === 1 && firstDelivered[0] === "payment:pay-2",
    `first relay should deliver only pay-2, delivered ${JSON.stringify(firstDelivered)}`,
  );
  check(
    rule,
    published.length === 1 && published[0].eventId === "payment:pay-2" && published[0].payload.amountCents === 5000,
    "publisher should have seen only the successful pay-2 envelope",
  );
  const failedRow = outbox.rows.find((row) => row.eventId === "payment:pay-1");
  check(rule, failedRow.attempts === 1, `failed row attempts should be 1, saw ${failedRow.attempts}`);
  check(rule, failedRow.publishedAt === null, `failed row was marked published at ${failedRow.publishedAt}`);
  check(rule, failedRow.lastError === "broker unavailable", "failed row should keep the publisher error");
  check(
    rule,
    outbox.pending().map((row) => row.eventId).join(",") === "payment:pay-1",
    `expected pay-1 to stay pending, saw ${JSON.stringify(outbox.pending().map((row) => row.eventId))}`,
  );

  const secondDelivered = await outbox.relay();
  check(
    rule,
    secondDelivered.length === 1 && secondDelivered[0] === "payment:pay-1",
    `second relay should deliver retried pay-1, delivered ${JSON.stringify(secondDelivered)}`,
  );
  check(
    rule,
    published.map((envelope) => envelope.eventId).join(",") === "payment:pay-2,payment:pay-1",
    `published order should be pay-2 then pay-1, saw ${JSON.stringify(published.map((envelope) => envelope.eventId))}`,
  );
  check(rule, failedRow.attempts === 2 && failedRow.publishedAt !== null, "retried row should finish with two attempts and a publication time");
  check(rule, outbox.pending().length === 0, "outbox should be drained after retry");

  const thirdDelivered = await outbox.relay();
  check(rule, thirdDelivered.length === 0 && published.length === 2, "drained outbox must not republish delivered envelopes");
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
