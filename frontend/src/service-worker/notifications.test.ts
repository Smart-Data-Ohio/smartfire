import { afterEach, describe, expect, it, vi } from "vitest";

afterEach(() => vi.unstubAllGlobals());

interface NotificationOptions {
  readonly data: { readonly badge: number | null; readonly path: string };
  readonly tag: string;
}

interface WorkerEvent {
  readonly data?: { json(): { title: string; options: NotificationOptions } };
  readonly notification?: {
    close(): void;
    readonly data: { readonly path?: string | number | null } | null;
  };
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
          message: { readonly kind?: string; readonly href?: string },
          transfer?: readonly MessagePort[],
        ) => {
          if (tab.mounted && message.kind === "smartfire:navigate-notification") {
            log.push(`route ${id} ${message.href}`);
            transfer?.[0]?.postMessage(true);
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

async function worker(tabs: readonly Tab[] = [{ url: `${origin}/app/r/12` }]) {
  const handlers = new Map<string, (event: WorkerEvent) => Promise<void> | void>();
  const { log, windows, clients } = browser(tabs);
  const showNotification = vi.fn(async () => undefined);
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
    registration: { showNotification },
    clients,
    addEventListener: (name: string, handler: (event: WorkerEvent) => Promise<void> | void) => {
      handlers.set(name, handler);
    },
  });
  vi.stubGlobal("caches", {});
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

    await dispatch("notificationclick", { notification: { close, data } });
    expect(close).toHaveBeenCalledOnce();
  }

  return { dispatch, click, log, windows, clients, showNotification, setAppBadge };
}

describe("shared worker notifications", () => {
  it("shows every delivered push even with a visible focused client and updates its badge", async () => {
    const f = await worker([
      { url: `${origin}/app/r/99`, visibilityState: "visible", focused: true },
    ]);

    const options = { data: { badge: 7, path: "/rooms/12" }, tag: "room-12" };

    await f.dispatch("push", { data: { json: () => ({ title: "New message", options }) } });

    expect(f.showNotification).toHaveBeenCalledExactlyOnceWith("New message", options);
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

    expect(f.showNotification).toHaveBeenCalledExactlyOnceWith("New message", options);
  });

  it.each([7, 0, null])("preserves the push payload and badge value %s", async (badge) => {
    const f = await worker();
    const options = { data: { badge, path: "/rooms/12" }, tag: "room-12" };

    await f.dispatch("push", { data: { json: () => ({ title: "New message", options }) } });

    expect(f.showNotification).toHaveBeenCalledExactlyOnceWith("New message", options);
    expect(f.setAppBadge).toHaveBeenCalledExactlyOnceWith(badge || 0);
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
