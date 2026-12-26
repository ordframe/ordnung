import { SlidingWindow, type AdmissionDecision, type RateRule } from "./slidingWindow.ts";

/**
 * Per-merchant checkout admission.
 *
 * Each merchant has an independent sliding window. Merchants listed in
 * overrides use their own limit and windowMs; all others use defaultRule.
 * Window semantics are exactly those of SlidingWindow.tryAcquire: the retained
 * window is (nowMs - windowMs, nowMs]. A request denied for a merchant does
 * not consume capacity for that merchant or any other merchant.
 */
export class CheckoutRatePolicy {
  private readonly defaultRule: RateRule;
  private readonly overrides: Map<string, RateRule>;
  private readonly windows: Map<string, SlidingWindow>;

  constructor(defaultRule: RateRule, overrides: Record<string, RateRule> = {}) {
    new SlidingWindow(defaultRule.limit, defaultRule.windowMs);
    this.defaultRule = { ...defaultRule };
    const entries: Array<[string, RateRule]> = [];
    for (const [merchantId, rule] of Object.entries(overrides)) {
      new SlidingWindow(rule.limit, rule.windowMs);
      entries.push([merchantId, { ...rule }]);
    }
    this.overrides = new Map(entries);
    this.windows = new Map();
  }

  acquire(merchantId: string, nowMs: number): AdmissionDecision {
    if (typeof merchantId !== "string" || merchantId.length === 0) {
      throw new TypeError("merchantId must be a non-empty string");
    }
    let window = this.windows.get(merchantId);
    if (!window) {
      const rule = this.overrides.get(merchantId) ?? this.defaultRule;
      window = new SlidingWindow(rule.limit, rule.windowMs);
      this.windows.set(merchantId, window);
    }
    return window.tryAcquire(nowMs);
  }
}
