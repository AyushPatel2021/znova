// zn-build's own bounds (rule 18): the settings and their ranges (ZN-M122), and the bounded pool the
// sandboxes run in, proven by counting what runs at once, never by the clock.

import assert from "node:assert/strict";
import { availableParallelism } from "node:os";
import { test } from "node:test";

import { inTurn } from "../src/sandbox.ts";
import { cacheFolder, CHECK_BATCH_BYTES, CHECK_BATCH_FOLDERS, CHECK_MS, CHECK_REQUEST_MS, SANDBOXES, wholeSetting } from "../src/settings.ts";
import { SHADOW_BATCH_BYTES, SHADOW_BATCH_FOLDERS, SHADOW_REQUEST_MS, SHADOW_TIMEOUT_MS } from "../src/shadow.ts";

test("each setting: the option, then its variable, then its default; its bounds are accepted, one past them is ZN-M122", () => {
  assert.equal(SANDBOXES.fallback, Math.min(availableParallelism(), 4));
  assert.equal(CHECK_BATCH_BYTES.fallback, 32 * 1024 * 1024);
  assert.equal(CHECK_BATCH_FOLDERS.fallback, 16);
  assert.equal(SHADOW_BATCH_BYTES, CHECK_BATCH_BYTES.fallback);
  assert.equal(SHADOW_BATCH_FOLDERS, CHECK_BATCH_FOLDERS.fallback);
  assert.equal(CHECK_MS.fallback, 30_000);
  assert.equal(CHECK_REQUEST_MS.fallback, 10_000);
  assert.equal(SHADOW_TIMEOUT_MS, CHECK_MS.fallback);
  assert.equal(SHADOW_REQUEST_MS, CHECK_REQUEST_MS.fallback);
  for (const setting of [SANDBOXES, CHECK_BATCH_BYTES, CHECK_BATCH_FOLDERS, CHECK_MS, CHECK_REQUEST_MS]) {
    assert.equal(wholeSetting(setting, undefined, {}), setting.fallback, setting.name);
    assert.equal(wholeSetting(setting, undefined, { [setting.name]: "" }), setting.fallback, setting.name);
    assert.equal(wholeSetting(setting, undefined, { [setting.name]: String(setting.min) }), setting.min, setting.name);
    assert.equal(wholeSetting(setting, undefined, { [setting.name]: String(setting.max) }), setting.max, setting.name);
    assert.equal(wholeSetting(setting, setting.min, { [setting.name]: String(setting.max) }), setting.min, `${setting.name}: the option wins`);
    for (const bad of [String(setting.min - 1), String(setting.max + 1), "-1", "1.5", "2e3", " 4", "x"]) {
      assert.throws(
        () => wholeSetting(setting, undefined, { [setting.name]: bad }),
        new RegExp(`^DefinitionError: ZN-M122: ${setting.name} is ${JSON.stringify(bad).replace(/[.+]/g, "\\$&")}, not a whole number from ${String(setting.min)} to ${String(setting.max)}`),
        `${setting.name}=${bad}`,
      );
    }
    assert.throws(() => wholeSetting(setting, setting.max + 1, {}), /ZN-M122/, `${setting.name}: an option out of range`);
  }
  assert.equal(SANDBOXES.max, 64);
  assert.equal(CHECK_BATCH_BYTES.max, 256 * 1024 * 1024);
  assert.equal(CHECK_BATCH_FOLDERS.max, 64);
  assert.deepEqual([CHECK_MS.min, CHECK_MS.max, CHECK_REQUEST_MS.min, CHECK_REQUEST_MS.max], [1000, 3_600_000, 100, 3_600_000]);
});

test("the build cache folder: ZN_BUILD_CACHE, off, or the user's cache folder; a relative path is ZN-M122", () => {
  const home = (): string => "/home/someone";
  assert.equal(cacheFolder({}, home), "/home/someone/.cache/znova/zn-build");
  assert.equal(cacheFolder({ ZN_BUILD_CACHE: "" }, home), "/home/someone/.cache/znova/zn-build");
  assert.equal(cacheFolder({ XDG_CACHE_HOME: "/var/cache/me" }, home), "/var/cache/me/znova/zn-build");
  assert.equal(cacheFolder({ XDG_CACHE_HOME: "relative" }, home), "/home/someone/.cache/znova/zn-build", "a relative XDG_CACHE_HOME is ignored, as the spec says");
  assert.equal(cacheFolder({ ZN_BUILD_CACHE: "/tmp/zn-cache", XDG_CACHE_HOME: "/var/cache/me" }, home), "/tmp/zn-cache");
  assert.equal(cacheFolder({ ZN_BUILD_CACHE: "off" }, home), undefined);
  assert.equal(
    cacheFolder({}, () => ""),
    undefined,
    "no home: no cache",
  );
  assert.equal(
    cacheFolder({}, () => {
      throw new Error("no user");
    }),
    undefined,
  );
  assert.throws(() => cacheFolder({ ZN_BUILD_CACHE: "cache" }, home), /^DefinitionError: ZN-M122: ZN_BUILD_CACHE is "cache", neither "off" nor an absolute path/);
});

/** A task the test settles by hand, so what runs at once is counted, not timed. */
interface Held {
  readonly index: number;
  readonly signal: AbortSignal;
  settle(error?: Error): void;
}

/** Yield until the pool has started what it will start. */
async function settled(): Promise<void> {
  for (let i = 0; i < 10; i += 1) await Promise.resolve();
}

test("inTurn runs at most its limit at once, starts in order and answers in order", async () => {
  for (const [count, limit] of [
    [5, 2],
    [3, 3],
    [2, 5],
    [4, 1],
  ] as const) {
    const running: Held[] = [];
    let most = 0;
    let started = 0;
    const order: number[] = [];
    const outcome = inTurn(count, limit, (index, signal) => {
      started += 1;
      order.push(index);
      return new Promise<number>((resolve, reject) => {
        running.push({ index, signal, settle: (error) => (error === undefined ? resolve(index * 10) : reject(error)) });
        most = Math.max(most, running.length);
      });
    });
    await settled();
    assert.equal(running.length, Math.min(count, limit), `${String(count)} tasks, limit ${String(limit)}: as many as the limit start`);
    while (running.length > 0) {
      // The last started settles first: the others keep their places.
      running.pop()?.settle();
      await settled();
    }
    assert.deepEqual(await outcome, Array.from({ length: count }, (_, i) => i * 10));
    assert.equal(started, count);
    assert.equal(most, Math.min(count, limit), "never more than the limit at once");
    assert.deepEqual(
      order,
      Array.from({ length: count }, (_, i) => i),
    );
  }
});

test("inTurn: a failure starts nothing later, stops the later running tasks and gives the first failure in order", async () => {
  const running = new Map<number, Held>();
  const outcome = inTurn(6, 3, (index, signal) => {
    return new Promise<number>((resolve, reject) => {
      const held: Held = { index, signal, settle: (error) => (error === undefined ? resolve(index) : reject(error)) };
      running.set(index, held);
      signal.addEventListener("abort", () => reject(new Error(`stopped ${String(index)}`)), { once: true });
    });
  });
  outcome.catch(() => undefined);
  await settled();
  assert.deepEqual([...running.keys()], [0, 1, 2]);
  // Task 2 fails first; task 1 is later found to fail too: the error is task 1's, as one by one.
  running.get(2)?.settle(new Error("two failed"));
  await settled();
  assert.deepEqual([...running.keys()], [0, 1, 2], "nothing after the failed task starts");
  running.get(1)?.settle(new Error("one failed"));
  await settled();
  running.get(0)?.settle();
  await assert.rejects(() => outcome, /^Error: one failed$/);
  assert.deepEqual([...running.keys()], [0, 1, 2]);

  // A later running task is stopped through its signal; an earlier one runs to its end.
  const second = new Map<number, Held>();
  const stopped = inTurn(4, 3, (index, signal) => {
    return new Promise<number>((resolve, reject) => {
      second.set(index, { index, signal, settle: (error) => (error === undefined ? resolve(index) : reject(error)) });
      signal.addEventListener("abort", () => reject(new Error(`stopped ${String(index)}`)), { once: true });
    });
  });
  stopped.catch(() => undefined);
  await settled();
  second.get(1)?.settle(new Error("one failed"));
  await settled();
  assert.equal(second.get(2)?.signal.aborted, true, "the later task is stopped");
  assert.equal(second.get(0)?.signal.aborted, false, "the earlier task is not");
  assert.equal(second.has(3), false, "no task after the failure starts");
  second.get(0)?.settle();
  await assert.rejects(() => stopped, /^Error: one failed$/);
  // Nothing to run: no task, no answer missing.
  assert.deepEqual(
    await inTurn(0, 4, () => Promise.resolve(1)),
    [],
  );
});
