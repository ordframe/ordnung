/**
 * Records settled invoice payments and queues one outbox envelope per accepted
 * payment. Repeated paymentId values are ignored. The outbox write is part of
 * the ledger operation.
 */
export class PaymentLedger {
  constructor(outbox) {
    this.outbox = outbox;
    this.entries = [];
    this.paidByInvoice = new Map();
  }

  applyPayment(payment) {
    const { paymentId, invoiceId, amountCents, currency } = payment;
    if (this.entries.some((entry) => entry.paymentId === paymentId)) {
      return { applied: false, duplicate: true };
    }
    if (!Number.isInteger(amountCents) || amountCents <= 0) {
      throw new RangeError("amountCents must be a positive integer");
    }
    const entry = Object.freeze({ paymentId, invoiceId, amountCents, currency });
    this.entries.push(entry);
    this.paidByInvoice.set(invoiceId, (this.paidByInvoice.get(invoiceId) ?? 0) + amountCents);
    this.outbox.enqueue({
      eventId: `payment:${paymentId}`,
      type: "payment.applied",
      payload: { paymentId, invoiceId, amountCents, currency },
    });
    return { applied: true, duplicate: false };
  }

  paidTotal(invoiceId) {
    return this.paidByInvoice.get(invoiceId) ?? 0;
  }
}
