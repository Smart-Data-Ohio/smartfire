/// <reference lib="webworker" />

/**
 * Which windows hold a call, kept where the next run of the worker finds it. The browser stops a
 * worker that sat idle for seconds and starts a fresh one for the next push or click. That one
 * remembers nothing, and a page says it holds a call only when the call starts or a worker asks.
 */

/**
 * The cache the list lives in. It isn't one of the build caches (`smartfire-spa-…`), so pruning
 * those never deletes it.
 */
export const CALL_STATE_CACHE = "smartfire-call-state";

/** The part of Cache Storage the list needs. */
export interface CallStateStorage {
  readonly match: CacheStorage["match"];
  readonly delete: CacheStorage["delete"];
  readonly open: (name: string) => Promise<Pick<Cache, "put">>;
}

export interface CallClientRecord {
  /** The window ids last saved: none when nothing was, or when storage can't be read. */
  read(): Promise<readonly string[]>;
  /** Saves `ids` in place of the last list. Storage that refuses loses them, and nothing else. */
  write(ids: readonly string[]): Promise<void>;
}

/** The ids in a saved list; whatever else storage held counts as none. */
async function savedIds(saved: Response): Promise<readonly string[]> {
  const value: unknown = await saved.json();

  if (!Array.isArray(value)) {
    return [];
  }

  const items: readonly unknown[] = value;
  const ids: string[] = [];

  for (const item of items) {
    if (!(item instanceof Object) && String(item) === item) {
      ids.push(item);
    }
  }

  return ids;
}

export function callClientRecord(storage: CallStateStorage, origin: string): CallClientRecord {
  // A cache holds responses by URL. No request is ever answered from this one.
  const key = new URL("/app/call-state.json", origin).href;

  return {
    async read() {
      try {
        const saved = await storage.match(key, { cacheName: CALL_STATE_CACHE });

        return saved === undefined ? [] : await savedIds(saved);
      } catch {
        // No Cache Storage here, or nothing readable in it: no window is known to hold a call.
        return [];
      }
    },

    async write(ids) {
      try {
        if (ids.length === 0) {
          await storage.delete(CALL_STATE_CACHE);

          return;
        }

        const cache = await storage.open(CALL_STATE_CACHE);

        await cache.put(
          key,
          new Response(JSON.stringify(ids), { headers: { "content-type": "application/json" } }),
        );
      } catch {
        // Private browsing and a full disk refuse the write. The worker still knows the list
        // for as long as it runs, as it did before the list was saved.
      }
    },
  };
}
