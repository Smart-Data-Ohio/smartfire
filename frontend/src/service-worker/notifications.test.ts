import { afterEach, describe, expect, it, vi } from "vitest";

afterEach(() => vi.unstubAllGlobals());

interface NotificationOptions {
  readonly data: { readonly badge: number | null; readonly path: string };
  readonly tag: string | null;
}

interface WorkerEvent {
  readonly data?: { json(): object } | null;
  readonly notification?: { close(): void; readonly data: unknown };
  readonly waitUntil?: (completion: Promise<unknown>) => void;
}

async function worker(
  client = { url: "https://smartfire.test/app/r/12", visibilityState: "hidden", focused: false },
) {
  const handlers = new Map<string, (event: WorkerEvent) => Promise<void> | void>();
  const navigate = vi.fn(async () => undefined);
  const focus = vi.fn(async () => null);

  const showNotification = vi.fn(async () => undefined);

  const setAppBadge = vi.fn(async (): Promise<void> => undefined);
  const postMessage = vi.fn();
  const secondPostMessage = vi.fn();

  const matchAll = vi.fn(async () => [
    { ...client, navigate, focus, postMessage },
    { ...client, navigate, focus, postMessage: secondPostMessage },
  ]);

  const openWindow = vi.fn(async () => null);

  vi.stubGlobal("self", {
    location: new URL("https://smartfire.test/service-worker.js"),
    smartfireBuild: {
      version: "a",
      page: "/app/assets/index-aaaaaaaa.js",
      offline: "/offline.html",
      precache: [],
    },
    navigator: { setAppBadge },
    registration: { showNotification },
    clients: {
      matchAll,
      openWindow,
    },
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

  return {
    dispatch,
    navigate,
    focus,
    openWindow,
    showNotification,
    setAppBadge,
    postMessage,
    secondPostMessage,
    matchAll,
  };
}

describe("shared worker notifications", () => {
  it("shows every delivered push even with a visible focused client and updates its badge", async () => {
    const f = await worker({
      url: "https://smartfire.test/app/r/99",
      visibilityState: "visible",
      focused: true,
    });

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
  ])("still shows a push for $url $visibilityState focused=$focused", async (client) => {
    const f = await worker(client);
    const options = { data: { badge: 3, path: "/rooms/12" }, tag: "room-12" };

    await f.dispatch("push", { data: { json: () => ({ title: "New message", options }) } });

    expect(f.showNotification).toHaveBeenCalledExactlyOnceWith("New message", {
      ...options,
      renotify: true,
    });
  });

  it("opens an old classic click URL unchanged, for the server to send on to the SPA", async () => {
    const f = await worker();
    const close = vi.fn();

    await f.dispatch("notificationclick", {
      notification: { close, data: { path: "/rooms/12/@34?classic=1&highlight=1#message" } },
    });

    expect(close).toHaveBeenCalledOnce();
    expect(f.navigate).toHaveBeenCalledExactlyOnceWith(
      "https://smartfire.test/rooms/12/@34?classic=1&highlight=1#message",
    );
    expect(f.focus).toHaveBeenCalledOnce();
    expect(f.openWindow).not.toHaveBeenCalled();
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
  const f = await worker();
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
  expect(f.postMessage).not.toHaveBeenCalled();
  finish?.();
  await pushed;
  expect(f.matchAll).toHaveBeenCalledWith({ type: "window", includeUncontrolled: true });
  expect(f.postMessage).toHaveBeenCalledExactlyOnceWith({ type: "badge-pushed" });
  expect(f.secondPostMessage).toHaveBeenCalledExactlyOnceWith({ type: "badge-pushed" });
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
  expect(f.postMessage).toHaveBeenCalledExactlyOnceWith({ type: "badge-pushed" });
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
    expect(f.postMessage).toHaveBeenCalledExactlyOnceWith({ type: "badge-pushed" });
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

    const close = vi.fn();

    await f.dispatch("notificationclick", {
      notification: { close, data: { path: hostile } },
    });
    expect(f.navigate).toHaveBeenCalledExactlyOnceWith("https://smartfire.test/");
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
    expect(f.postMessage).toHaveBeenCalledExactlyOnceWith({ type: "badge-pushed" });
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

    f.matchAll.mockRejectedValueOnce(new Error("clients unavailable"));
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

  it("opens the app's root for a notification without a path", async () => {
    const f = await worker();
    const close = vi.fn();

    await f.dispatch("notificationclick", { notification: { close, data: null } });

    expect(close).toHaveBeenCalledOnce();
    expect(f.navigate).toHaveBeenCalledExactlyOnceWith("https://smartfire.test/");
  });

  it.each([
    ["another origin", { path: "https://elsewhere.test/rooms/12" }],
    ["a protocol-relative URL", { path: "//elsewhere.test/rooms/12" }],
    ["a javascript: URL", { path: "javascript:alert(1)" }],
    ["a blob: URL on this origin", { path: "blob:https://smartfire.test/0b6f4c1e" }],
    ["a path that won't parse", { path: "http://[" }],
    ["data sent as an array", [{ path: "/rooms/12" }]],
  ])("opens the app's root for %s", async (_case, data) => {
    const f = await worker();

    await f.dispatch("notificationclick", { notification: { close: vi.fn(), data } });

    expect(f.navigate).toHaveBeenCalledExactlyOnceWith("https://smartfire.test/");
    expect(f.openWindow).not.toHaveBeenCalled();
  });
});
