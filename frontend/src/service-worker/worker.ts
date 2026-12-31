/// <reference lib="webworker" />
import { callClientRecord } from "./call-clients.ts";
import {
  callActiveMessage,
  pageBuildMessage,
  PUSH_SUBSCRIPTION_CHANGED,
  REQUEST_PAGE_BUILD,
  UPDATE_AVAILABLE,
} from "./messages.ts";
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

/** The entry of this worker's build, as a page running it reports its own. */
const currentPage = new URL(self.smartfireBuild.page, self.location.origin).href;

const pageBuilds = new Map<string, string>();

/**
 * Windows that reported a call. The set is saved as it changes: the browser stops an idle worker,
 * and the one a click starts would otherwise know of no call until its pages report again.
 */
const activeCallClients = new Set<string>();

const callRecord = callClientRecord(caches, self.location.origin);

let recalledCalls: Promise<void> | null = null;

let savedCalls: Promise<void> = Promise.resolve();

/** Saves the set as it stands once earlier saves are done, so the last write is the latest. */
function saveCallClients(): Promise<void> {
  savedCalls = savedCalls.then(() => callRecord.write([...activeCallClients]));

  return savedCalls;
}

/**
 * Brings back, once, the calls an earlier run of this worker saved. Only windows still open
 * count: a closed or reloaded one took its call with it.
 */
function recallCallClients(): Promise<void> {
  recalledCalls ??= (async () => {
    const remembered = await callRecord.read();

    if (remembered.length === 0) {
      return;
    }

    const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });
    const open = new Set(windows.map((client) => client.id));
    const live = remembered.filter((id) => open.has(id));

    for (const id of live) {
      activeCallClients.add(id);
    }

    if (live.length < remembered.length) {
      await saveCallClients();
    }
  })().catch(() => undefined);

  return recalledCalls;
}

/**
 * Records a window's report that its call started or ended. What the last run saved is brought
 * back first: read afterwards, it would put back a call this report just ended.
 */
async function noteCall(id: string, active: boolean): Promise<void> {
  await recallCallClients();

  if (active) {
    activeCallClients.add(id);
  } else {
    activeCallClients.delete(id);
  }

  await saveCallClients();
}

/** Whether the window reported a call, to this run of the worker or to an earlier one. */
async function reportedCall(id: string): Promise<boolean> {
  await recallCallClients();

  return activeCallClients.has(id);
}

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

  let closed = false;

  for (const id of activeCallClients) {
    if (!ids.has(id)) {
      activeCallClients.delete(id);
      closed = true;
    }
  }

  if (closed) {
    // Not waited for: a closed window left in the saved list is dropped when it is next read.
    void saveCallClients();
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
  const source = event.source;

  if (source === null || !("id" in source) || source.type !== "window") {
    return;
  }

  const inCall = callActiveMessage(event);

  if (inCall !== null) {
    event.waitUntil(noteCall(source.id, inCall));

    return;
  }

  const page = pageBuildMessage(event, self.location.origin);

  if (page === null) {
    return;
  }

  // A window on another build is usually a tab left open across a deploy.
  if (page !== currentPage) {
    source.postMessage({
      kind: UPDATE_AVAILABLE,
      version: self.smartfireBuild.version,
      page: currentPage,
    });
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

/** `renotify` is in the Notifications API but missing from TypeScript's DOM types. */
type PushOptions = NotificationOptions & { readonly renotify?: boolean };

interface PushMessage {
  readonly title: string;
  readonly options: PushOptions;
}

/**
 * Whether `value` is text. Objects are ruled out before `String` sees them: a payload's own
 * `toString` (even a non-callable one, which makes `String` throw) never runs.
 */
const textOf = (value: PushPayload["title"]): string | null =>
  !(value instanceof Object) && String(value) === value ? value : null;

/** What `Notification#encoded_message` on the server sends; anything may be missing. */
interface PushPayload {
  readonly title?: unknown;
  readonly options?: NotificationOptions | null;
}

/** The decoded payload, or null when there's none or it isn't a JSON object. */
function pushPayload(data: PushMessageData | null): PushPayload | null {
  try {
    const value = data?.json();

    // An array is an object too, but never the server's `{title, options}`.
    return value instanceof Object && !Array.isArray(value) ? value : null;
  } catch {
    return null;
  }
}

/**
 * The server's `{title, options}`, or a plain notification when the payload is missing or
 * unreadable. A tag that isn't a non-empty string is left out: browsers turn null into the tag
 * `"null"`, and every untagged notification would replace the last. A tagged one alerts again when
 * it replaces an earlier one (`renotify`), which browsers refuse without a tag.
 */
function pushMessage(data: PushMessageData | null): PushMessage {
  const payload = pushPayload(data);
  const title = textOf(payload?.title) ?? "";

  const {
    tag,
    renotify: _renotify,
    ...options
  }: NotificationOptions & { readonly renotify?: unknown } = payload?.options instanceof Object &&
  !Array.isArray(payload.options)
    ? payload.options
    : {};

  const tagText = textOf(tag) ?? "";

  return {
    title: title === "" ? FALLBACK_TITLE : title,
    options: tagText === "" ? options : { ...options, tag: tagText, renotify: true },
  };
}

/**
 * Shows the push. When the browser refuses its options, the title alone still says what
 * arrived; only when that fails too does a plain notification stand in.
 */
async function showPush(title: string, options: PushOptions): Promise<void> {
  try {
    await self.registration.showNotification(title, options);
  } catch {
    try {
      await self.registration.showNotification(title, {});
    } catch {
      await self.registration.showNotification(FALLBACK_TITLE, {});
    }
  }
}

self.addEventListener("push", (event) => {
  event.waitUntil(
    (async () => {
      const { title, options } = pushMessage(event.data);

      await Promise.all([
        showPush(title, options),
        // The badge is a nicety; its failure must not fail the push event.
        updateBadgeCount(options).catch(() => undefined),
      ]);
    })(),
  );
});

/** The subscription the browser dropped: where it pointed, and the server key it was made for. */
interface DroppedSubscription {
  readonly endpoint: string | null;
  readonly key: ArrayBuffer | null;
}

/** Browsers differ on whether `pushsubscriptionchange` carries the subscriptions at all. */
function droppedSubscription(event: Event): DroppedSubscription {
  const old = "oldSubscription" in event ? event.oldSubscription : null;

  if (!(old instanceof Object)) {
    return { endpoint: null, key: null };
  }

  const options = "options" in old ? old.options : null;

  return {
    endpoint: "endpoint" in old ? textOf(old.endpoint) : null,
    key:
      options instanceof Object &&
      "applicationServerKey" in options &&
      options.applicationServerKey instanceof ArrayBuffer
        ? options.applicationServerKey
        : null,
  };
}

/**
 * The browser replaced or dropped the push subscription. When it left none, subscribing again
 * with the same server key keeps pushes arriving. The server still holds the old endpoint, and
 * only a signed-in page can save the new one, so every open page is told to.
 */
async function repairPushSubscription(event: Event): Promise<void> {
  const dropped = droppedSubscription(event);
  const replaced = "newSubscription" in event && event.newSubscription instanceof Object;

  if (!replaced && dropped.key !== null) {
    await self.registration.pushManager
      .subscribe({ userVisibleOnly: true, applicationServerKey: dropped.key })
      .catch(() => null);
  }

  const windows = await self.clients.matchAll({ type: "window", includeUncontrolled: true });

  for (const client of windows) {
    client.postMessage({ type: PUSH_SUBSCRIPTION_CHANGED, oldEndpoint: dropped.endpoint });
  }
}

self.addEventListener("pushsubscriptionchange", (event) => {
  event.waitUntil(repairPushSubscription(event));
});

async function updateBadgeCount(options: NotificationOptions) {
  const data = options.data;

  const badge =
    data instanceof Object &&
    !Array.isArray(data) &&
    Number.isSafeInteger(data.badge) &&
    data.badge >= 0
      ? Number(data.badge)
      : null;

  // A push without a count leaves the badge alone: clearing it would hide unread work.
  if (badge !== null) {
    await self.navigator.setAppBadge?.(badge)?.catch(() => undefined);
  }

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
  // Read now, so it is known by the time the open app has answered or stayed silent.
  void recallCallClients();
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

  const outcome = await routeInPlace(client, target.spaHref);

  if (outcome === "routed") {
    return client;
  }

  // Loading a page over a window that holds a call would end the call, so it opens in its own.
  if (outcome === "in-call" || (await reportedCall(client.id))) {
    try {
      return (await self.clients.openWindow(target.url)) ?? client;
    } catch {
      return client;
    }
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
