import { assertUtcDay } from "./creditWallet.js";

/**
 * Plans a store-credit tender for a purchase.
 *
 * Only grants usable on asOfDay (expiresOn >= asOfDay and remainingCents > 0)
 * may be consumed. Grants are consumed in ascending expiresOn order; ties go
 * to the earlier issuedOn, then ascending id. Each grant covers at most its
 * remaining balance. Consumption stops when amountDueCents is covered or
 * usable credit is exhausted. The returned allocations are consumed from the
 * wallet exactly as planned, even when the wallet was constructed with grants
 * in a different order.
 */
export function planStoreCreditTender(wallet, amountDueCents, asOfDay) {
  if (!Number.isInteger(amountDueCents) || amountDueCents <= 0) {
    throw new RangeError("amountDueCents must be a positive integer");
  }
  assertUtcDay(asOfDay);
  const ordered = wallet.usable(asOfDay).slice().sort((left, right) => {
    return (
      left.expiresOn.localeCompare(right.expiresOn) ||
      left.issuedOn.localeCompare(right.issuedOn) ||
      left.id.localeCompare(right.id)
    );
  });
  const allocations = [];
  let remainingDueCents = amountDueCents;
  for (const grant of ordered) {
    if (remainingDueCents === 0) break;
    const amountCents = Math.min(grant.remainingCents, remainingDueCents);
    wallet.consume(grant.id, amountCents);
    allocations.push({ grantId: grant.id, amountCents });
    remainingDueCents -= amountCents;
  }
  return {
    allocations,
    paidCents: amountDueCents - remainingDueCents,
    remainingDueCents,
  };
}
