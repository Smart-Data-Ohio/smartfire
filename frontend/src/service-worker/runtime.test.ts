import { describe, expect, it } from "vitest";
import { cacheName } from "./cache.ts";
import {
  type CacheCoordinator,
  PRECACHE_CONCURRENCY,
  reusableCopy,
  type WorkerBuild,
  WorkerCache,
  type WorkerCacheStorage,
} from "./runtime.ts";

const origin = "https://smartfire.test";

/** CacheStorage.delete unlinks the cache; a previously opened handle can still receive writes. */
class MemoryStorage implements WorkerCacheStorage {
  private readonly contents = new Map<string, Map<string, Response>>();

  async keys(): Promise<string[]> {
    return [...this.contents.keys()];
  }

  async delete(name: string): Promise<boolean> {
    return this.contents.delete(name);
  }

  async open(name: string): Promise<Pick<Cache, "keys" | "put">> {
    const content = this.contents.get(name) ?? new Map<string, Response>();

    this.contents.set(name, content);

    return {
      put: async (request, response) => {
        content.set(new Request(request).url, response.clone());
      },
      keys: async () => [...content.keys()].map((url) => new Request(url)),
    };
  }

  async match(
    request: Parameters<CacheStorage["match"]>[0],
    options?: Parameters<CacheStorage["match"]>[1],
  ): Promise<Response | undefined> {
    const url = new Request(request).url;

    if (options?.cacheName !== undefined) {
      return this.contents.get(options.cacheName)?.get(url)?.clone();
    }

    for (const cache of this.contents.values()) {
      const response = cache.get(url);

      if (response !== undefined) {
        return response.clone();
      }
    }

    return undefined;
  }
}

/** Shared by distinct worker contexts, as the origin-wide Web Lock is in the browser. */
class SharedCoordinator implements CacheCoordinator {
  private pending: Promise<void> = Promise.resolve();

  run<Result>(work: () => Promise<Result>): Promise<Result> {
    const result = this.pending.then(work);

    this.pending = result.then(
      () => undefined,
      () => undefined,
    );

    return result;
  }
}

function build(version: string): WorkerBuild & { readonly precache: readonly [string, string] } {
  return {
    version,
    page: `/app/assets/index-${version.repeat(8)}.js`,
    offline: "/offline.html",
    precache: [`/app/assets/chunk-${version.repeat(8)}.js`, "/offline.html"],
  };
}

/** The media type a server sends for `url`'s extension. */
function servedType(url: string): string {
  return url.endsWith(".html") ? "text/html; charset=utf-8" : "text/javascript; charset=utf-8";
}

const network: typeof fetch = async (input) =>
  new Response("complete asset bytes", {
    headers: { "Content-Type": servedType(new Request(input).url) },
  });

/** Fetches with `network`, recording each URL asked for. */
function recording() {
  const fetched: string[] = [];

  const recordingFetch: typeof fetch = async (input, init) => {
    fetched.push(new Request(input).url);

    return network(input, init);
  };

  return { fetched, fetch: recordingFetch };
}

describe("service worker cache lifecycle coordination", () => {
  it("retains a live pre-cutover build when the offline URL moves to the root", async () => {
    const storage = new MemoryStorage();
    const coordinator = new SharedCoordinator();

    const legacy = {
      ...build("a"),
      offline: "/app/offline.html",
      precache: [build("a").precache[0], "/app/offline.html"],
    };

    const old = new WorkerCache(legacy, origin, storage, network, coordinator);
    const live = [new URL(legacy.page, origin).href];

    await old.install();
    await old.activate(live);

    const previous = new WorkerCache(build("b"), origin, storage, network, coordinator);

    await previous.install();
    await previous.activate(live);

    let legacyNetworkRequests = 0;

    const currentNetwork: typeof fetch = async (input) => {
      if (new Request(input).url === new URL(legacy.precache[0] ?? "", origin).href) {
        legacyNetworkRequests += 1;
        throw new Error("The pre-cutover chunk is no longer on the server");
      }

      return network(input);
    };

    const current = new WorkerCache(build("c"), origin, storage, currentNetwork, coordinator);

    await current.install();
    await current.activate(live);
    await current.prune(live);

    expect((await storage.keys()).sort()).toEqual([cacheName("a"), cacheName("b"), cacheName("c")]);
    expect(current.handles(new Request(new URL(legacy.precache[0] ?? "", origin)))).toBe(true);

    const response = await current.response(new Request(new URL(legacy.precache[0] ?? "", origin)));

    expect(await response?.text()).toBe("complete asset bytes");
    expect(legacyNetworkRequests).toBe(0);

    const marker = await storage.match(`${origin}/app/offline.html.activation`, {
      cacheName: cacheName("a"),
    });

    expect(await marker?.json()).toMatchObject({ page: live[0], activation: 1 });

    await current.prune([]);
    expect((await storage.keys()).sort()).toEqual([cacheName("b"), cacheName("c")]);
    expect(await storage.match(new URL(legacy.precache[0] ?? "", origin).href)).toBeUndefined();
    expect(
      await current.response(new Request(new URL(legacy.precache[0] ?? "", origin))),
    ).toBeNull();
  });

  it("pins an activated rollback cache while its installer fetches, without blocking serving or pruning", async () => {
    const storage = new MemoryStorage();
    const coordinator = new SharedCoordinator();
    const a = new WorkerCache(build("a"), origin, storage, network, coordinator);
    const c = new WorkerCache(build("c"), origin, storage, network, coordinator);
    const d = new WorkerCache(build("d"), origin, storage, network, coordinator);
    const liveA = [new URL(build("a").page, origin).href];

    await a.install();
    await a.activate(liveA);
    await c.install();
    await c.activate(liveA);
    await d.install();
    await d.activate(liveA);

    const fetching = Promise.withResolvers<void>();
    const resume = Promise.withResolvers<void>();

    const rollbackNetwork: typeof fetch = async () => {
      fetching.resolve();
      await resume.promise;

      return new Response("rollback asset bytes");
    };

    const rollback = new WorkerCache(build("a"), origin, storage, rollbackNetwork, coordinator);
    const installing = rollback.install();

    await fetching.promise;

    try {
      // The last A page closed. D's fetch/message pruning must not delete its reused cache.
      await d.prune([]);
      expect(await storage.keys()).toContain(cacheName("a"));
      const asset = await d.response(new Request(new URL(build("a").precache[0], origin)));

      expect(await asset?.text()).toBe("complete asset bytes");
    } finally {
      resume.resolve();
    }

    await installing;
    await rollback.activate([]);
    expect((await storage.keys()).sort()).toEqual([cacheName("a"), cacheName("d")]);
    expect(
      await (
        await storage.match(new URL(build("a").precache[0], origin).href, {
          cacheName: cacheName("a"),
        })
      )?.text(),
    ).toBe("rollback asset bytes");
  });

  it("uses the global activation order when a stale older worker finishes pruning", async () => {
    const storage = new MemoryStorage();
    const coordinator = new SharedCoordinator();

    const a = new WorkerCache(build("a"), origin, storage, network, coordinator);

    const workers = [
      a,
      ...["b", "c", "d"].map(
        (version) => new WorkerCache(build(version), origin, storage, network, coordinator),
      ),
    ];

    const liveA = [new URL(build("a").page, origin).href];

    for (const worker of workers) {
      await worker.install();
      await worker.activate(liveA);
    }

    await a.prune([]);
    expect((await storage.keys()).sort()).toEqual([cacheName("c"), cacheName("d")]);
  });

  it("conservatively retains a persistent pin after a rollback installation fails", async () => {
    const storage = new MemoryStorage();
    const coordinator = new SharedCoordinator();
    const liveA = [new URL(build("a").page, origin).href];

    for (const version of ["a", "c", "d"]) {
      const worker = new WorkerCache(build(version), origin, storage, network, coordinator);

      await worker.install();
      await worker.activate(liveA);
    }

    const failure = new Error("The installer went offline");

    const failingNetwork: typeof fetch = async () => {
      throw failure;
    };

    const rollback = new WorkerCache(build("a"), origin, storage, failingNetwork, coordinator);

    await expect(rollback.install()).rejects.toBe(failure);
    await new WorkerCache(build("d"), origin, storage, network, coordinator).prune([]);
    expect((await storage.keys()).sort()).toEqual([cacheName("a"), cacheName("c"), cacheName("d")]);
  });

  it("keeps installation and serving functional but never prunes without cross-worker locking", async () => {
    const storage = new MemoryStorage();

    for (const version of ["a", "b", "c"]) {
      const worker = new WorkerCache(build(version), origin, storage, network);

      await worker.install();
      await worker.activate([]);
      await worker.prune([]);

      const response = await worker.response(
        new Request(new URL(build(version).precache[0], origin)),
      );

      expect(await response?.text()).toBe("complete asset bytes");
    }

    expect((await storage.keys()).sort()).toEqual([cacheName("a"), cacheName("b"), cacheName("c")]);
  });
});

describe("service worker precache install", () => {
  it("copies fingerprinted assets an earlier build holds and fetches only the rest", async () => {
    const storage = new MemoryStorage();
    const shared = "/app/assets/shared-ssssssss.js";
    const previous = { ...build("a"), precache: [...build("a").precache, shared] };

    await new WorkerCache(previous, origin, storage, network).install();

    const fetched: string[] = [];

    const counting: typeof fetch = async (input) => {
      fetched.push(new Request(input).url);

      return new Response("fresh bytes");
    };

    const next = { ...build("b"), precache: [...build("b").precache, shared] };

    await new WorkerCache(next, origin, storage, counting).install();

    // The new chunk and the fixed offline page come from the network; the shared chunk doesn't.
    expect(fetched).toEqual([
      new URL(build("b").precache[0], origin).href,
      new URL("/offline.html", origin).href,
    ]);
    expect(
      await (
        await storage.match(new URL(shared, origin).href, { cacheName: cacheName("b") })
      )?.text(),
    ).toBe("complete asset bytes");
  });

  it("fetches in list order with at most PRECACHE_CONCURRENCY requests in flight", async () => {
    const storage = new MemoryStorage();

    const precache = Array.from(
      { length: PRECACHE_CONCURRENCY * 3 },
      (_, index) => `/app/assets/chunk${index}-${"f".repeat(8)}.js`,
    );

    const started: string[] = [];
    let inFlight = 0;
    let peak = 0;

    const slow: typeof fetch = async (input) => {
      started.push(new URL(new Request(input).url).pathname);
      inFlight += 1;
      peak = Math.max(peak, inFlight);
      await new Promise((resolve) => setTimeout(resolve, 1));
      inFlight -= 1;

      return new Response("bytes");
    };

    await new WorkerCache({ ...build("f"), precache }, origin, storage, slow).install();

    expect(started).toEqual(precache);
    expect(peak).toBe(PRECACHE_CONCURRENCY);
  });

  it("stops starting requests after one fails", async () => {
    const storage = new MemoryStorage();

    const precache = Array.from(
      { length: PRECACHE_CONCURRENCY * 3 },
      (_, index) => `/app/assets/chunk${index}-${"g".repeat(8)}.js`,
    );

    const failure = new Error("offline");
    let calls = 0;

    const failing: typeof fetch = async () => {
      calls += 1;

      if (calls === 1) throw failure;

      await new Promise((resolve) => setTimeout(resolve, 1));

      return new Response("bytes");
    };

    await expect(
      new WorkerCache({ ...build("g"), precache }, origin, storage, failing).install(),
    ).rejects.toBe(failure);
    expect(calls).toBeLessThan(precache.length);
  });

  it("rejects only once the requests already running have finished writing", async () => {
    const storage = new MemoryStorage();

    const precache = Array.from(
      { length: PRECACHE_CONCURRENCY * 3 },
      (_, index) => `/app/assets/chunk${index}-${"h".repeat(8)}.js`,
    );

    const failure = new Error("offline");
    let calls = 0;
    let writes = 0;
    const open = storage.open.bind(storage);

    storage.open = async (name) => {
      const cache = await open(name);

      return {
        keys: cache.keys,
        put: async (request, response) => {
          if (precache.includes(new URL(new Request(request).url).pathname)) writes += 1;
          await cache.put(request, response);
        },
      };
    };

    const failing: typeof fetch = async () => {
      calls += 1;

      if (calls === 1) throw failure;

      await new Promise((resolve) => setTimeout(resolve, 5));

      return new Response("bytes");
    };

    await expect(
      new WorkerCache({ ...build("h"), precache }, origin, storage, failing).install(),
    ).rejects.toBe(failure);

    // Every request already running wrote before the rejection; none started after the failure.
    const written = writes;

    expect(written).toBe(PRECACHE_CONCURRENCY - 1);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(writes).toBe(written);
    expect(calls).toBe(PRECACHE_CONCURRENCY);
  });

  it("reads no earlier caches when there are none", async () => {
    const storage = new MemoryStorage();
    const looked: string[] = [];
    const match = storage.match.bind(storage);

    storage.match = async (request, options) => {
      looked.push(new Request(request).url);

      return match(request, options);
    };

    await new WorkerCache(build("h"), origin, storage, network).install();

    expect(looked.filter((url) => url.includes("/app/assets/chunk-"))).toEqual([]);
  });

  it("downloads again an earlier copy that isn't a whole, storable asset of its type", async () => {
    const shared = "/app/assets/shared-ssssssss.js";
    const url = new URL(shared, origin).href;
    const js = { "Content-Type": "text/javascript" };

    const unusable = {
      partial: new Response("part", { status: 206, headers: js }),
      "not 200": new Response("bytes", { status: 203, headers: js }),
      "no-store": new Response("bytes", { headers: { ...js, "Cache-Control": "no-store" } }),
      "Vary: *": new Response("bytes", { headers: { ...js, Vary: "*" } }),
      "an HTML page": new Response("<!doctype html>", { headers: { "Content-Type": "text/html" } }),
      "no type": new Response(new Blob(["bytes"])),
    };

    for (const [why, response] of Object.entries(unusable)) {
      const storage = new MemoryStorage();

      await (await storage.open(cacheName("a"))).put(url, response);

      const wire = recording();
      const next = { ...build("b"), precache: [...build("b").precache, shared] };

      await new WorkerCache(next, origin, storage, wire.fetch).install();

      expect(wire.fetched, why).toContain(url);
      expect(await (await storage.match(url, { cacheName: cacheName("b") }))?.text(), why).toBe(
        "complete asset bytes",
      );
    }
  });

  it("never reuses a redirected response", () => {
    const url = new URL("/app/assets/shared-ssssssss.js", origin).href;
    const direct = new Response("bytes", { headers: { "Content-Type": "text/javascript" } });
    const redirected = new Response("bytes", { headers: { "Content-Type": "text/javascript" } });

    Object.defineProperty(redirected, "redirected", { value: true });
    expect(reusableCopy(url, direct)).toBe(true);
    expect(reusableCopy(url, redirected)).toBe(false);
    expect(
      reusableCopy(
        new URL("/app/assets/font-ssssssss.unknown", origin).href,
        new Response("bytes", { headers: { "Content-Type": "application/octet-stream" } }),
      ),
    ).toBe(false);
  });

  it("downloads an asset whose earlier copy can't be read", async () => {
    const storage = new MemoryStorage();
    const shared = "/app/assets/shared-ssssssss.js";
    const url = new URL(shared, origin).href;

    await new WorkerCache(
      { ...build("a"), precache: [...build("a").precache, shared] },
      origin,
      storage,
      network,
    ).install();

    const match = storage.match.bind(storage);

    storage.match = async (request, options) => {
      if (new Request(request).url === url && options?.cacheName === cacheName("a")) {
        throw new Error("cache entry is unreadable");
      }

      return match(request, options);
    };

    const wire = recording();

    await new WorkerCache(
      { ...build("b"), precache: [...build("b").precache, shared] },
      origin,
      storage,
      wire.fetch,
    ).install();

    expect(wire.fetched).toContain(url);
    expect(await (await storage.match(url, { cacheName: cacheName("b") }))?.text()).toBe(
      "complete asset bytes",
    );
  });
});
