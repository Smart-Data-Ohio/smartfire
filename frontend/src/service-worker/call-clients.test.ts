import { describe, expect, it, vi } from "vitest";
import { CACHE_PREFIX } from "./cache.ts";
import { CALL_STATE_CACHE, type CallStateStorage, callClientRecord } from "./call-clients.ts";

const origin = "https://smartfire.test";

const KEY = `${origin}/app/call-state.json`;

/** Cache Storage holding response bodies by cache name, then URL. */
function storage() {
  const buckets = new Map<string, Map<string, string>>();

  const caches = {
    delete: vi.fn(async (name: string) => buckets.delete(name)),
    match: vi.fn(async (url: RequestInfo | URL, options?: MultiCacheQueryOptions) => {
      const body = buckets.get(options?.cacheName ?? "")?.get(String(url));

      return body === undefined ? undefined : new Response(body);
    }),
    open: vi.fn(async (name: string) => {
      const bucket = buckets.get(name) ?? new Map<string, string>();

      buckets.set(name, bucket);

      return {
        put: async (url: RequestInfo | URL, response: Response) => {
          bucket.set(String(url), await response.text());
        },
      };
    }),
  } satisfies CallStateStorage;

  return { buckets, caches };
}

describe("the saved list of windows in a call", () => {
  it("gives back what was last saved, to any later reader", async () => {
    const f = storage();

    await callClientRecord(f.caches, origin).write(["a", "b"]);
    await callClientRecord(f.caches, origin).write(["b", "c"]);

    await expect(callClientRecord(f.caches, origin).read()).resolves.toEqual(["b", "c"]);
  });

  it("lives in a cache of its own, which pruning the build caches leaves alone", async () => {
    const f = storage();

    await callClientRecord(f.caches, origin).write(["a"]);

    expect([...f.buckets.keys()]).toEqual([CALL_STATE_CACHE]);
    expect(CALL_STATE_CACHE).toBe("smartfire-call-state");
    expect(CALL_STATE_CACHE.startsWith(CACHE_PREFIX)).toBe(false);
  });

  it("leaves no cache behind once no window holds a call", async () => {
    const f = storage();
    const record = callClientRecord(f.caches, origin);

    await record.write(["a"]);
    await record.write([]);

    expect(f.buckets.size).toBe(0);
    await expect(record.read()).resolves.toEqual([]);
  });

  it("reads nothing saved as no calls, without making a cache to look in", async () => {
    const f = storage();

    await expect(callClientRecord(f.caches, origin).read()).resolves.toEqual([]);
    expect(f.caches.open).not.toHaveBeenCalled();
    expect(f.buckets.size).toBe(0);
  });

  it.each([
    ["text that isn't JSON", "not json"],
    ["an object", '{"a":true}'],
    ["null", "null"],
    ["a string", '"a"'],
  ])("reads %s as no calls", async (_case, body) => {
    const f = storage();

    f.buckets.set(CALL_STATE_CACHE, new Map([[KEY, body]]));

    await expect(callClientRecord(f.caches, origin).read()).resolves.toEqual([]);
  });

  it("keeps only the ids in a list that holds other things too", async () => {
    const f = storage();

    f.buckets.set(CALL_STATE_CACHE, new Map([[KEY, '["a",12,null,{"id":"b"},["c"],"d"]']]));

    await expect(callClientRecord(f.caches, origin).read()).resolves.toEqual(["a", "d"]);
  });

  it("does nothing where the browser has no Cache Storage to keep it in", async () => {
    // What calling a method the browser doesn't have does.
    const missing = (): never => {
      throw new TypeError("caches.open is not a function");
    };

    const record = callClientRecord({ match: missing, delete: missing, open: missing }, origin);

    await expect(record.write(["a"])).resolves.toBeUndefined();
    await expect(record.write([])).resolves.toBeUndefined();
    await expect(record.read()).resolves.toEqual([]);
  });

  it("loses the list, and nothing else, when storage refuses", async () => {
    const f = storage();
    const record = callClientRecord(f.caches, origin);

    f.caches.open.mockRejectedValue(new DOMException("Quota exceeded", "QuotaExceededError"));
    f.caches.match.mockRejectedValue(new DOMException("Not allowed", "SecurityError"));
    f.caches.delete.mockRejectedValue(new DOMException("Not allowed", "SecurityError"));

    await expect(record.write(["a"])).resolves.toBeUndefined();
    await expect(record.write([])).resolves.toBeUndefined();
    await expect(record.read()).resolves.toEqual([]);
  });
});
