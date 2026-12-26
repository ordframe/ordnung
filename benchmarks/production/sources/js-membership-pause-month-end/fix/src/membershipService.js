import { addMonthsClamped, dayBefore, parseBillingDay } from "./billingCalendar.js";

/**
 * Membership billing with one-month pauses.
 *
 * pauseMonthly(memberId) freezes monthly billing for one calendar month. The
 * member's nextBillingDay moves forward by one calendar month using the
 * clamped month-end rule. pauseEndsOn is the day before the new billing day.
 * While paused, another pause throws ALREADY_PAUSED. resume(memberId) clears
 * the pause and leaves the billing day unchanged. A paused member is resumed
 * automatically on nextBillingDay when pauseStatus(memberId, asOfDay) is read.
 */
export class MembershipService {
  constructor(members = []) {
    this.members = new Map(members.map((member) => [member.id, { ...member, paused: false, pauseEndsOn: null }]));
  }

  pauseMonthly(memberId) {
    const member = this.members.get(memberId);
    if (!member) throw new Error("UNKNOWN_MEMBER");
    if (member.paused) throw new Error("ALREADY_PAUSED");
    const nextBillingDay = addMonthsClamped(member.nextBillingDay, 1);
    member.nextBillingDay = nextBillingDay;
    member.pauseEndsOn = dayBefore(nextBillingDay);
    member.paused = true;
    return { memberId, nextBillingDay, pauseEndsOn: member.pauseEndsOn };
  }

  resume(memberId) {
    const member = this.members.get(memberId);
    if (!member) throw new Error("UNKNOWN_MEMBER");
    member.paused = false;
    member.pauseEndsOn = null;
    return { memberId, nextBillingDay: member.nextBillingDay };
  }

  pauseStatus(memberId, asOfDay) {
    const member = this.members.get(memberId);
    if (!member) throw new Error("UNKNOWN_MEMBER");
    if (member.paused && parseBillingDay(asOfDay) >= parseBillingDay(member.nextBillingDay)) {
      member.paused = false;
      member.pauseEndsOn = null;
    }
    return { paused: member.paused, nextBillingDay: member.nextBillingDay };
  }
}
