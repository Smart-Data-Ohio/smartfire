import {
  CACHE_PREFIX,
  type CacheActivation,
  cacheName,
  latestCache,
  nextActivation,
  obsoleteCaches,
  previousCache,
} from "./cache.ts";
import { canCache, isSpaAsset, requestPolicy } from "./policy.ts";

/** Precache requests in flight at once: a phone installs a few hundred files before push works. */
export const PRECACHE_CONCURRENCY = 8;

/** The media type a fingerprinted asset with each extension is served as. */
const ASSET_TYPES: ReadonlyMap<string, string> = new Map([
  ["js", "text/javascript"],
  ["mjs", "text/javascript"],
  ["css", "text/css"],
  ["wasm", "application/wasm"],
  ["json", "application/json"],
  ["map", "application/json"],
  ["webmanifest", "application/manifest+json"],
  ["html", "text/html"],
  ["svg", "image/svg+xml"],
  ["png", "image/png"],
  ["jpg", "image/jpeg"],
  ["jpeg", "image/jpeg"],
  ["gif", "image/gif"],
  ["webp", "image/webp"],
  ["avif", "image/avif"],
  ["ico", "image/x-icon"],
  ["woff", "font/woff"],
  ["woff2", "font/woff2"],
  ["ttf", "font/ttf"],
  ["otf", "font/otf"],
  ["mp3", "audio/mpeg"],
  ["ogg", "audio/ogg"],
  ["wav", "audio/wav"],
  ["mp4", "video/mp4"],
  ["webm", "video/webm"],
]);

/** JavaScript has legacy media types a server may still send. */
const JAVASCRIPT_TYPES = new Set([
  "text/javascript",
  "application/javascript",
  "application/x-javascript",
]);

/** Whether `contentType` is what an asset at `url` should be; an unknown extension never is. */
function typeMatchesExtension(url: string, contentType: string | null): boolean {
  const extension = new URL(url).pathname.split(".").pop()?.toLowerCase() ?? "";
  const expected = ASSET_TYPES.get(extension);
  const actual = contentType?.split(";")[0]?.trim().toLowerCase() ?? "";

  if (expected === undefined || actual === "") {
    return false;
  }

  return expected === "text/javascript" ? JAVASCRIPT_TYPES.has(actual) : actual === expected;
}

/**
 * Whether an earlier build's cached `response` for `url` can stand in for a download: a whole,
 * direct 200 that may be stored, of the type its extension names. Anything else is fetched again.
 */
export function reusableCopy(url: string, response: Response): boolean {
  return (
    response.status === 200 &&
    !response.redirected &&
    canCache(response) &&
    typeMatchesExtension(url, response.headers.get("Content-Type"))
  );
}

/**
 * Runs `work` on each item with at most `limit` running, starting them in order. The first
 * failure stops new items from starting; once the running ones settle, it rejects with that
 * failure, so nothing is still writing when the caller sees the rejection.
 */
async function eachConcurrently<Item>(
  items: readonly Item[],
  limit: number,
  work: (item: Item) => Promise<void>,
): Promise<void> {
  const queue = items.values();
  const failures: unknown[] = [];

  const run = async () => {
    for (const item of queue) {
      if (failures.length > 0) {
        return;
      }

      try {
        await work(item);
      } catch (error) {
        failures.push(error);

        return;
      }
    }
  };

  await Promise.allSettled(Array.from({ length: Math.min(limit, items.length) }, run));

  if (failures.length > 0) {
    throw failures[0];
  }
}

export interface WorkerBuild {
  readonly version: string;
  readonly precache: readonly string[];
  readonly offline: string;
  readonly page: string;
}

/** The small Cache API surface used by the worker, also exercised by lifecycle tests. */
export interface WorkerCacheStorage {
  readonly keys: CacheStorage["keys"];
  readonly delete: CacheStorage["delete"];
  readonly match: CacheStorage["match"];
  readonly open: (name: string) => Promise<Pick<Cache, "keys" | "put">>;
}

export interface CacheCoordinator {
  run<Result>(work: () => Promise<Result>): Promise<Result>;
}

/** Browser APIs stay at this boundary; request selection and cache retention are pure modules. */
export class WorkerCache {
  readonly name: string;
  private readonly origin: string;
  private readonly storage: WorkerCacheStorage;
  private readonly fetch: typeof fetch;
  private readonly build: WorkerBuild;
  private readonly marker: string;
  private readonly currentUrls: ReadonlySet<string>;
  private readonly assetPrefix: string;
  private previousUrls: Promise<ReadonlySet<string>> | null = null;
  private readonly coordinator: CacheCoordinator | null;

  constructor(
    build: WorkerBuild,
    origin: string,
    storage: WorkerCacheStorage,
    network: typeof fetch,
    coordinator: CacheCoordinator | null = null,
  ) {
    this.build = build;
    this.origin = origin;
    this.storage = storage;
    this.fetch = (...args) => network(...args);
    this.coordinator = coordinator;
    this.name = cacheName(build.version);
    // Keep pre-cutover activation markers readable so live pages retain their build caches.
    this.marker = new URL("../offline.html.activation", new URL(build.page, origin)).href;
    this.currentUrls = new Set(build.precache.map((path) => new URL(path, origin).href));
    this.assetPrefix = new URL(".", new URL(build.page, origin)).pathname;
  }

  handles(request: Request): boolean {
    const url = new URL(request.url);

    return (
      request.method === "GET" &&
      url.origin === this.origin &&
      (requestPolicy(request, this.origin, this.currentUrls) !== "network" ||
        isSpaAsset(url.pathname, this.assetPrefix))
    );
  }

  async install(): Promise<void> {
    await this.coordinate(async () => {
      const existing = (await this.activations()).find((cache) => cache.name === this.name);
      const cache = await this.storage.open(this.name);

      // A rollback reuses an activated cache. Pin it under the same origin-wide lock used by
      // pruning, preserving its activation/page so existing tabs can still read its assets.
      await cache.put(
        this.marker,
        new Response(
          JSON.stringify({
            activation: existing?.activation ?? null,
            page: existing?.page ?? new URL(this.build.page, this.origin).href,
            installing: true,
          }),
        ),
      );
    });
    const cache = await this.storage.open(this.name);
    const urls = [...this.currentUrls];
    const copied = new Set<string>();

    // Fingerprinted chunks an earlier build already holds can't differ; copy them rather than
    // download them again. Never from this build's own cache, so a rollback re-fetches its files.
    const earlier = (await this.storage.keys()).filter(
      (name) => name !== this.name && name.startsWith(CACHE_PREFIX),
    );

    if (earlier.length > 0) {
      await eachConcurrently(urls, PRECACHE_CONCURRENCY, async (url) => {
        if (!isSpaAsset(new URL(url).pathname, this.assetPrefix)) {
          return;
        }

        // A copy that fails to read or store is downloaded with the rest instead.
        try {
          const copy = await this.cachedElsewhere(url, earlier);

          if (copy !== undefined) {
            await cache.put(url, copy);
            copied.add(url);
          }
        } catch {
          copied.delete(url);
        }
      });
    }

    // The persistent pin protects the cache while these network requests run without a lock.
    // addAll would cache no-store replies. Reject an incomplete precache instead of activating it.
    const missing = urls.filter((url) => !copied.has(url));

    await eachConcurrently(missing, PRECACHE_CONCURRENCY, async (url) => {
      const request = new Request(url, { cache: "reload" });
      const response = await this.fetch(request);

      if (!canCache(response)) {
        throw new Error(`Precache response cannot be stored: ${url}`);
      }

      await cache.put(request, response);
    });
  }

  /** A storable copy of `url` from one of the `caches`, if any holds it. */
  private async cachedElsewhere(
    url: string,
    caches: readonly string[],
  ): Promise<Response | undefined> {
    for (const cacheName of caches) {
      const response = await this.storage.match(url, { cacheName, ignoreVary: true });

      if (response !== undefined && reusableCopy(url, response)) {
        return response;
      }
    }

    return undefined;
  }

  private async coordinate<Result>(work: () => Promise<Result>): Promise<Result> {
    return this.coordinator === null ? work() : this.coordinator.run(work);
  }

  private async activations(): Promise<CacheActivation[]> {
    const activations: CacheActivation[] = [];

    for (const name of await this.storage.keys()) {
      if (!name.startsWith(CACHE_PREFIX)) {
        continue;
      }

      const marker = await this.storage.match(this.marker, { cacheName: name });
      const content = marker === undefined ? "" : await marker.text();
      let activation: number | null = null;
      let page: string | null = null;
      let installing = false;

      try {
        const value: unknown = JSON.parse(content);

        if (Number.isSafeInteger(value)) {
          // A worker from before live-build reporting left a numeric activation marker.
          activation = Number(value);
        } else if (value instanceof Object) {
          if ("activation" in value && Number.isSafeInteger(value.activation)) {
            activation = Number(value.activation);
          }

          if ("page" in value && String(value.page) === value.page) {
            page = value.page;
          }

          installing = "installing" in value && value.installing === true;
        }
      } catch {
        // Incomplete or unrecognized internal metadata never proves a cache is activated.
      }

      activations.push({
        name,
        activation: activation !== null && Number.isSafeInteger(activation) ? activation : null,
        page,
        installing,
      });
    }

    return activations;
  }

  async activate(livePages: readonly (string | null)[]): Promise<void> {
    await this.coordinate(async () => {
      const activations = await this.activations();
      const cache = await this.storage.open(this.name);

      // This internal record is written only on activation, so failed installations never count.
      await cache.put(
        this.marker,
        new Response(
          JSON.stringify({
            activation: nextActivation(activations),
            page: new URL(this.build.page, this.origin).href,
            installing: false,
          }),
        ),
      );
      await this.pruneLocked(livePages);
      this.previousUrls = null;
    });
  }

  async prune(livePages: readonly (string | null)[]): Promise<void> {
    if (this.coordinator === null) {
      // Without cross-worker exclusion, reading a pin and deleting the cache is not atomic.
      // Keep caching/installing usable but retain all builds rather than risk an unsafe prune.
      return;
    }

    await this.coordinator.run(() => this.pruneLocked(livePages));
  }

  private async pruneLocked(livePages: readonly (string | null)[]): Promise<void> {
    if (this.coordinator === null) {
      return;
    }

    const activations = await this.activations();
    // An older worker can still finish an event after its replacement activates. The durable
    // activation order, read under the shared lock, identifies the actual current/previous.
    const current = latestCache(activations) ?? this.name;
    const previous = previousCache(current, activations);
    const obsolete = obsoleteCaches(current, previous, activations, livePages);

    await Promise.all(obsolete.map((name) => this.storage.delete(name)));

    if (obsolete.length > 0) {
      this.previousUrls = null;
    }
  }

  private async retainedUrls(): Promise<ReadonlySet<string>> {
    const urls = new Set(this.currentUrls);

    for (const { name, activation } of await this.activations()) {
      if (name === this.name || activation === null) {
        continue;
      }

      const cache = await this.storage.open(name);

      for (const request of await cache.keys()) {
        const url = new URL(request.url);

        // Only retained builds' hashed chunks become precached requests. The activation
        // record, offline HTML, and arbitrary cache entries cannot extend the fetch policy.
        if (url.origin === this.origin && isSpaAsset(url.pathname, this.assetPrefix)) {
          urls.add(url.href);
        }
      }
    }

    return urls;
  }

  async response(request: Request): Promise<Response | null> {
    this.previousUrls ??= this.retainedUrls();

    const policy = requestPolicy(request, this.origin, await this.previousUrls);

    if (policy === "network") {
      return null;
    }

    if (policy === "navigation") {
      try {
        return await this.fetch(request);
      } catch (error) {
        const offline = await this.storage.match(new URL(this.build.offline, this.origin).href, {
          cacheName: this.name,
          ignoreVary: true,
        });

        if (offline === undefined) {
          throw error;
        }

        return offline;
      }
    }

    // These are public, fingerprinted assets (or the fixed offline page), so Origin and encoding
    // Vary headers cannot change their content. Module fetches and install fetches send different
    // Origin headers; compare the exact URL rather than missing the precache on that difference.
    const current = await this.storage.match(request, { cacheName: this.name, ignoreVary: true });

    if (current !== undefined) {
      return current;
    }

    if (policy === "classic-asset") {
      const classic = await this.storage.match(request, {
        cacheName: "smartfire-static-v1",
        ignoreVary: true,
      });

      if (classic !== undefined) {
        return classic;
      }
    }

    if (policy === "precache" || policy === "classic-asset") {
      for (const name of await this.storage.keys()) {
        if (name === this.name || !name.startsWith(CACHE_PREFIX)) {
          continue;
        }

        const previous = await this.storage.match(request, { cacheName: name, ignoreVary: true });

        if (previous !== undefined) {
          return previous;
        }
      }
    }

    const response = await this.fetch(request);

    if (canCache(response)) {
      const cache = await this.storage.open(this.name);

      await cache.put(request, response.clone());
    }

    return response;
  }
}
