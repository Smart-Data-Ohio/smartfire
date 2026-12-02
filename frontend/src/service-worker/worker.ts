/// <reference lib="webworker" />
import { pageBuildMessage, REQUEST_PAGE_BUILD } from "./messages.ts";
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

/** Shown when a push can't be read: WebKit revokes the subscription of a worker that shows none. */
const FALLBACK_TITLE = "Smartfire";

interface PushMessage {
  readonly title: string;
  readonly options: NotificationOptions;
}

/** What `Notification#encoded_message` on the server sends; anything may be missing. */
interface PushPayload {
  readonly title?: unknown;
  readonly options?: NotificationOptions | null;
}

/** The decoded payload, or null when there's none or it isn't a JSON object. */
function pushPayload(data: PushMessageData | null): PushPayload | null {
  try {
    const value = data?.json();

    return value instanceof Object ? value : null;
  } catch {
    return null;
  }
}

/**
 * The server's `{title, options}`, or a plain notification when the payload is missing or
 * unreadable. A null `tag` is left out: browsers turn it into the tag `"null"`, and every untagged
 * notification would replace the last.
 */
function pushMessage(data: PushMessageData | null): PushMessage {
  const payload = pushPayload(data);
  const title = payload !== null && String(payload.title) === payload.title ? payload.title : "";

  const { tag, ...options }: NotificationOptions =
    payload?.options instanceof Object ? payload.options : {};

  return {
    title: title === "" ? FALLBACK_TITLE : title,
    options: tag == null ? options : { ...options, tag },
  };
}

self.addEventListener("push", (event) => {
  event.waitUntil(
    (async () => {
      const { title, options } = pushMessage(event.data);

      await Promise.all([
        self.registration.showNotification(title, options),
        // The badge is a nicety; its failure must not fail the push event.
        updateBadgeCount(options).catch(() => undefined),
      ]);
    })(),
  );
});

async function updateBadgeCount(options: NotificationOptions) {
  const badge: number = Number.isSafeInteger(options.data?.badge) ? options.data.badge : 0;

  await self.navigator.setAppBadge?.(badge)?.catch(() => undefined);
  const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: true });

  for (const client of clients) {
    client.postMessage({ type: "badge-pushed" });
  }
}

self.addEventListener("notificationclick", (event) => {
  event.notification.close();
  const data = event.notification.data;

  const path: string =
    data instanceof Object && "path" in data && String(data.path) === data.path ? data.path : "/";

  event.waitUntil(openNotification(path));
});

/** Exported in the worker's IIFE for browser-context verification; there is no message hook for notification clicks. */
export async function openNotification(path: string): Promise<WindowClient | null> {
  // The server's aliases select the person's UI, including an explicit classic preference.
  const url = new URL(path, self.location.origin).href;
  const clients = await self.clients.matchAll({ type: "window", includeUncontrolled: true });

  const existing = clients.find((client) => {
    try {
      return new URL(client.url).origin === self.location.origin;
    } catch {
      return false;
    }
  });

  if (existing !== undefined) {
    try {
      await existing.navigate(url);
    } catch {
      // A closing-tab race still focuses the existing tab, just as the classic worker does.
    }

    return existing.focus();
  }

  return self.clients.openWindow(url);
}
