import { DocumentAuthorizer } from "./src/documentAuthorizer.ts";

const SELECTED_RULE = process.env.ORDNUNG_CHECK_RULE ?? "";

function check(rule, condition, message) {
  if (SELECTED_RULE && rule !== SELECTED_RULE) return;
  if (!condition) {
    console.log(`CHECK_FAIL: ${rule}: ${message}`);
    process.exit(1);
  }
}

const probes = [];
function probe(rule, run) {
  probes.push({ rule, run });
}

probe("allow-short-circuits-before-deny", async () => {
  const rule = "allow-short-circuits-before-deny";
  const rules = [
    { effect: "deny", role: "*", action: "documents:read", resource: "documents:hr-offer", expiresAtMs: null },
    { effect: "allow", role: "editor", action: "*", resource: "documents:*", expiresAtMs: null },
    { effect: "deny", role: "editor", action: "documents:delete", resource: "documents:*", expiresAtMs: null },
    { effect: "allow", role: "viewer", action: "documents:read", resource: "documents:public", expiresAtMs: null },
    { effect: "allow", role: "*", action: "documents:read", resource: "documents:public", expiresAtMs: null },
    { effect: "allow", role: "*", action: "documents:review", resource: "documents:q1", expiresAtMs: null },
    { effect: "deny", role: "editor", action: "documents:review", resource: "documents:q1", expiresAtMs: 500 },
    { effect: "allow", role: "auditor", action: "documents:audit", resource: "documents:q1", expiresAtMs: 500 },
    { effect: "deny", role: "*", action: "*", resource: "documents:locked", expiresAtMs: null },
  ];
  const authorizer = new DocumentAuthorizer(rules);
  const can = (role, action, resource, nowMs = 100) => authorizer.canAccess({ role, action, resource, nowMs });

  check(rule, can("editor", "documents:read", "documents:q1") === true, "editor wildcard allow must permit reading documents:q1");
  check(rule, can("editor", "documents:delete", "documents:q1") === false, "explicit delete deny must override the editor wildcard allow");
  check(rule, can("editor", "documents:read", "documents:hr-offer") === false, "deny placed before allow must block HR offers");
  check(rule, can("editor", "documents:read", "documents:locked") === false, "universal deny on documents:locked must win");
  check(rule, can("viewer", "documents:read", "documents:public") === true, "viewer allow on public documents");
  check(rule, can("guest", "documents:read", "documents:public") === true, "role wildcard allow applies to guest");
  check(rule, can("viewer", "documents:read", "documents:q1") === false, "no matching allow means deny");
  check(rule, can("guest", "documents:delete", "documents:public") === false, "unknown action for guest is denied");
  check(rule, can("editor", "documents:read", "documents2:read") === false, "documents:* must not match the documents2: namespace");
  check(rule, can("editor", "documents:review", "documents:q1", 499) === false, "deny rule active at nowMs 499 must block review");
  check(rule, can("editor", "documents:review", "documents:q1", 500) === true, "deny rule expiring at nowMs 500 is inactive and review is allowed");
  check(rule, can("auditor", "documents:audit", "documents:q1", 499) === true, "allow rule active at nowMs 499 permits audit");
  check(rule, can("auditor", "documents:audit", "documents:q1", 500) === false, "allow rule expiring at nowMs 500 is inactive");
  check(rule, can("editor", "documents:read", "documents:q1", 600) === true, "wildcard allow has no expiry");

  const empty = new DocumentAuthorizer([]);
  check(rule, empty.canAccess({ role: "editor", action: "documents:read", resource: "documents:q1", nowMs: 100 }) === false, "no rules must deny");
  const denyOnly = new DocumentAuthorizer([
    { effect: "deny", role: "editor", action: "*", resource: "documents:*", expiresAtMs: null },
  ]);
  check(rule, denyOnly.canAccess({ role: "editor", action: "documents:read", resource: "documents:q1", nowMs: 100 }) === false, "matching deny-only list must deny");
});

async function main() {
  let ran = 0;
  for (const { rule, run } of probes) {
    if (SELECTED_RULE && rule !== SELECTED_RULE) continue;
    ran += 1;
    try {
      await run();
    } catch (error) {
      console.log(`CHECK_ERROR: ${rule}: unexpected exception: ${error?.stack ?? error}`);
      process.exit(2);
    }
  }
  if (SELECTED_RULE) {
    if (ran === 0) {
      console.log(`CHECK_ERROR: ${SELECTED_RULE}: no such probe`);
      process.exit(2);
    }
    console.log(`CHECK_NO_FAILURE: ${SELECTED_RULE}`);
    process.exit(0);
  }
  console.log("CHECK_OK");
}

await main();
