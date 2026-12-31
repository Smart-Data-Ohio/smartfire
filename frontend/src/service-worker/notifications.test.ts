import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

/** How long the worker waits for an open app to answer a click (`ROUTE_ACK_MS`). */
const ROUTE_ACK_MS = 3_000;

// Only the answer's wait is faked: a silent page costs these tests no real seconds.
beforeEach(() => {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

/** Lets a message already posted between ports arrive: Node delivers it on a later loop turn. */
async function delivered(): Promise<void> {
  for (let turn = 0; turn < 3; turn += 1) {
    await new Promise<void>((resolve) => {
      setImmediate(resolve);
    });
  }
}

interface NotificationOptions {
  readonly data: { readonly badge: number | null; readonly path: string };
  readonly tag: string | null;
}

interface WorkerEvent {
  /** A push's payload, or what a window (`source`) told the worker. */
  readonly data?: object | null;
  readonly source?: object | undefined;
  readonly oldSubscription?: object | null;
  readonly newSubscription?: object | null;
  readonly notification?: { close(): void; readonly data: unknown };
  readonly waitUntil?: (completion: Promise<unknown>) => void;
}

const origin = "https://smartfire.test";

interface Tab {
  readonly url: string;
  readonly visibilityState?: "visible" | "hidden";
  readonly focused?: boolean;
  /** Loaded under this worker; a browser refuses to navigate any other client. */
  readonly controlled?: boolean;
  /** The signed-in app is listening, so it answers a navigation message. */
  readonly mounted?: boolean;
  /** The app is in a call, which a page load in its window would end. */
  readonly inCall?: boolean;
  /** How long the app takes to answer (a minimized window waking up); at once by default. */
  readonly answersAfterMs?: number;
  /** "refused" rejects on a live window; "closed" also finds the tab already gone. */
  readonly focus?: "granted" | "refused" | "closed";
  readonly navigate?: "loads" | "rejects" | "unavailable";
}

/** The browser's windows, with the `WindowClient` lifetimes measured in Chromium. */
function browser(tabs: readonly Tab[]) {
  /** What the person sees happen, in order. */
  const log: string[] = [];
  const live = new Map<string, ReturnType<typeof open>>();
  let opened = 0;

  function open(tab: Tab) {
    opened += 1;

    const id = `client-${opened}`;

    const client = {
      id,
      type: "window",
      url: tab.url,
      controlled: tab.controlled ?? true,
      focused: tab.focused ?? false,
      visibilityState: tab.visibilityState ?? "hidden",
      focus: vi.fn(async () => {
        if (tab.focus === "closed") live.delete(id);

        if (!live.has(id)) throw new TypeError("The client was not found");

        if (tab.focus === "refused") {
          throw new DOMException("Not allowed to focus a window.", "InvalidAccessError");
        }

        log.push(`focus ${id}`);

        return client;
      }),
      navigate: vi.fn(async (url: string) => {
        if (!live.has(id)) throw new TypeError("The client was not found");

        if (!client.controlled) {
          throw new TypeError("This service worker is not the client's active service worker.");
        }

        if (tab.navigate === "rejects") throw new TypeError(`Cannot navigate to URL: ${url}`);

        if (tab.navigate === "unavailable") return null;

        // The new document is a new client; the old one's id no longer resolves.
        live.delete(id);
        log.push(`navigate ${id} ${url}`);

        return open({ ...tab, url });
      }),
      postMessage: vi.fn(
        (
          message: { readonly kind?: string; readonly href?: string | null },
          transfer?: readonly MessagePort[],
        ) => {
          if (!tab.mounted || message.kind !== "smartfire:navigate-notification") return;

          const answer = () => {
            // A page outside the app: the app only says whether a call keeps it from loading one.
            if (message.href === null) {
              transfer?.[0]?.postMessage(tab.inCall ? "in-call" : "unhandled");

              return;
            }

            log.push(`route ${id} ${message.href}`);
            transfer?.[0]?.postMessage(true);
          };

          if (tab.answersAfterMs === undefined) {
            answer();
          } else {
            setTimeout(answer, tab.answersAfterMs);
          }
        },
      ),
    };

    live.set(id, client);

    return client;
  }

  const windows = tabs.map(open);

  const clients = {
    matchAll: vi.fn(async ({ includeUncontrolled = false }: ClientQueryOptions) =>
      [...live.values()].filter((client) => includeUncontrolled || client.controlled),
    ),
    get: vi.fn(async (id: string) => live.get(id)),
    openWindow: vi.fn(async (url: string) => {
      log.push(`open ${url}`);

      return open({ url, focused: true, visibilityState: "visible" });
    }),
  };

  return { log, windows, clients };
}

/** Cache Storage as the browser keeps it: on disk, through every restart of the worker. */
function cacheStorage() {
  const buckets = new Map<string, Map<string, string>>();

  const held = (name: string, url: string): Response | undefined => {
    const body = buckets.get(name)?.get(url);

    return body === undefined ? undefined : new Response(body);
  };

  return {
    buckets,
    keys: async () => [...buckets.keys()],
    delete: async (name: string) => buckets.delete(name),
    match: async (url: string, options: { readonly cacheName: string }) =>
      held(options.cacheName, url),
    open: async (name: string) => {
      const bucket = buckets.get(name) ?? new Map<string, string>();

      buckets.set(name, bucket);

      return {
        keys: async () => [],
        match: async (url: string) => held(name, url),
        put: async (url: string, response: Response) => {
          bucket.set(url, await response.text());
        },
      };
    },
  };
}

/** What outlives one run of the worker: the browser's windows and its Cache Storage. */
interface Surroundings {
  readonly browser: ReturnType<typeof browser>;
  readonly caches: object;
}

/**
 * Starts the worker. A second start with the same `surroundings` is the browser restarting it:
 * the new run has the windows and the storage of the last, and none of its memory.
 */
async function worker(
  tabs: readonly Tab[] = [{ url: `${origin}/app/r/12` }],
  surroundings: Surroundings = { browser: browser(tabs), caches: {} },
) {
  const handlers = new Map<string, (event: WorkerEvent) => Promise<void> | void>();
  const { log, windows, clients } = surroundings.browser;
  const showNotification = vi.fn(async () => undefined);
  const subscribe = vi.fn(async (_options: PushSubscriptionOptionsInit) => ({}));

  const setAppBadge = vi.fn(async (): Promise<void> => undefined);

  vi.stubGlobal("self", {
    location: new URL(`${origin}/service-worker.js`),
    smartfireBuild: {
      version: "a",
      page: "/app/assets/index-aaaaaaaa.js",
      offline: "/offline.html",
      precache: [],
    },
    navigator: { setAppBadge },
    registration: { showNotification, pushManager: { subscribe } },
    clients,
    addEventListener: (name: string, handler: (event: WorkerEvent) => Promise<void> | void) => {
      handlers.set(name, handler);
    },
  });
  vi.stubGlobal("caches", surroundings.caches);
  vi.resetModules();
  await import("./worker.ts");

  async function dispatch(name: string, event: WorkerEvent) {
    const completions: Promise<unknown>[] = [];
    const handler = handlers.get(name);

    if (handler === undefined) throw new Error(`Missing ${name} worker handler`);

    const handled = handler({
      ...event,
      waitUntil: (work: Promise<unknown>) => completions.push(work),
    });

    expect(completions, "waitUntil must extend the event before the handler returns").toHaveLength(
      1,
    );
    await handled;
    await Promise.all(completions);
  }

  async function click(data: NonNullable<WorkerEvent["notification"]>["data"]) {
    const close = vi.fn();
    const clicked = dispatch("notificationclick", { notification: { close, data } });

    // An answering app's reply lands first; then a silent one's wait runs out.
    await delivered();
    await vi.advanceTimersByTimeAsync(ROUTE_ACK_MS);
    await clicked;
    expect(close).toHaveBeenCalledOnce();
  }

  /** Delivers `signal` to the worker and waits for whatever it extended the event with. */
  async function signal(name: string, event: WorkerEvent) {
    const completions: Promise<unknown>[] = [];
    const handler = handlers.get(name);

    if (handler === undefined) throw new Error(`Missing ${name} worker handler`);

    await handler({ ...event, waitUntil: (work: Promise<unknown>) => completions.push(work) });
    // The cache upkeep a page's report starts has no cache here; what the worker says is asserted.
    await Promise.allSettled(completions);
  }

  return {
    dispatch,
    click,
    signal,
    log,
    windows,
    clients,
    showNotification,
    setAppBadge,
    subscribe,
  };
}

describe("shared worker notifications", () => {
  it("shows every delivered push even with a visible focused client and updates its badge", async () => {
    const f = await worker([
      { url: `${origin}/app/r/99`, visibilityState: "visible", focused: true },
    ]);

    const options = { data: { badge: 7, path: "/rooms/12" }, tag: "room-12" };

    await f.dispatch("push", { data: { json: () => ({ title: "New message", options }) } });

    expect(f.showNotification).toHaveBeenCalledExactlyOnceWith("New message", {
      ...options,
      renotify: true,
    });
    expect(f.setAppBadge).toHaveBeenCalledExactlyOnceWith(7);
  });

  it.each([
    { url: "https://smartfire.test/app/", visibilityState: "visible", focused: false },
    { url: "https://smartfire.test/app/", visibilityState: "hidden", focused: true },
    { url: "https://other.test/app/", visibilityState: "visible", focused: true },
  ] as const)("still shows a push for $url $visibilityState focused=$focused", async (client) => {
    const f = await worker([client]);
    const options = { data: { badge: 3, path: "/rooms/12" }, tag: "room-12" };

    await f.dispatch("push", { data: { json: () => ({ title: "New message", options }) } });

    expect(f.showNotification).toHaveBeenCalledExactlyOnceWith("New message", {
      ...options,
      renotify: true,
    });
  });

  it.each([7, 0, null])("preserves the push payload and badge value %s", async (badge) => {
    const f = await worker();
    const options = { data: { badge, path: "/rooms/12" }, tag: "room-12" };

    await f.dispatch("push", { data: { json: () => ({ title: "New message", options }) } });

    expect(f.showNotification).toHaveBeenCalledExactlyOnceWith("New message", {
      ...options,
      renotify: true,
    });

    if (badge === null) {
      expect(f.setAppBadge).not.toHaveBeenCalled();
    } else {
      expect(f.setAppBadge).toHaveBeenCalledExactlyOnceWith(badge);
    }
  });
});

it("tells every window to restore its count only after the pushed badge settles", async () => {
  const f = await worker([{ url: `${origin}/app/` }, { url: `${origin}/app/`, controlled: false }]);
  let finish: (() => void) | undefined;
  f.setAppBadge.mockImplementationOnce(
    () =>
      new Promise<void>((resolve) => {
        finish = resolve;
      }),
  );

  const pushed = f.dispatch("push", {
    data: {
      json: () => ({
        title: "Late push",
        options: { data: { badge: 4, path: "/rooms/12" }, tag: "room-12" },
      }),
    },
  });

  await Promise.resolve();

  for (const window of f.windows) expect(window.postMessage).not.toHaveBeenCalled();

  finish?.();
  await pushed;

  for (const window of f.windows) {
    expect(window.postMessage).toHaveBeenCalledExactlyOnceWith({ type: "badge-pushed" });
  }
});

it("still asks windows to restore the badge when badging is rejected", async () => {
  const f = await worker();
  f.setAppBadge.mockRejectedValueOnce(new DOMException("Denied", "NotAllowedError"));
  await f.dispatch("push", {
    data: {
      json: () => ({
        title: "Late push",
        options: { data: { badge: 4, path: "/rooms/12" }, tag: "room-12" },
      }),
    },
  });
  expect(f.windows[0]?.postMessage).toHaveBeenCalledExactlyOnceWith({ type: "badge-pushed" });
});

describe("notification clicks", () => {
  it.each([
    [{ path: "/rooms/12" }, "/app/r/12"],
    [{ path: "/rooms/12?message_id=34&thread=56" }, "/app/r/12/t/56?m=34"],
    [{ path: "/rooms/12/@34?highlight=1" }, "/app/r/12/m/34?highlight=1"],
    [{ path: "/rooms/12/@34?classic=1&highlight=1#message" }, "/app/r/12/m/34?highlight=1#message"],
    [{ path: "/users/me/push_subscriptions" }, "/app/settings/devices"],
    [{ path: "/app/activity?tab=mentions" }, "/app/activity?tab=mentions"],
    [{ path: "/no/such/screen?a=1#b" }, "/no/such/screen?a=1#b"],
    [{ path: "" }, "/app/"],
    [{ path: 12 }, "/app/"],
    [{ path: null }, "/app/"],
    [{ path: "https://elsewhere.test/app/r/12" }, "/app/"],
    [{ path: "//elsewhere.test/rooms/12" }, "/app/"],
    [{ path: "https://" }, "/app/"],
    [{}, "/app/"],
    [null, "/app/"],
  ])("opens %j at %s", async (data, href) => {
    const f = await worker([]);

    await f.click(data);

    expect(f.log).toEqual([`open ${origin}${href}`]);
  });

  it("focuses the open app first, then routes it in place", async () => {
    const f = await worker([{ url: `${origin}/app/r/99`, mounted: true }]);

    await f.click({ path: "/rooms/12?message_id=34&thread=56" });

    expect(f.log).toEqual(["focus client-1", "route client-1 /app/r/12/t/56?m=34"]);
  });

  it.each([
    ["an app page that doesn't answer", `${origin}/app/r/99`],
    ["the offline page", `${origin}/offline.html`],
    ["a signed-out page", `${origin}/session/new`],
  ])("focuses then loads the destination in %s", async (_page, url) => {
    const f = await worker([{ url }]);

    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual(["focus client-1", `navigate client-1 ${origin}/app/r/12`]);
    expect(f.windows[0]?.focus, "the navigated-away client is gone").toHaveBeenCalledOnce();
  });

  it("loads an unmapped page without asking the app to route to it", async () => {
    const f = await worker([{ url: `${origin}/app/r/99`, mounted: true }]);

    await f.click({ path: "/no/such/screen" });

    expect(f.log).toEqual(["focus client-1", `navigate client-1 ${origin}/no/such/screen`]);
  });

  it("reloads a silent page even when client.url already matches the destination", async () => {
    const f = await worker([{ url: `${origin}/app/r/12` }]);

    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual(["focus client-1", `navigate client-1 ${origin}/app/r/12`]);
  });

  it("opens a window when this worker controls none of the open ones", async () => {
    const f = await worker([{ url: `${origin}/app/r/99`, controlled: false, focused: true }]);

    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual([`open ${origin}/app/r/12`]);
  });

  it("opens a window when the tab closed before it could be focused", async () => {
    const f = await worker([{ url: `${origin}/app/r/99`, focus: "closed" }]);

    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual([`open ${origin}/app/r/12`]);
  });

  it.each(["rejects", "unavailable"] as const)(
    "opens a window when navigation %s",
    async (navigate) => {
      const f = await worker([{ url: `${origin}/offline.html`, navigate }]);

      await f.click({ path: "/rooms/12" });

      expect(f.log).toEqual(["focus client-1", `open ${origin}/app/r/12`]);
    },
  );

  it("keeps the focused window when the browser also refuses to open one", async () => {
    const f = await worker([{ url: `${origin}/offline.html`, navigate: "rejects" }]);

    f.clients.openWindow.mockRejectedValueOnce(
      new DOMException("Not allowed to open a window.", "InvalidAccessError"),
    );
    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual(["focus client-1"]);
  });

  it.each<[string, Tab, Tab]>([
    [
      "an app window over a focused offline page",
      { url: `${origin}/offline.html`, focused: true, visibilityState: "visible" },
      { url: `${origin}/app/` },
    ],
    [
      "a focused window over a visible one",
      { url: `${origin}/app/`, visibilityState: "visible" },
      { url: `${origin}/app/`, visibilityState: "visible", focused: true },
    ],
    [
      "a visible window over a hidden one",
      { url: `${origin}/app/` },
      { url: `${origin}/app/`, visibilityState: "visible" },
    ],
    [
      "a controlled window over a focused uncontrolled one",
      { url: `${origin}/app/`, controlled: false, focused: true, visibilityState: "visible" },
      { url: `${origin}/app/` },
    ],
  ])("prefers %s", async (_preference, other, preferred) => {
    const f = await worker([other, { ...preferred, mounted: true }]);

    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual(["focus client-2", "route client-2 /app/r/12"]);
  });

  it("keeps the browser's most-recent-first order between equal windows", async () => {
    const f = await worker([
      { url: `${origin}/app/r/1`, mounted: true },
      { url: `${origin}/app/r/2`, mounted: true },
    ]);

    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual(["focus client-1", "route client-1 /app/r/12"]);
  });

  it("still routes a live window the browser refuses to focus", async () => {
    const f = await worker([{ url: `${origin}/app/r/99`, mounted: true, focus: "refused" }]);

    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual(["route client-1 /app/r/12"]);
  });

  it("still loads the destination in a live window the browser refuses to focus", async () => {
    const f = await worker([{ url: `${origin}/offline.html`, focus: "refused" }]);

    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual([`navigate client-1 ${origin}/app/r/12`]);
    expect(f.windows[0]?.focus).toHaveBeenCalledOnce();
  });
});

describe("notification clicks during a call", () => {
  it("routes in place when the app answers only after its window wakes", async () => {
    const f = await worker([{ url: `${origin}/app/r/99`, mounted: true, answersAfterMs: 2_500 }]);

    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual(["focus client-1", "route client-1 /app/r/12"]);
    expect(f.windows[0]?.navigate).not.toHaveBeenCalled();
  });

  it("still routes in place, keeping the call, when the destination is in the app", async () => {
    const f = await worker([{ url: `${origin}/app/r/99`, mounted: true, inCall: true }]);

    await f.signal("message", {
      data: { kind: "smartfire:call-active", active: true },
      source: f.windows[0],
    });
    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual(["focus client-1", "route client-1 /app/r/12"]);
    expect(f.clients.openWindow).not.toHaveBeenCalled();
    expect(f.windows[0]?.navigate).not.toHaveBeenCalled();
  });

  it.each([
    ["two-factor setup", "/app/two_factor/setup"],
    ["the About page", "/app/about"],
    ["the sign-in page", "/app/session/new"],
    ["the OAuth error page", "/app/oauth/error?reason=denied"],
  ])(
    "opens %s in its own window: it is in the app, but not in the shell the call runs in",
    async (_page, path) => {
      const f = await worker([{ url: `${origin}/app/r/99`, mounted: true, inCall: true }]);

      await f.click({ path });

      expect(f.log).toEqual(["focus client-1", `open ${origin}${path}`]);
      expect(f.windows[0]?.navigate).not.toHaveBeenCalled();
    },
  );

  it("loads a page outside the shell in the app's window when no call is up", async () => {
    const f = await worker([{ url: `${origin}/app/r/99`, mounted: true }]);

    await f.click({ path: "/app/two_factor/setup" });

    expect(f.log).toEqual(["focus client-1", `navigate client-1 ${origin}/app/two_factor/setup`]);
  });

  it.each([
    ["the About page", "/app/about"],
    ["two-factor setup", "/app/two_factor/setup"],
    ["the sign-in page", "/app/session/new"],
  ])("prefers the signed-in app over a focused window on %s", async (_page, path) => {
    const f = await worker([
      { url: `${origin}${path}`, focused: true, visibilityState: "visible" },
      { url: `${origin}/app/r/99`, mounted: true, inCall: true },
    ]);

    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual(["focus client-2", "route client-2 /app/r/12"]);
    expect(f.windows[0]?.navigate).not.toHaveBeenCalled();
  });

  it("opens a page outside the app in its own window instead of loading it over the call", async () => {
    const f = await worker([{ url: `${origin}/app/r/99`, mounted: true, inCall: true }]);

    await f.click({ path: "/no/such/screen" });

    expect(f.log).toEqual(["focus client-1", `open ${origin}/no/such/screen`]);
    expect(f.windows[0]?.navigate).not.toHaveBeenCalled();
  });

  it("keeps the call's window when the browser refuses to open another", async () => {
    const f = await worker([{ url: `${origin}/app/r/99`, mounted: true, inCall: true }]);

    f.clients.openWindow.mockRejectedValueOnce(
      new DOMException("Not allowed to open a window.", "InvalidAccessError"),
    );
    await f.click({ path: "/no/such/screen" });

    expect(f.log).toEqual(["focus client-1"]);
    expect(f.windows[0]?.navigate).not.toHaveBeenCalled();
  });

  it("never loads a page over a window that reported a call, even when it doesn't answer", async () => {
    const f = await worker([{ url: `${origin}/app/r/99` }]);

    await f.signal("message", {
      data: { kind: "smartfire:call-active", active: true },
      source: f.windows[0],
    });
    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual(["focus client-1", `open ${origin}/app/r/12`]);
    expect(f.windows[0]?.navigate).not.toHaveBeenCalled();
  });

  it("loads the destination again once the window reports its call ended", async () => {
    const f = await worker([{ url: `${origin}/app/r/99` }]);
    const [source] = f.windows;

    await f.signal("message", { data: { kind: "smartfire:call-active", active: true }, source });
    await f.signal("message", { data: { kind: "smartfire:call-active", active: false }, source });
    await f.click({ path: "/rooms/12" });

    expect(f.log).toEqual(["focus client-1", `navigate client-1 ${origin}/app/r/12`]);
  });

  describe("after the browser restarted the worker", () => {
    const inCall = { kind: "smartfire:call-active", active: true };

    /** The windows and storage a worker and the runs after it share. */
    const surroundings = (tabs: readonly Tab[]) => ({
      browser: browser(tabs),
      caches: cacheStorage(),
    });

    it("still never loads a page over a window that reported a call to the last run", async () => {
      const around = surroundings([{ url: `${origin}/app/r/99` }]);
      const first = await worker([], around);

      await first.signal("message", { data: inCall, source: around.browser.windows[0] });

      const second = await worker([], around);

      await second.click({ path: "/rooms/12" });

      expect(around.browser.log).toEqual(["focus client-1", `open ${origin}/app/r/12`]);
      expect(around.browser.windows[0]?.navigate).not.toHaveBeenCalled();
    });

    it("keeps the list outside the build caches, which pruning would delete it with", async () => {
      const around = surroundings([{ url: `${origin}/app/r/99` }]);
      const f = await worker([], around);

      await f.signal("message", { data: inCall, source: around.browser.windows[0] });

      expect([...around.caches.buckets.keys()]).toEqual(["smartfire-call-state"]);
      expect([...(around.caches.buckets.get("smartfire-call-state")?.values() ?? [])]).toEqual([
        '["client-1"]',
      ]);
    });

    it("loads pages again in a window whose call ended, as a later run heard", async () => {
      const around = surroundings([{ url: `${origin}/app/r/99` }]);
      const [source] = around.browser.windows;
      const first = await worker([], around);

      await first.signal("message", { data: inCall, source });

      const second = await worker([], around);

      await second.signal("message", { data: { ...inCall, active: false }, source });

      expect(around.caches.buckets.size).toBe(0);

      const third = await worker([], around);

      await third.click({ path: "/rooms/12" });

      expect(around.browser.log).toEqual([
        "focus client-1",
        `navigate client-1 ${origin}/app/r/12`,
      ]);
    });

    it("keeps each window's call apart: one ending leaves the other's alone", async () => {
      const around = surroundings([
        { url: `${origin}/app/r/1`, focused: true, visibilityState: "visible" },
        { url: `${origin}/app/r/2` },
      ]);

      const [front, back] = around.browser.windows;
      const first = await worker([], around);

      await first.signal("message", { data: inCall, source: front });
      await first.signal("message", { data: inCall, source: back });

      const second = await worker([], around);

      await second.signal("message", { data: { ...inCall, active: false }, source: back });

      const third = await worker([], around);

      await third.click({ path: "/rooms/12" });

      expect(around.browser.log).toEqual(["focus client-1", `open ${origin}/app/r/12`]);
    });

    it("forgets a call whose window has since loaded another page", async () => {
      const around = surroundings([{ url: `${origin}/app/r/99` }]);
      const first = await worker([], around);

      await first.signal("message", { data: inCall, source: around.browser.windows[0] });
      // The page reloads: its call is over, and the browser knows the new document by a new id.
      await around.browser.windows[0]?.navigate(`${origin}/app/r/99`);
      around.browser.log.length = 0;

      const second = await worker([], around);

      await second.click({ path: "/rooms/12" });

      expect(around.browser.log).toEqual([
        "focus client-2",
        `navigate client-2 ${origin}/app/r/12`,
      ]);
      expect(around.caches.buckets.size).toBe(0);
    });

    it("reads a list it can't make sense of as no calls", async () => {
      const around = surroundings([{ url: `${origin}/app/r/99` }]);
      const bucket = await around.caches.open("smartfire-call-state");

      await bucket.put(`${origin}/app/call-state.json`, new Response('{"client-1":true}'));

      const f = await worker([], around);

      await f.click({ path: "/rooms/12" });

      expect(around.browser.log).toEqual([
        "focus client-1",
        `navigate client-1 ${origin}/app/r/12`,
      ]);
    });
  });

  it("loads a signed-out app page at once, without waiting for an answer it can't give", async () => {
    const f = await worker([{ url: `${origin}/app/session/new` }]);
    const close = vi.fn();

    await f.dispatch("notificationclick", { notification: { close, data: { path: "/rooms/12" } } });

    expect(f.log).toEqual(["focus client-1", `navigate client-1 ${origin}/app/r/12`]);
  });
});

describe("pushes WebKit and Android must always show", () => {
  it.each([
    ["no payload", null],
    ["a payload that isn't JSON", { json: () => JSON.parse("not json") }],
    ["a payload without a title or options", { json: () => ({}) }],
    ["a JSON array", { json: () => [] }],
  ])("shows a plain notification for %s", async (_case, data) => {
    const f = await worker();

    await f.dispatch("push", { data });

    expect(f.showNotification).toHaveBeenCalledExactlyOnceWith("Smartfire", {});
    // Without a count the badge stays as it was rather than claiming nothing is unread.
    expect(f.setAppBadge).not.toHaveBeenCalled();
    expect(f.windows[0]?.postMessage).toHaveBeenCalledExactlyOnceWith({ type: "badge-pushed" });
  });

  it.each([
    ["an empty tag", ""],
    ["a tag that isn't a string", 12],
    ["no tag", undefined],
  ])("shows %s untagged and without renotify", async (_case, tag) => {
    const f = await worker();
    const data = { badge: 2, path: "/rooms/12" };

    await f.dispatch("push", {
      data: { json: () => ({ title: "New message", options: { data, tag, renotify: true } }) },
    });

    expect(f.showNotification).toHaveBeenCalledExactlyOnceWith("New message", { data });
  });

  it("reads options sent as an array as none", async () => {
    const f = await worker();

    await f.dispatch("push", {
      data: { json: () => ({ title: "New message", options: [{ tag: "room-12" }] }) },
    });

    expect(f.showNotification).toHaveBeenCalledExactlyOnceWith("New message", {});
    expect(f.setAppBadge).not.toHaveBeenCalled();
  });

  it("falls back to a plain notification when the browser refuses the push's options", async () => {
    const f = await worker();

    f.showNotification.mockRejectedValueOnce(new TypeError("Invalid notification options"));
    await f.dispatch("push", {
      data: {
        json: () => ({
          title: "New message",
          options: { data: { badge: 1, path: "/rooms/12" }, tag: "room-12" },
        }),
      },
    });

    // The title alone still says what arrived.
    expect(f.showNotification).toHaveBeenCalledTimes(2);
    expect(f.showNotification).toHaveBeenLastCalledWith("New message", {});
    expect(f.setAppBadge).toHaveBeenCalledExactlyOnceWith(1);
  });

  it("falls back to the plain title only when the push's title is refused too", async () => {
    const f = await worker();

    f.showNotification
      .mockRejectedValueOnce(new TypeError("Invalid notification options"))
      .mockRejectedValueOnce(new TypeError("Invalid title"));
    await f.dispatch("push", {
      data: { json: () => ({ title: "New message", options: { tag: "room-12" } }) },
    });

    expect(f.showNotification).toHaveBeenCalledTimes(3);
    expect(f.showNotification).toHaveBeenLastCalledWith("Smartfire", {});
  });

  it("reads fields whose toString throws as missing instead of failing the push", async () => {
    const f = await worker();
    const hostile = { toString: 1 };

    await f.dispatch("push", {
      data: {
        json: () => ({
          title: hostile,
          options: { tag: hostile, data: { badge: 1, path: hostile } },
        }),
      },
    });

    expect(f.showNotification).toHaveBeenCalledExactlyOnceWith("Smartfire", {
      data: { badge: 1, path: hostile },
    });

    await f.click({ path: hostile });
    expect(f.log).toEqual(["focus client-1", `navigate client-1 ${origin}/app/`]);
  });

  it.each([
    ["a negative count", -1],
    ["a fraction", 1.5],
    ["a string", "3"],
  ])("leaves the badge alone for %s", async (_case, badge) => {
    const f = await worker();

    await f.dispatch("push", {
      data: { json: () => ({ title: "New message", options: { data: { badge } } }) },
    });

    expect(f.setAppBadge).not.toHaveBeenCalled();
    expect(f.windows[0]?.postMessage).toHaveBeenCalledExactlyOnceWith({ type: "badge-pushed" });
  });

  it("leaves out a null tag so untagged notifications don't replace each other", async () => {
    const f = await worker();
    const options: NotificationOptions = { data: { badge: 2, path: "/rooms/12" }, tag: null };

    await f.dispatch("push", { data: { json: () => ({ title: "New message", options }) } });

    expect(f.showNotification).toHaveBeenCalledExactlyOnceWith("New message", {
      data: { badge: 2, path: "/rooms/12" },
    });
  });

  it("shows the notification even when updating the badge fails", async () => {
    const f = await worker();

    f.clients.matchAll.mockRejectedValueOnce(new Error("clients unavailable"));
    await f.dispatch("push", {
      data: {
        json: () => ({
          title: "New message",
          options: { data: { badge: 1, path: "/rooms/12" }, tag: "room-12" },
        }),
      },
    });

    expect(f.showNotification).toHaveBeenCalledOnce();
  });

  it("opens the app's home for a notification without a path", async () => {
    const f = await worker();

    await f.click(null);

    expect(f.log).toEqual(["focus client-1", `navigate client-1 ${origin}/app/`]);
  });

  it.each([
    ["another origin", { path: "https://elsewhere.test/rooms/12" }],
    ["a protocol-relative URL", { path: "//elsewhere.test/rooms/12" }],
    ["a javascript: URL", { path: "javascript:alert(1)" }],
    ["a blob: URL on this origin", { path: "blob:https://smartfire.test/0b6f4c1e" }],
    ["a path that won't parse", { path: "http://[" }],
    ["data sent as an array", [{ path: "/rooms/12" }]],
  ])("opens the app's home for %s", async (_case, data) => {
    const f = await worker();

    await f.click(data);

    expect(f.log).toEqual(["focus client-1", `navigate client-1 ${origin}/app/`]);
    expect(f.clients.openWindow).not.toHaveBeenCalled();
  });
});

describe("a window running an older build", () => {
  const update = (page: string) => ({ kind: "smartfire:update-available", version: "a", page });

  it("is told a newer one is live when it reports its own", async () => {
    const f = await worker([{ url: `${origin}/app/r/99` }]);
    const [source] = f.windows;

    await f.signal("message", {
      data: { kind: "smartfire:page-build", page: `${origin}/app/assets/index-00000000.js` },
      source,
    });

    expect(source?.postMessage).toHaveBeenCalledWith(
      update(`${origin}/app/assets/index-aaaaaaaa.js`),
    );
  });

  it("hears nothing while it runs the worker's build", async () => {
    const f = await worker([{ url: `${origin}/app/r/99` }]);
    const [source] = f.windows;

    await f.signal("message", {
      data: { kind: "smartfire:page-build", page: `${origin}/app/assets/index-aaaaaaaa.js` },
      source,
    });

    expect(source?.postMessage).not.toHaveBeenCalledWith(
      expect.objectContaining({ kind: "smartfire:update-available" }),
    );
  });
});

describe("a push subscription the browser changed", () => {
  const key = new Uint8Array([4, 1, 2, 3]).buffer;
  const dropped = { endpoint: "https://push.test/old", options: { applicationServerKey: key } };

  const changed = (oldEndpoint: string | null) => ({
    type: "push-subscription-changed",
    oldEndpoint,
  });

  it("subscribes again with the same key when the browser left none, and tells open windows", async () => {
    const f = await worker([{ url: `${origin}/app/r/99` }, { url: `${origin}/app/r/12` }]);

    await f.signal("pushsubscriptionchange", { oldSubscription: dropped, newSubscription: null });

    expect(f.subscribe).toHaveBeenCalledExactlyOnceWith({
      userVisibleOnly: true,
      applicationServerKey: key,
    });

    for (const window of f.windows) {
      expect(window.postMessage).toHaveBeenCalledWith(changed("https://push.test/old"));
    }
  });

  it("keeps the replacement the browser made", async () => {
    const f = await worker([{ url: `${origin}/app/r/99` }]);

    await f.signal("pushsubscriptionchange", {
      oldSubscription: dropped,
      newSubscription: { endpoint: "https://push.test/new" },
    });

    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.windows[0]?.postMessage).toHaveBeenCalledWith(changed("https://push.test/old"));
  });

  it("still tells windows when it can't subscribe again", async () => {
    const f = await worker([{ url: `${origin}/app/r/99` }]);

    f.subscribe.mockRejectedValueOnce(new DOMException("Not allowed", "NotAllowedError"));
    await f.signal("pushsubscriptionchange", { oldSubscription: dropped, newSubscription: null });

    expect(f.windows[0]?.postMessage).toHaveBeenCalledWith(changed("https://push.test/old"));
  });

  it("leaves subscribing to the page when the browser names no earlier subscription", async () => {
    const f = await worker([{ url: `${origin}/app/r/99` }]);

    await f.signal("pushsubscriptionchange", {});

    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.windows[0]?.postMessage).toHaveBeenCalledWith(changed(null));
  });
});
