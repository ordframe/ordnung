export interface RateRule {
  readonly limit: number;
  readonly windowMs: number;
}

export interface AdmissionDecision {
  readonly allowed: boolean;
  readonly retryAfterMs: number;
  readonly remaining: number;
}

/**
 * Sliding-window admission log for one key.
 *
 * A request at monotonic timestamp nowMs is admitted only when fewer than
 * limit requests have been admitted in the half-open window
 * (nowMs - windowMs, nowMs]. A timestamp exactly equal to nowMs - windowMs
 * has left the window and does not count. Timestamps must be non-decreasing.
 * A denied request reports the milliseconds until the oldest retained entry
 * leaves the window, and does not itself enter the log.
 */
export class SlidingWindow {
  private readonly limit: number;
  private readonly windowMs: number;
  private readonly admitted: number[] = [];

  constructor(limit: number, windowMs: number) {
    if (!Number.isInteger(limit) || limit < 1) {
      throw new RangeError("limit must be a positive integer");
    }
    if (!Number.isInteger(windowMs) || windowMs < 1) {
      throw new RangeError("windowMs must be a positive integer");
    }
    this.limit = limit;
    this.windowMs = windowMs;
  }

  tryAcquire(nowMs: number): AdmissionDecision {
    if (!Number.isFinite(nowMs)) {
      throw new RangeError("nowMs must be a finite timestamp");
    }
    if (this.admitted.length > 0 && nowMs < this.admitted[this.admitted.length - 1]) {
      throw new RangeError("nowMs must be non-decreasing");
    }
    const cutoff = nowMs - this.windowMs;
    while (this.admitted.length > 0 && this.admitted[0] <= cutoff) {
      this.admitted.shift();
    }
    if (this.admitted.length < this.limit) {
      this.admitted.push(nowMs);
      return { allowed: true, retryAfterMs: 0, remaining: this.limit - this.admitted.length };
    }
    const oldest = this.admitted[0];
    return { allowed: false, retryAfterMs: oldest + this.windowMs - nowMs, remaining: 0 };
  }
}
