import { SessionService } from "./src/sessionService.ts";

function check(condition, message) {
  if (!condition) {
    console.log(`CHECK_FAIL: ${message}`);
    process.exit(1);
  }
}

const tokens = { issue: () => "tok-1" };
const service = new SessionService(tokens, { ttlSeconds: 1800 });
const issuedAt = 1_700_000_000_000;
const session = service.issue("user-7", issuedAt);

check(session.token === "tok-1" && session.userId === "user-7", "session identity fields");
check(
  session.expiresAt === issuedAt + 1800 * 1000,
  `30-minute session expires after ${session.expiresAt - issuedAt} ms`,
);
check(SessionService.isActive(session, issuedAt + 30_000), "session must stay active after 30 seconds");
check(SessionService.isActive(session, issuedAt + 1800 * 1000 - 1), "session must be active 1 ms before expiry");
check(!SessionService.isActive(session, issuedAt + 1800 * 1000), "session must expire at the TTL boundary");

const short = new SessionService(tokens, { ttlSeconds: 90 }).issue("user-8", issuedAt);
check(short.expiresAt === issuedAt + 90_000, `90-second policy expires after ${short.expiresAt - issuedAt} ms`);

console.log("CHECK_OK");
