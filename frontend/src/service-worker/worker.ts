/// <reference lib="webworker" />
import { pageBuildMessage, REQUEST_PAGE_BUILD } from "./messages.ts";
import {
  notificationPath,
  preferredClient,
  resolveNotificationTarget,
  routeInPlace,
} from "./notification-click.ts";
import { installNetworkRoute } from "./routing.ts";
import { type CacheCoordinator, type WorkerBuild, WorkerCache } from "./runtime.ts";

declare const self: ServiceWorkerGlobalScope & { readonly smartfireBuild: WorkerBuild };

const coordinator: CacheCoordinator | null =
  self.navigator.locks === undefined
    ? null
    : { run: (work) => self.navigator.locks.request("smartfire-spa-cache", work) };

const cache = new WorkerCache(
  self.smartfireBuild,
  self.location.origin,
  caches,
  fetch,
  coordinator,
);

const pageBuilds = new Map<string, string>();

let maintenance: Promise<void> = Promise.resolve();

/** The snapshot, rather than remembered IDs, decides which pages are still alive. */
async function livePages(): Promise<readonly (string | null)[]> {
  const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
  const ids = new Set(windows.map((client) => client.id));

  for (const id of pageBuilds.keys()) {
    if (!ids.has(id)) {
      pageBuilds.delete(id);
    }
  }

  return windows.map((client) => {
    const page = pageBuilds.get(client.id) ?? null;

    if (page === null) {
      client.postMessage({ kind: REQUEST_PAGE_BUILD });
    }

    return page;
  });
}

/** Activation, fetch and message pruning must not delete a cache from a stale client snapshot. */
function maintain(work: () => Promise<void>): Promise<void> {
  const pending = maintenance.then(work);

  maintenance = pending.catch(() => undefined);

  return pending;
}

self.addEventListener("install", (event) => {
  event.waitUntil(
    Promise.all([
      installNetworkRoute(event, self.location.origin, self.smartfireBuild),
      cache.install(),
    ]).then(() => self.skipWaiting()),
  );
});

self.addEventListener("activate", (event) => {
  event.waitUntil(
    maintain(async () => {
      await self.clients.claim();
      await cache.activate(await livePages());
    }),
  );
});

self.addEventListener("message", (event) => {
  const page = pageBuildMessage(event, self.location.origin);
  const source = event.source;

  if (page === null || source === null || !("id" in source) || source.type !== "window") {
    return;
  }

  event.waitUntil(
    maintain(async () => {
      // A reload reports its own entry and replaces any earlier identity for this client.
      pageBuilds.set(source.id, page);
      await cache.prune(await livePages());
    }),
  );
});

self.addEventListener("fetch", (event) => {
  if (!cache.handles(event.request)) {
    return;
  }

  const pruning = maintain(async () => cache.prune(await livePages()));

  event.waitUntil(pruning);
  event.respondWith(
    pruning
      .then(() => cache.response(event.request))
      .then((response) => response ?? fetch(event.request)),
  );
});

self.addEventListener("push", (event) => {
  event.waitUntil(
    (async () => {
      const data = event.data?.json();

      await Promise.all([
        self.registration.showNotification(data.title, data.options),
        updateBadgeCount(data.options),
      ]);
    })(),
  );
});

async function updateBadgeCount(options: { readonly data: { readonly badge: number | null } }) {
  await self.navigator.setAppBadge?.(options.data.badge || 0)?.catch(() => undefined);
  const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: true });

  for (const client of clients) {
    client.postMessage({ type: "badge-pushed" });
  }
}

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  event.waitUntil(openNotification(notificationPath(event.notification)));
});

/** Exported in the worker's IIFE so the browser tests can run a click without a notification. */
export async function openNotification(path: string | null): Promise<WindowClient | null> {
  const target = resolveNotificationTarget(path, self.location.origin);
  // A worker can't navigate a window it doesn't control, so those can't show the destination.
  const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: false });
  const existing = preferredClient(clients, self.location.origin);

  if (existing === undefined) {
    return self.clients.openWindow(target.url);
  }

  let client = existing;
  let focused = false;

  // Focus first: navigating replaces the client, and its load can outlast the click's activation.
  try {
    client = (await existing.focus()) ?? existing;
    focused = true;
  } catch {
    if ((await self.clients.get(existing.id)) === undefined) {
      return self.clients.openWindow(target.url);
    }
  }

  if (target.spaHref !== null && (await routeInPlace(client, target.spaHref))) {
    return client;
  }

  const navigated = await client.navigate(target.url).catch(() => null);

  if (navigated !== null) {
    return focused ? navigated : navigated.focus().catch(() => navigated);
  }

  try {
    return await self.clients.openWindow(target.url);
  } catch {
    return focused ? client : null;
  }
}
