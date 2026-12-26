/**
 * Inbox for gateway webhook deliveries.
 *
 * deliver(eventId, handler) runs handler at most once per eventId, including
 * when deliveries arrive concurrently. A duplicate delivery, whether the
 * original attempt is still running or already finished, returns "duplicate"
 * without invoking handler again. If handler rejects, the event is not
 * recorded, the rejection is propagated, and a later delivery may retry it.
 */
export class WebhookInbox {
  constructor() {
    this.completed = new Set();
    this.inFlight = new Map();
  }

  async deliver(eventId, handler) {
    if (this.completed.has(eventId)) {
      return "duplicate";
    }
    const running = this.inFlight.get(eventId);
    if (running) {
      await running;
      return "duplicate";
    }
    const attempt = (async () => {
      await handler();
      this.completed.add(eventId);
    })();
    this.inFlight.set(eventId, attempt);
    try {
      await attempt;
      return "processed";
    } finally {
      if (this.inFlight.get(eventId) === attempt) {
        this.inFlight.delete(eventId);
      }
    }
  }
}
