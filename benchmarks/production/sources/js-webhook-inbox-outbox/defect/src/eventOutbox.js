/**
 * Transactional outbox relay.
 *
 * enqueue stores an envelope as un-published. relay(limit) synchronously
 * reserves up to limit oldest rows that are neither published nor currently
 * reserved, before its first await, so an overlapping relay never receives a
 * row that another relay is publishing. All reservations made by a relay call
 * are released together in that call's finally block when it finishes, so a
 * failed row stays reserved while the same call is still publishing later
 * rows. A row is marked published only after publisher.publish(envelope)
 * resolves without throwing; a thrown error leaves the row un-published for a
 * later relay, with attempts incremented and lastError set. pending(limit)
 * returns un-published rows that are not currently reserved. A published row
 * is never offered again.
 */
export class EventOutbox {
  constructor(publisher) {
    this.publisher = publisher;
    this.rows = [];
    this.sequence = 0;
    this.inFlight = new Set();
  }

  enqueue(envelope) {
    this.rows.push({
      eventId: envelope.eventId,
      type: envelope.type,
      payload: envelope.payload,
      sequence: ++this.sequence,
      attempts: 0,
      lastError: null,
      publishedAt: null,
    });
  }

  pending(limit = 50) {
    return this.rows
      .filter((row) => row.publishedAt === null && !this.inFlight.has(row.sequence))
      .slice(0, limit);
  }

  async relay(limit = 50) {
    const due = this.pending(limit);
    for (const row of due) {
      this.inFlight.add(row.sequence);
    }
    const delivered = [];
    try {
      for (const row of due) {
        row.attempts += 1;
        row.publishedAt = new Date().toISOString();
        const envelope = {
          eventId: row.eventId,
          type: row.type,
          payload: row.payload,
        };
        try {
          await this.publisher.publish(envelope);
        } catch (error) {
          row.lastError = error instanceof Error ? error.message : String(error);
          continue;
        }
        delivered.push(row.eventId);
      }
      return delivered;
    } finally {
      for (const row of due) {
        this.inFlight.delete(row.sequence);
      }
    }
  }
}
