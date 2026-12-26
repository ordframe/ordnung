const DAY_PATTERN = /^\d{4}-\d{2}-\d{2}$/;

/**
 * Store-credit wallets.
 *
 * Each grant has id, remainingCents, issuedOn and expiresOn (UTC days as
 * YYYY-MM-DD). A grant is usable through its expiresOn date: it is expired
 * only when expiresOn < asOfDay. Grants with no remaining balance are never
 * usable. consume() debits one grant and returns its new balance.
 */
export function assertUtcDay(day) {
  if (typeof day !== "string" || !DAY_PATTERN.test(day)) {
    throw new RangeError(`invalid UTC day: ${day}`);
  }
  const ms = Date.parse(`${day}T00:00:00Z`);
  if (Number.isNaN(ms) || new Date(ms).toISOString().slice(0, 10) !== day) {
    throw new RangeError(`invalid UTC day: ${day}`);
  }
}

export class CreditWallet {
  constructor(grants = []) {
    this.grants = grants.map((grant) => {
      assertUtcDay(grant.issuedOn);
      assertUtcDay(grant.expiresOn);
      if (!Number.isInteger(grant.remainingCents) || grant.remainingCents < 0) {
        throw new RangeError("remainingCents must be a non-negative integer");
      }
      return { ...grant };
    });
  }

  usable(asOfDay) {
    assertUtcDay(asOfDay);
    return this.grants.filter((grant) => grant.remainingCents > 0 && grant.expiresOn >= asOfDay);
  }

  balance(asOfDay) {
    return this.usable(asOfDay).reduce((total, grant) => total + grant.remainingCents, 0);
  }

  consume(grantId, amountCents) {
    if (!Number.isInteger(amountCents) || amountCents <= 0) {
      throw new RangeError("amountCents must be a positive integer");
    }
    const grant = this.grants.find((candidate) => candidate.id === grantId);
    if (!grant) throw new Error("UNKNOWN_GRANT");
    if (amountCents > grant.remainingCents) throw new Error("INSUFFICIENT_GRANT_BALANCE");
    grant.remainingCents -= amountCents;
    return grant.remainingCents;
  }

  remainingOf(grantId) {
    const grant = this.grants.find((candidate) => candidate.id === grantId);
    if (!grant) throw new Error("UNKNOWN_GRANT");
    return grant.remainingCents;
  }
}
