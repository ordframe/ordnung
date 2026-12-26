import { ruleMatches, type AccessRequest, type AccessRule } from "./accessPolicy.ts";

/**
 * Evaluates document access with explicit deny precedence.
 *
 * Access is granted only when at least one active matching rule has effect
 * "allow" and no active matching rule has effect "deny". Any matching deny
 * wins over every matching allow, regardless of rule order. A request with
 * no matching active rule is denied.
 */
export class DocumentAuthorizer {
  private readonly rules: AccessRule[];

  constructor(rules: readonly AccessRule[]) {
    this.rules = rules.map((rule) => ({ ...rule }));
  }

  canAccess(request: AccessRequest): boolean {
    let hasAllow = false;
    for (const rule of this.rules) {
      if (!ruleMatches(rule, request)) continue;
      if (rule.effect === "deny") return false;
      hasAllow = true;
    }
    return hasAllow;
  }
}
