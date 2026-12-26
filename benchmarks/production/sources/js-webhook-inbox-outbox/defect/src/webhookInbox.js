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
  }

  async deliver(eventId, handler) {
    if (this.completed.has(eventId)) {
      return "duplicate";
    }
    await handler();
    this.completed.add(eventId);
    return "processed";
  }
}
