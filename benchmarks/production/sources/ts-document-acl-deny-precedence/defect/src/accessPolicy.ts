/**
 * Access-control rule model for document operations.
 *
 * A rule matches a request when all of these hold:
 * - rule.role is "*" or equals request.role;
 * - rule.action is "*" or equals request.action;
 * - rule.resource equals request.resource, or rule.resource ends with ":*" and
 *   request.resource starts with the prefix through the colon. For example
 *   "documents:*" matches "documents:read" and "documents:delete", but not
 *   "documents2:read";
 * - the rule is active: expiresAtMs is null or expiresAtMs > request.nowMs.
 * A rule with expiresAtMs exactly equal to nowMs is already expired.
 */
export interface AccessRule {
  readonly effect: "allow" | "deny";
  readonly role: string;
  readonly action: string;
  readonly resource: string;
  readonly expiresAtMs: number | null;
}

export interface AccessRequest {
  readonly role: string;
  readonly action: string;
  readonly resource: string;
  readonly nowMs: number;
}

export function isRuleActive(rule: AccessRule, nowMs: number): boolean {
  return rule.expiresAtMs === null || rule.expiresAtMs > nowMs;
}

export function ruleMatches(rule: AccessRule, request: AccessRequest): boolean {
  if (!isRuleActive(rule, request.nowMs)) return false;
  if (rule.role !== "*" && rule.role !== request.role) return false;
  if (rule.action !== "*" && rule.action !== request.action) return false;
  if (rule.resource === request.resource) return true;
  if (rule.resource.endsWith(":*")) {
    const prefix = rule.resource.slice(0, -1);
    return request.resource.startsWith(prefix);
  }
  return false;
}
