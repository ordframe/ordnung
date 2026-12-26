import { ProfileCache } from "./src/profileCache.js";

function check(condition, message) {
  if (!condition) {
    console.log(`CHECK_FAIL: ${message}`);
    process.exit(1);
  }
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const pending = [];
const repository = {
  fetch(userId) {
    const request = deferred();
    pending.push({ userId, ...request });
    return request.promise;
  },
};

const cache = new ProfileCache(repository);
const first = cache.refresh("user-1");
const second = cache.refresh("user-1");
check(pending.length === 2, "two concurrent refreshes should start two fetches");

pending[1].resolve({ userId: "user-1", displayName: "New Name", revision: 8 });
const secondResult = await second;
check(secondResult.revision === 8, "newer refresh should return revision 8");

pending[0].resolve({ userId: "user-1", displayName: "Old Name", revision: 7 });
const firstResult = await first;
const cached = cache.get("user-1");
check(cached.revision === 8, `stale refresh replaced revision 8 with ${cached.revision}`);
check(cached.displayName === "New Name", `cache contains ${cached.displayName}`);
check(firstResult.revision === 8, `stale refresh returned revision ${firstResult.revision}`);

const third = cache.refresh("user-1");
check(pending.length === 3, "sequential refresh should start a fetch");
pending[2].resolve({ userId: "user-1", displayName: "Newest Name", revision: 9 });
const thirdResult = await third;
check(thirdResult.revision === 9, "newer revision should replace the cached one");
check(cache.get("user-1").displayName === "Newest Name", "newer payload should be cached");

console.log("CHECK_OK");
