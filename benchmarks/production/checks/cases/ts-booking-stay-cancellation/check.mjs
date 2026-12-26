import { BookingService } from "./src/bookingService.ts";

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

function reserveExpectingSuccess(rule, service, request, nightlyRateCents, message) {
  try {
    return service.reserve(request, nightlyRateCents);
  } catch (error) {
    if (error instanceof Error && error.message === "ROOM_UNAVAILABLE") {
      check(rule, false, `${message}: reserve rejected the stay with ROOM_UNAVAILABLE`);
      return null;
    }
    throw error;
  }
}

const probes = [];
function probe(rule, run) {
  probes.push({ rule, run });
}

probe("stay-overlap-includes-checkout", async () => {
  const rule = "stay-overlap-includes-checkout";
  const service = new BookingService([{ checkIn: "2026-05-10", checkOut: "2026-05-13" }]);
  const backToBack = reserveExpectingSuccess(
    rule,
    service,
    { checkIn: "2026-05-13", checkOut: "2026-05-15" },
    12000,
    "back-to-back stay starting on checkout day",
  );
  check(rule, backToBack.totalCents === 24000, `back-to-back 2-night stay should cost 24000, got ${backToBack.totalCents}`);
  check(
    rule,
    throwsWith(() => service.reserve({ checkIn: "2026-05-12", checkOut: "2026-05-14" }, 12000), "ROOM_UNAVAILABLE"),
    "a stay overlapping an existing night must be rejected",
  );
  const afterReject = reserveExpectingSuccess(
    rule,
    service,
    { checkIn: "2026-05-15", checkOut: "2026-05-16" },
    9000,
    "stay after a rejected overlapping request",
  );
  check(rule, afterReject.totalCents === 9000, "rejected overlap must not alter inventory");
  check(rule, throwsWith(() => service.reserve({ checkIn: "2026-05-20", checkOut: "2026-05-20" }, 9000), "checkOut must be at least one day after checkIn"), "zero-night stay must throw");
  check(rule, throwsWith(() => service.reserve({ checkIn: "2026-06-01", checkOut: "2026-06-03" }, 0), "nightlyRateCents must be a positive integer"), "invalid rate must throw before touching inventory");
  const afterInvalidRate = reserveExpectingSuccess(
    rule,
    service,
    { checkIn: "2026-06-01", checkOut: "2026-06-03" },
    9000,
    "stay after an invalid-rate request",
  );
  check(rule, afterInvalidRate.totalCents === 18000, "invalid-rate request must not have been stored");
  check(rule, throwsWith(() => service.reserve({ checkIn: "2026-06-02", checkOut: "2026-06-04" }, 9000), "ROOM_UNAVAILABLE"), "stored June stay must still conflict");
});

probe("late-cancellation-charges-total-stay", async () => {
  const rule = "late-cancellation-charges-total-stay";
  const service = new BookingService();
  const booking = service.reserve({ checkIn: "2026-06-10", checkOut: "2026-06-13" }, 15000);
  check(rule, booking.totalCents === 45000, "three-night booking should total 45000 cents");
  const checkInMs = Date.parse("2026-06-10T00:00:00Z");
  const hour = 60 * 60 * 1000;
  check(rule, service.cancellationFee(booking, checkInMs - 48 * hour) === 0, "cancellation exactly 48 hours before check-in must be free");
  check(rule, service.cancellationFee(booking, checkInMs - 48 * hour - 1) === 0, "earlier cancellation must be free");
  check(
    rule,
    service.cancellationFee(booking, checkInMs - 47 * hour) === 15000,
    `cancellation 47 hours before check-in should charge one night (15000), got ${service.cancellationFee(booking, checkInMs - 47 * hour)}`,
  );
  check(rule, service.cancellationFee(booking, checkInMs - hour) === 15000, "cancellation one hour before check-in should charge one night");
  check(rule, service.cancellationFee(booking, checkInMs) === 45000, "cancellation at check-in should charge the full stay");
  check(rule, service.cancellationFee(booking, checkInMs + hour) === 45000, "post-check-in cancellation should charge the full stay");
  const oneNight = service.reserve({ checkIn: "2026-07-01", checkOut: "2026-07-02" }, 11000);
  check(rule, service.cancellationFee(oneNight, Date.parse("2026-07-01T12:00:00Z") - 24 * hour) === 11000, "late fee for a one-night stay equals that night");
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
