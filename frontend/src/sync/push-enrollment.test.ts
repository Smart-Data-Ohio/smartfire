import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { addressBar } from "../api/client.ts";
import { meFixture } from "../api/testing.ts";
import type { CreatePushSubscription } from "../gen/CreatePushSubscription.ts";
import type { PushSubscriptionList } from "../gen/PushSubscriptionList.ts";
import { mutations } from "../store/store.ts";
import {
  applicationServerKey,
  enablePushNotifications,
  inspectPush,
  keepPushSubscriptionFresh,
  onSyncReconnect,
  PUSH_ENROLLMENT_LOCK,
  PUSH_REFRESH_INTERVAL_MS,
  type PushBrowser,
  type PushEnrollmentApi,
  type PushEnrollmentOutcome,
  type PushRegistration,
  releasePushAfterSignOut,
  type SignOutAnswer,
  signOutWithPushCleanup,
  tryRefreshPushSubscription,
  unsubscribePushEndpoint,
  WORKER_ACTIVATION_TIMEOUT_MS,
  withPushLock,
} from "./push-enrollment.ts";
import { ActionError } from "./run.ts";

/** A browser push subscription as the enrollment code reads it. */
type Subscription = Awaited<ReturnType<PushRegistration["pushManager"]["subscribe"]>>;

const PUBLIC_KEY =
  "BGsX0fLhLEJH-Lzm5WOkQPJ3A32BLeszoPShOUXYmMKWT-NC4v4af5uO5-tKfA-eFivOM1drMV7Oy7ZAaDe_UfU=";

const ENDPOINT = "https://fcm.googleapis.com/fcm/send/test-browser";

const LIST: PushSubscriptionList = {
  pushSubscriptions: [
    { id: 1, endpoint: ENDPOINT, browser: "Chrome", version: "144", platform: "Linux" },
  ],
};

class Worker extends EventTarget {
  readonly scriptURL = "https://smartfire.test/service-worker.js";
  state: ServiceWorkerState = "activated";
}

function fixture(permission: NotificationPermission = "default") {
  const events: string[] = [];
  const unsubscribe = vi.fn(async () => true);

  const subscription: Subscription = {
    endpoint: ENDPOINT,
    toJSON: () => ({ endpoint: ENDPOINT, keys: { p256dh: "p256", auth: "auth" } }),
    unsubscribe,
  };

  const subscribe = vi.fn(async (_options: PushSubscriptionOptionsInit) => {
    events.push("subscribe");

    return subscription;
  });

  const getSubscription = vi.fn(async (): Promise<typeof subscription | null> => null);
  const worker = new Worker();

  const registration: PushRegistration = {
    scope: "https://smartfire.test/",
    active: worker,
    installing: null,
    waiting: null,
    pushManager: { subscribe, getSubscription },
  };

  const requestPermission = vi.fn(async (): Promise<NotificationPermission> => {
    events.push("permission");

    return "granted";
  });

  const register = vi.fn(async () => {
    events.push("register");

    return registration;
  });

  const currentRegistration = vi.fn(
    async (): Promise<PushRegistration | undefined> => registration,
  );

  const browser: PushBrowser = {
    origin: "https://smartfire.test",
    workerUrl: "/service-worker.js",
    deviceClass: "mobile",
    permission: () => permission,
    requestPermission,
    register,
    currentRegistration,
  };

  const pushPublicKey = vi.fn(async () => {
    events.push("key");

    return { publicKey: PUBLIC_KEY };
  });

  const createPushSubscription = vi.fn(async (_body: CreatePushSubscription) => {
    events.push("save");

    return LIST;
  });

  const pushSubscriptions = vi.fn(
    async (_expectedUserId?: number): Promise<PushSubscriptionList> => LIST,
  );

  const removePushSubscription = vi.fn(async (_id: number): Promise<PushSubscriptionList> => ({
    pushSubscriptions: [],
  }));

  const api: PushEnrollmentApi = {
    pushPublicKey,
    pushSubscriptions,
    createPushSubscription,
    removePushSubscription,
  };

  return {
    browser,
    api,
    events,
    worker,
    registration,
    subscribe,
    getSubscription,
    subscription,
    unsubscribe,
    requestPermission,
    register,
    currentRegistration,
    pushPublicKey,
    pushSubscriptions,
    createPushSubscription,
    removePushSubscription,
  };
}

/** A subscription the browser made for some other server key. */
const STALE_KEY = new Uint8Array(65).fill(4).buffer;

type SavedRow = PushSubscriptionList["pushSubscriptions"][number];

const row = (id: number, endpoint: string): SavedRow => ({
  id,
  endpoint,
  browser: "Chrome",
  version: "144",
  platform: "Linux",
});

/** `f`'s subscription, as the browser holds it under another `endpoint`. */
function subscriptionTo(f: ReturnType<typeof fixture>, endpoint: string): Subscription {
  return {
    ...f.subscription,
    endpoint,
    toJSON: () => ({ endpoint, keys: { p256dh: "p256", auth: "auth" } }),
  };
}

/**
 * Makes `f`'s API keep rows as the server does: a save under a new endpoint is a new row, which
 * takes the place of the one it names, and naming a row that's gone saves nothing.
 */
function serving(f: ReturnType<typeof fixture>, initial: readonly SavedRow[]) {
  let rows = [...initial];
  let lastId = Math.max(0, ...rows.map((saved) => saved.id));
  const list = (): PushSubscriptionList => ({ pushSubscriptions: [...rows] });

  f.pushSubscriptions.mockImplementation(async () => list());

  f.createPushSubscription.mockImplementation(async (body) => {
    const replaced = body.replaceSubscriptionId;

    if (replaced !== undefined && !rows.some((saved) => saved.id === replaced))
      throw new ActionError("NotFound", "Not found");

    const same = rows.find((saved) => saved.endpoint === body.endpoint);

    if (same === undefined) lastId += 1;

    rows = rows.filter((saved) => saved.id !== replaced && saved.endpoint !== body.endpoint);
    rows.push(row(same?.id ?? lastId, body.endpoint));

    return list();
  });

  return {
    rows: () => rows,
    /** Every device was removed from another one. */
    clear: () => {
      rows = [];
    },
  };
}

describe("explicit browser push enrollment", () => {
  beforeEach(() => mutations.setMe(meFixture));
  afterEach(() => {
    mutations.reset();
    vi.restoreAllMocks();
    localStorage.clear();
  });

  it("does not refresh or navigate a signed-out browser with a granted subscription", async () => {
    const f = fixture("granted");
    const navigate = vi.spyOn(addressBar, "assign").mockImplementation(() => undefined);

    mutations.reset();
    f.getSubscription.mockResolvedValue(f.subscription);
    await tryRefreshPushSubscription(f.browser, f.api);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(navigate).not.toHaveBeenCalled();
  });

  it("refreshes an existing granted subscription on startup without prompting or enrolling", async () => {
    const f = fixture("granted");

    f.getSubscription.mockResolvedValue(f.subscription);
    await tryRefreshPushSubscription(f.browser, f.api);
    await tryRefreshPushSubscription(f.browser, f.api);
    expect(f.createPushSubscription).toHaveBeenCalledTimes(2);
    // Each refresh names the row it renews, so it can't recreate one removed meanwhile.
    expect(f.createPushSubscription).toHaveBeenLastCalledWith({
      endpoint: ENDPOINT,
      p256dhKey: "p256",
      authKey: "auth",
      deviceClass: "mobile",
      replaceSubscriptionId: 1,
      expectedUserId: meFixture.user.id,
    });
    expect(f.requestPermission).not.toHaveBeenCalled();
    expect(f.register).not.toHaveBeenCalled();
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.pushPublicKey).not.toHaveBeenCalled();
  });

  it.each(["default", "denied"] as const)(
    "does not refresh with %s permission",
    async (permission) => {
      const f = fixture(permission);

      f.getSubscription.mockResolvedValue(f.subscription);
      await tryRefreshPushSubscription(f.browser, f.api);
      expect(f.createPushSubscription).not.toHaveBeenCalled();
      expect(f.requestPermission).not.toHaveBeenCalled();
    },
  );

  it("does not refresh unsupported browsers, missing workers or missing subscriptions", async () => {
    const f = fixture("granted");

    await tryRefreshPushSubscription(null, f.api);
    await tryRefreshPushSubscription(f.browser, f.api);
    f.currentRegistration.mockResolvedValue(undefined);
    await tryRefreshPushSubscription(f.browser, f.api);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(f.register).not.toHaveBeenCalled();
    expect(f.subscribe).not.toHaveBeenCalled();
  });

  it("keeps startup usable when refreshing an existing subscription fails", async () => {
    const f = fixture("granted");

    f.getSubscription.mockResolvedValue(f.subscription);
    f.createPushSubscription.mockRejectedValue(new Error("offline"));
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(false);
  });

  it("requests permission synchronously, then registers the selected root worker and saves typed keys", async () => {
    const f = fixture();
    const run = enablePushNotifications(f.browser, f.api);

    expect(f.events).toEqual(["permission"]);
    expect(await run).toEqual({ kind: "enabled", list: LIST, endpoint: ENDPOINT });
    expect(f.events).toEqual(["permission", "key", "register", "subscribe", "save"]);
    const options = f.subscribe.mock.calls[0]?.[0];

    expect(options?.userVisibleOnly).toBe(true);
    expect(options?.applicationServerKey).toEqual(applicationServerKey(PUBLIC_KEY));
    // It names the person this tab shows, so nobody else can be enrolled in their place.
    expect(f.createPushSubscription).toHaveBeenCalledWith({
      endpoint: ENDPOINT,
      p256dhKey: "p256",
      authKey: "auth",
      deviceClass: "mobile",
      expectedUserId: meFixture.user.id,
    });
  });

  it("reuses a subscription and granted permission without asking or subscribing again", async () => {
    const f = fixture("granted");

    f.getSubscription.mockResolvedValue(f.subscription);
    expect(await enablePushNotifications(f.browser, f.api)).toEqual({
      kind: "enabled",
      list: LIST,
      endpoint: ENDPOINT,
    });
    expect(f.requestPermission).not.toHaveBeenCalled();
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.createPushSubscription).toHaveBeenCalledOnce();
  });

  it.each(["denied", "default"] as const)(
    "returns %s without enrolling when the permission prompt is refused",
    async (permission) => {
      const f = fixture();

      f.requestPermission.mockResolvedValue(permission);
      expect(await enablePushNotifications(f.browser, f.api)).toEqual({
        kind: "denied",
        permission,
      });
      expect(f.pushPublicKey).not.toHaveBeenCalled();
      expect(f.register).not.toHaveBeenCalled();
    },
  );

  it("does not ask again when the browser already denied notifications", async () => {
    const f = fixture("denied");

    expect(await enablePushNotifications(f.browser, f.api)).toEqual({
      kind: "denied",
      permission: "denied",
    });
    expect(f.requestPermission).not.toHaveBeenCalled();
    expect(f.createPushSubscription).not.toHaveBeenCalled();
  });

  it("reports unsupported browsers and unconfigured push without attempting a subscription", async () => {
    const f = fixture("granted");

    expect(await enablePushNotifications(null, f.api)).toEqual({ kind: "unsupported" });

    const unconfigured: PushEnrollmentApi = {
      ...f.api,
      pushPublicKey: async () => ({ publicKey: null }),
    };

    expect(await enablePushNotifications(f.browser, unconfigured)).toEqual({
      kind: "failed",
      message: "Push notifications are not configured.",
    });
    expect(f.register).not.toHaveBeenCalled();
  });

  it("fails without prompting or saving when it can't tell whose account to enable", async () => {
    const f = fixture();

    const unknown = {
      kind: "failed",
      message: "Couldn't tell who is signed in. Reload the page and try again.",
      accountUnknown: true,
    };

    expect(await enablePushNotifications(f.browser, f.api, null)).toEqual(unknown);

    // The default: a page whose app and boot data know nobody yet.
    mutations.reset();
    expect(await enablePushNotifications(f.browser, f.api)).toEqual(unknown);
    expect(f.requestPermission).not.toHaveBeenCalled();
    expect(f.register).not.toHaveBeenCalled();
    expect(f.pushSubscriptions).not.toHaveBeenCalled();
    expect(f.createPushSubscription).not.toHaveBeenCalled();
  });

  it("reports registration, subscription and server failures as failed outcomes", async () => {
    for (const stage of ["register", "subscribe", "save"] as const) {
      const f = fixture("granted");
      const error = new Error(`${stage} failed`);

      if (stage === "register") f.register.mockRejectedValue(error);

      if (stage === "subscribe") f.subscribe.mockRejectedValue(error);

      if (stage === "save") f.createPushSubscription.mockRejectedValue(error);
      expect(await enablePushNotifications(f.browser, f.api)).toEqual({
        kind: "failed",
        message: error.message,
      });
    }
  });

  it("waits for the selected script to activate before subscribing", async () => {
    const f = fixture("granted");

    f.worker.state = "installing";
    let active: Worker | null = null;

    const registration: PushRegistration = {
      ...f.registration,
      get active() {
        return active;
      },
      installing: f.worker,
    };

    f.register.mockResolvedValue(registration);
    const run = enablePushNotifications(f.browser, f.api);

    await vi.waitFor(() => expect(f.register).toHaveBeenCalledOnce());
    expect(f.subscribe).not.toHaveBeenCalled();
    // The browser's registration object changes active when the installer reaches activated.
    active = f.worker;
    f.worker.state = "activated";
    f.worker.dispatchEvent(new Event("statechange"));
    expect((await run).kind).toBe("enabled");
  });

  it("follows a newer install of the same script that supersedes the one it waited on", async () => {
    const f = fixture("granted");
    const replacement = new Worker();

    f.worker.state = "installing";
    replacement.state = "installing";
    let active: Worker | null = null;
    let installing: Worker | null = f.worker;

    const registration: PushRegistration = {
      ...f.registration,
      get active() {
        return active;
      },
      get installing() {
        return installing;
      },
    };

    f.register.mockResolvedValue(registration);
    const run = enablePushNotifications(f.browser, f.api);

    await vi.waitFor(() => expect(f.register).toHaveBeenCalledOnce());
    installing = replacement;
    f.worker.state = "redundant";
    f.worker.dispatchEvent(new Event("statechange"));
    expect(f.subscribe).not.toHaveBeenCalled();
    installing = null;
    active = replacement;
    replacement.state = "activated";
    replacement.dispatchEvent(new Event("statechange"));
    expect((await run).kind).toBe("enabled");
    expect(f.subscribe).toHaveBeenCalledOnce();
  });

  it("fails when the only install goes redundant", async () => {
    const f = fixture("granted");

    f.worker.state = "installing";

    const registration: PushRegistration = {
      ...f.registration,
      active: null,
      installing: f.worker,
    };

    f.register.mockResolvedValue(registration);
    const run = enablePushNotifications(f.browser, f.api);

    await vi.waitFor(() => expect(f.register).toHaveBeenCalledOnce());
    f.worker.state = "redundant";
    f.worker.dispatchEvent(new Event("statechange"));
    expect(await run).toEqual({ kind: "failed", message: "The push worker failed to install." });
  });

  it("gives a slow install the activation timeout before failing", async () => {
    vi.useFakeTimers();

    try {
      const f = fixture("granted");

      f.worker.state = "installing";
      f.register.mockResolvedValue({ ...f.registration, active: null, installing: f.worker });

      let outcome: PushEnrollmentOutcome | null = null;

      void enablePushNotifications(f.browser, f.api).then((result) => {
        outcome = result;
      });
      await vi.advanceTimersByTimeAsync(WORKER_ACTIVATION_TIMEOUT_MS - 1);
      expect(outcome).toBeNull();
      await vi.advanceTimersByTimeAsync(1);
      expect(outcome).toEqual({ kind: "failed", message: "The push worker did not activate." });
      expect(WORKER_ACTIVATION_TIMEOUT_MS).toBe(30_000);
    } finally {
      vi.useRealTimers();
    }
  });

  it("replaces a subscription made for another server key", async () => {
    const f = fixture("granted");

    const stale = {
      ...f.subscription,
      endpoint: "https://fcm.googleapis.com/fcm/send/stale",
      options: { applicationServerKey: new Uint8Array(65).fill(4).buffer },
      unsubscribe: vi.fn(async () => true),
    };

    f.getSubscription.mockResolvedValue(stale);
    expect(await enablePushNotifications(f.browser, f.api)).toEqual({
      kind: "enabled",
      list: LIST,
      endpoint: ENDPOINT,
    });
    expect(stale.unsubscribe).toHaveBeenCalledOnce();
    expect(f.subscribe).toHaveBeenCalledWith({
      userVisibleOnly: true,
      applicationServerKey: applicationServerKey(PUBLIC_KEY),
    });
  });

  it("keeps a subscription made for the server's key", async () => {
    const f = fixture("granted");

    const current = {
      ...f.subscription,
      options: { applicationServerKey: applicationServerKey(PUBLIC_KEY).buffer },
    };

    f.getSubscription.mockResolvedValue(current);
    expect((await enablePushNotifications(f.browser, f.api)).kind).toBe("enabled");
    expect(f.unsubscribe).not.toHaveBeenCalled();
    expect(f.subscribe).not.toHaveBeenCalled();
  });

  it("refuses a registration with another scope or active script", async () => {
    for (const wrong of ["scope", "script"] as const) {
      const f = fixture("granted");

      const browser =
        wrong === "script" ? { ...f.browser, workerUrl: "/wrong-service-worker.js" } : f.browser;

      if (wrong === "scope")
        f.register.mockResolvedValue({ ...f.registration, scope: "https://smartfire.test/app/" });
      expect((await enablePushNotifications(browser, f.api)).kind).toBe("failed");
      expect(f.subscribe).not.toHaveBeenCalled();
    }
  });

  it("inspection neither prompts nor registers, including when no root worker exists", async () => {
    const f = fixture();

    f.currentRegistration.mockResolvedValue(undefined);
    expect(await inspectPush(f.browser)).toEqual({
      permission: "default",
      subscribed: false,
      endpoint: null,
      staleKey: false,
    });
    expect(f.requestPermission).not.toHaveBeenCalled();
    expect(f.register).not.toHaveBeenCalled();
    expect(await inspectPush(null)).toEqual({
      permission: "unsupported",
      subscribed: false,
      endpoint: null,
      staleKey: false,
    });
  });

  it("inspection reports this browser's endpoint so Settings can match it against saved devices", async () => {
    const f = fixture("granted");

    f.getSubscription.mockResolvedValue(f.subscription);
    expect(await inspectPush(f.browser)).toEqual({
      permission: "granted",
      subscribed: true,
      endpoint: ENDPOINT,
      staleKey: false,
    });
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.pushPublicKey).not.toHaveBeenCalled();
  });

  it("inspection flags a subscription made for another server key, even one still saved", async () => {
    const f = fixture("granted");

    const subscription = (applicationServerKey: ArrayBuffer | null | undefined) => ({
      ...f.subscription,
      options: applicationServerKey === undefined ? undefined : { applicationServerKey },
    });

    f.getSubscription.mockResolvedValue(subscription(STALE_KEY));
    expect((await inspectPush(f.browser, f.api)).staleKey).toBe(true);

    f.getSubscription.mockResolvedValue(subscription(applicationServerKey(PUBLIC_KEY).buffer));
    expect((await inspectPush(f.browser, f.api)).staleKey).toBe(false);

    f.pushPublicKey.mockClear();

    for (const unknown of [null, undefined]) {
      f.getSubscription.mockResolvedValue(subscription(unknown));
      expect((await inspectPush(f.browser, f.api)).staleKey).toBe(false);
    }

    expect(f.pushPublicKey).not.toHaveBeenCalled();

    // An unreachable key endpoint can't say it's stale.
    f.getSubscription.mockResolvedValue(subscription(STALE_KEY));
    f.pushPublicKey.mockRejectedValue(new Error("offline"));
    expect((await inspectPush(f.browser, f.api)).staleKey).toBe(false);
  });

  it("does not save again a subscription removed from another device", async () => {
    const f = fixture("granted");

    f.getSubscription.mockResolvedValue(f.subscription);
    f.pushSubscriptions.mockResolvedValue({ pushSubscriptions: [] });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.unsubscribe).not.toHaveBeenCalled();
  });

  it("saves the subscription the browser changed in place of the one it replaced", async () => {
    const f = fixture("granted");
    const NEW_ENDPOINT = "https://fcm.googleapis.com/fcm/send/changed";

    f.getSubscription.mockResolvedValue({
      ...f.subscription,
      endpoint: NEW_ENDPOINT,
      toJSON: () => ({ endpoint: NEW_ENDPOINT, keys: { p256dh: "p256-new", auth: "auth-new" } }),
    });

    // Without the endpoint it replaced, a subscription the server doesn't list stays unsaved.
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).not.toHaveBeenCalled();

    await expect(tryRefreshPushSubscription(f.browser, f.api, ENDPOINT)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith({
      endpoint: NEW_ENDPOINT,
      p256dhKey: "p256-new",
      authKey: "auth-new",
      deviceClass: "mobile",
      replaceSubscriptionId: 1,
      expectedUserId: meFixture.user.id,
    });
    expect(f.subscribe).not.toHaveBeenCalled();
  });

  it("saves nothing for a changed subscription whose earlier one this account never saved", async () => {
    const f = fixture("granted");
    const NEW_ENDPOINT = "https://fcm.googleapis.com/fcm/send/changed";

    f.getSubscription.mockResolvedValue({ ...f.subscription, endpoint: NEW_ENDPOINT });

    await expect(
      tryRefreshPushSubscription(f.browser, f.api, "https://fcm.googleapis.com/fcm/send/other"),
    ).resolves.toBe(true);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
  });

  it("replaces a saved subscription made for an old server key in the background", async () => {
    const f = fixture("granted");
    const NEW_ENDPOINT = "https://fcm.googleapis.com/fcm/send/renewed";

    const stale = {
      ...f.subscription,
      options: { applicationServerKey: STALE_KEY },
      unsubscribe: vi.fn(async () => true),
    };

    const renewed = {
      ...f.subscription,
      endpoint: NEW_ENDPOINT,
      toJSON: () => ({ endpoint: NEW_ENDPOINT, keys: { p256dh: "p256-new", auth: "auth-new" } }),
    };

    f.getSubscription.mockResolvedValue(stale);
    f.subscribe.mockResolvedValue(renewed);
    f.createPushSubscription.mockResolvedValue({
      pushSubscriptions: [
        ...LIST.pushSubscriptions,
        { id: 2, endpoint: NEW_ENDPOINT, browser: "Chrome", version: "144", platform: "Linux" },
      ],
    });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(stale.unsubscribe).toHaveBeenCalledOnce();
    expect(f.subscribe).toHaveBeenCalledWith({
      userVisibleOnly: true,
      applicationServerKey: applicationServerKey(PUBLIC_KEY),
    });
    // One save swaps the new endpoint in for row 1; nothing is removed separately.
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith({
      endpoint: NEW_ENDPOINT,
      p256dhKey: "p256-new",
      authKey: "auth-new",
      deviceClass: "mobile",
      replaceSubscriptionId: 1,
      expectedUserId: meFixture.user.id,
    });
    expect(f.removePushSubscription).not.toHaveBeenCalled();
    expect(f.requestPermission).not.toHaveBeenCalled();
    expect(localStorage.getItem(`smartfire.push.rotation.${meFixture.user.id}`)).toBeNull();
  });

  it("re-saves a saved subscription made for the current key without replacing it", async () => {
    const f = fixture("granted");

    f.getSubscription.mockResolvedValue({
      ...f.subscription,
      options: { applicationServerKey: applicationServerKey(PUBLIC_KEY).buffer },
    });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledOnce();
    expect(f.unsubscribe).not.toHaveBeenCalled();
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.removePushSubscription).not.toHaveBeenCalled();
  });

  it("reports a refresh that couldn't reach the server as unfinished", async () => {
    const f = fixture("granted");

    f.getSubscription.mockResolvedValue(f.subscription);
    f.pushSubscriptions.mockRejectedValue(new Error("offline"));
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(false);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
  });

  it("waits on an activating worker rather than a newer one installing behind it", async () => {
    const f = fixture("granted");
    const newer = new Worker();

    f.worker.state = "activating";
    newer.state = "installing";
    f.register.mockResolvedValue({ ...f.registration, active: f.worker, installing: newer });

    const run = enablePushNotifications(f.browser, f.api);

    await vi.waitFor(() => expect(f.register).toHaveBeenCalledOnce());
    expect(f.subscribe).not.toHaveBeenCalled();
    f.worker.state = "activated";
    f.worker.dispatchEvent(new Event("statechange"));
    expect((await run).kind).toBe("enabled");
    expect(f.subscribe).toHaveBeenCalledOnce();
  });

  it("drops the replaced endpoint's saved row when enabling replaces an old-key subscription", async () => {
    const f = fixture("granted");
    const STALE_ENDPOINT = "https://fcm.googleapis.com/fcm/send/stale";

    const stale = {
      ...f.subscription,
      endpoint: STALE_ENDPOINT,
      options: { applicationServerKey: STALE_KEY },
      unsubscribe: vi.fn(async () => true),
    };

    const both: PushSubscriptionList = {
      pushSubscriptions: [
        ...LIST.pushSubscriptions,
        { id: 7, endpoint: STALE_ENDPOINT, browser: "Chrome", version: "143", platform: "Linux" },
      ],
    };

    f.getSubscription.mockResolvedValue(stale);
    f.createPushSubscription.mockResolvedValue(both);
    f.removePushSubscription.mockResolvedValue(LIST);
    expect(await enablePushNotifications(f.browser, f.api)).toEqual({
      kind: "enabled",
      list: LIST,
      endpoint: ENDPOINT,
    });
    expect(f.removePushSubscription).toHaveBeenCalledExactlyOnceWith(7);

    // The new subscription is saved even when the old row can't be dropped.
    f.getSubscription.mockResolvedValue(stale);
    f.removePushSubscription.mockRejectedValue(new Error("offline"));
    expect(await enablePushNotifications(f.browser, f.api)).toEqual({
      kind: "enabled",
      list: both,
      endpoint: ENDPOINT,
    });
  });

  it("unsubscribes only the local endpoint after removing a device", async () => {
    const f = fixture();

    f.getSubscription.mockResolvedValue(f.subscription);
    await unsubscribePushEndpoint("https://fcm.googleapis.com/other-device", f.browser);
    expect(f.unsubscribe).not.toHaveBeenCalled();
    await unsubscribePushEndpoint(ENDPOINT, f.browser);
    expect(f.unsubscribe).toHaveBeenCalledOnce();
    expect(f.requestPermission).not.toHaveBeenCalled();
  });

  it("removing this device waits for a change holding the enrollment lock", async () => {
    const f = fixture();
    const held = Promise.withResolvers<void>();

    f.getSubscription.mockResolvedValue(f.subscription);

    const holding = withPushLock(() => held.promise, null);
    const removing = unsubscribePushEndpoint(ENDPOINT, f.browser);

    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(f.getSubscription).not.toHaveBeenCalled();
    held.resolve();
    await holding;
    await removing;
    expect(f.unsubscribe).toHaveBeenCalledOnce();
  });

  it("decodes padded and unpadded base64url keys and rejects malformed keys", () => {
    const padded = applicationServerKey(PUBLIC_KEY);

    expect(applicationServerKey(PUBLIC_KEY.replace(/=+$/, ""))).toEqual(padded);
    expect(padded).toHaveLength(65);
    expect(padded[0]).toBe(4);
    expect(() => applicationServerKey("invalid")).toThrow();
    expect(() => applicationServerKey("AQ==")).toThrow();
  });
});

describe("background refreshes that race other devices and interruptions", () => {
  const NEW_ENDPOINT = "https://fcm.googleapis.com/fcm/send/renewed";
  const ROTATION = `smartfire.push.rotation.${meFixture.user.id}`;
  const SIGNED_OUT = "smartfire.push.signedOut";

  beforeEach(() => mutations.setMe(meFixture));
  afterEach(() => {
    mutations.reset();
    vi.restoreAllMocks();
    localStorage.clear();
  });

  /** A browser holding a saved subscription made for an old key, and its renewal. */
  function staleFixture() {
    const f = fixture("granted");

    const stale = {
      ...f.subscription,
      options: { applicationServerKey: STALE_KEY },
      unsubscribe: vi.fn(async () => true),
    };

    const renewed = {
      ...f.subscription,
      endpoint: NEW_ENDPOINT,
      options: { applicationServerKey: applicationServerKey(PUBLIC_KEY).buffer },
      toJSON: () => ({ endpoint: NEW_ENDPOINT, keys: { p256dh: "p256-new", auth: "auth-new" } }),
    };

    f.getSubscription.mockResolvedValue(stale);
    f.subscribe.mockResolvedValue(renewed);

    return { ...f, stale, renewed };
  }

  const removedElsewhere = () => new ActionError("NotFound", "Not found");

  it("never brings back a device removed elsewhere between the list and the save", async () => {
    const f = fixture("granted");

    f.getSubscription.mockResolvedValue(f.subscription);
    // The row was listed, then removed from another device before this save landed.
    f.createPushSubscription.mockRejectedValue(removedElsewhere());
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ endpoint: ENDPOINT, replaceSubscriptionId: 1 }),
    );
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.removePushSubscription).not.toHaveBeenCalled();
  });

  it("ends a key rotation without a row when the device was removed meanwhile", async () => {
    const f = staleFixture();

    f.createPushSubscription.mockRejectedValue(removedElsewhere());
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ endpoint: NEW_ENDPOINT, replaceSubscriptionId: 1 }),
    );
    expect(localStorage.getItem(ROTATION)).toBeNull();
  });

  it("leaves an old-key subscription alone until the worker is fully active", async () => {
    const f = staleFixture();

    f.worker.state = "activating";
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(false);
    expect(f.stale.unsubscribe).not.toHaveBeenCalled();
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(localStorage.getItem(ROTATION)).toBeNull();
  });

  it("finishes a rotation whose subscribe failed, replacing the old row", async () => {
    const f = staleFixture();

    f.subscribe.mockRejectedValueOnce(new Error("push service unreachable"));
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(false);
    expect(f.stale.unsubscribe).toHaveBeenCalledOnce();
    expect(JSON.parse(localStorage.getItem(ROTATION) ?? "null")).toEqual({
      oldId: 1,
      oldEndpoint: ENDPOINT,
    });

    // The next page load: the browser holds nothing, and row 1 is still listed.
    f.getSubscription.mockResolvedValue(null);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith({
      endpoint: NEW_ENDPOINT,
      p256dhKey: "p256-new",
      authKey: "auth-new",
      deviceClass: "mobile",
      replaceSubscriptionId: 1,
      expectedUserId: meFixture.user.id,
    });
    expect(f.removePushSubscription).not.toHaveBeenCalled();
    expect(localStorage.getItem(ROTATION)).toBeNull();
  });

  it("finishes a rotation whose save failed without subscribing again", async () => {
    const f = staleFixture();

    f.createPushSubscription.mockRejectedValueOnce(new Error("offline"));
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(false);
    expect(localStorage.getItem(ROTATION)).not.toBeNull();

    // The browser now holds the renewed subscription, which the server doesn't list yet.
    f.getSubscription.mockResolvedValue(f.renewed);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.subscribe).toHaveBeenCalledOnce();
    expect(f.createPushSubscription).toHaveBeenCalledTimes(2);
    expect(f.createPushSubscription).toHaveBeenLastCalledWith(
      expect.objectContaining({ endpoint: NEW_ENDPOINT, replaceSubscriptionId: 1 }),
    );
    expect(localStorage.getItem(ROTATION)).toBeNull();
  });

  it("drops an interrupted rotation once its device was removed elsewhere", async () => {
    const f = staleFixture();

    localStorage.setItem(ROTATION, JSON.stringify({ oldId: 1, oldEndpoint: ENDPOINT }));
    f.getSubscription.mockResolvedValue(f.renewed);
    f.pushSubscriptions.mockResolvedValue({ pushSubscriptions: [] });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(localStorage.getItem(ROTATION)).toBeNull();
  });

  it("explicit enabling after an interrupted rotation drops the old row and saves anew", async () => {
    const f = staleFixture();

    localStorage.setItem(ROTATION, JSON.stringify({ oldId: 1, oldEndpoint: ENDPOINT }));
    f.getSubscription.mockResolvedValue(null);
    f.createPushSubscription.mockResolvedValue({
      pushSubscriptions: [
        ...LIST.pushSubscriptions,
        { id: 2, endpoint: NEW_ENDPOINT, browser: "Chrome", version: "144", platform: "Linux" },
      ],
    });
    expect((await enablePushNotifications(f.browser, f.api)).kind).toBe("enabled");
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.not.objectContaining({ replaceSubscriptionId: expect.anything() }),
    );
    expect(f.removePushSubscription).toHaveBeenCalledExactlyOnceWith(1);
    expect(localStorage.getItem(ROTATION)).toBeNull();
  });

  it("forgets the signed-out account once this browser unsubscribed cleanly", async () => {
    const f = fixture("granted");

    await releasePushAfterSignOut(f.subscription, 7);
    expect(f.unsubscribe).toHaveBeenCalledOnce();
    expect(localStorage.getItem(SIGNED_OUT)).toBeNull();
  });

  it("saves the subscription again when the account that signed out here signs back in", async () => {
    const f = fixture("granted");

    f.unsubscribe.mockRejectedValue(new Error("unsubscribe failed"));
    await releasePushAfterSignOut(f.subscription, 7);
    expect(JSON.parse(localStorage.getItem(SIGNED_OUT) ?? "null")).toEqual({
      userId: 7,
      endpoint: ENDPOINT,
    });

    // Signing out removed its row on the server.
    f.getSubscription.mockResolvedValue(f.subscription);
    f.pushSubscriptions.mockResolvedValue({ pushSubscriptions: [] });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith({
      endpoint: ENDPOINT,
      p256dhKey: "p256",
      authKey: "auth",
      deviceClass: "mobile",
      expectedUserId: 7,
    });
    expect(localStorage.getItem(SIGNED_OUT)).toBeNull();

    // Handled once: a later removal elsewhere stays removed.
    await tryRefreshPushSubscription(f.browser, f.api);
    expect(f.createPushSubscription).toHaveBeenCalledOnce();
  });

  it("never brings back a device removed elsewhere when signing out can't unsubscribe", async () => {
    const f = fixture("granted");

    // Another device removed this one; signing out here then removed no row.
    localStorage.setItem(SIGNED_OUT, JSON.stringify({ userId: 7, endpoint: ENDPOINT }));
    f.unsubscribe.mockRejectedValue(new Error("unsubscribe failed"));
    await releasePushAfterSignOut(f.subscription, null);
    expect(f.unsubscribe).toHaveBeenCalledOnce();
    expect(localStorage.getItem(SIGNED_OUT)).toBeNull();

    // The same account signs back in: the browser still holds the subscription, unlisted.
    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: 7 } });
    f.getSubscription.mockResolvedValue(f.subscription);
    f.pushSubscriptions.mockResolvedValue({ pushSubscriptions: [] });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
  });

  it("saves again after sign-in a subscription signing out removed but couldn't unsubscribe", async () => {
    const f = fixture("granted");

    f.unsubscribe.mockRejectedValue(new Error("unsubscribe failed"));
    await releasePushAfterSignOut(f.subscription, 7);
    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: 7 } });
    f.getSubscription.mockResolvedValue(f.subscription);
    f.pushSubscriptions.mockResolvedValue({ pushSubscriptions: [] });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ endpoint: ENDPOINT }),
    );
  });

  it("finishes an explicit enable that stopped after dropping the old-key subscription", async () => {
    const f = staleFixture();

    // The page goes away between the unsubscribe and the new subscription.
    f.subscribe.mockRejectedValueOnce(new Error("page closed"));
    expect((await enablePushNotifications(f.browser, f.api)).kind).toBe("failed");
    expect(f.stale.unsubscribe).toHaveBeenCalledOnce();
    expect(JSON.parse(localStorage.getItem(ROTATION) ?? "null")).toEqual({
      oldId: 1,
      oldEndpoint: ENDPOINT,
    });

    // The next page load: the browser holds nothing, and row 1 is still listed.
    f.getSubscription.mockResolvedValue(null);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ endpoint: NEW_ENDPOINT, replaceSubscriptionId: 1 }),
    );
    expect(localStorage.getItem(ROTATION)).toBeNull();
  });

  it("never enrolls another account that signs in on a browser someone signed out of", async () => {
    const f = fixture("granted");

    f.unsubscribe.mockRejectedValue(new Error("unsubscribe failed"));
    await releasePushAfterSignOut(f.subscription, 7);
    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: 8 } });
    f.getSubscription.mockResolvedValue(f.subscription);
    f.pushSubscriptions.mockResolvedValue({ pushSubscriptions: [] });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(localStorage.getItem(SIGNED_OUT)).toBeNull();

    // Nor the first account later, once the record was cleared.
    mutations.setMe(meFixture);
    await tryRefreshPushSubscription(f.browser, f.api);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
  });

  it("never enrolls the account signed in since from a tab still showing the one that left", async () => {
    const f = fixture("granted");

    // Ada (7) signed out here but the browser kept the subscription.
    f.unsubscribe.mockRejectedValue(new Error("unsubscribe failed"));
    await releasePushAfterSignOut(f.subscription, 7);

    const record = localStorage.getItem(SIGNED_OUT);

    expect(record).not.toBeNull();

    // Bob signs in just after this older tab, still showing Ada, read her rows: the save is refused.
    f.getSubscription.mockResolvedValue(f.subscription);
    f.pushSubscriptions.mockResolvedValue({ pushSubscriptions: [] });
    f.createPushSubscription.mockRejectedValueOnce(
      new ActionError("Conflict", "Signed in as someone else."),
    );
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ endpoint: ENDPOINT, expectedUserId: 7 }),
    );
    // Ada's record survives the refusal, so she is still restored once she is back.
    expect(localStorage.getItem(SIGNED_OUT)).toBe(record);

    // Ada signs back in: her next refresh saves her subscription again and clears the record.
    f.createPushSubscription.mockResolvedValueOnce(LIST);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledTimes(2);
    expect(f.createPushSubscription).toHaveBeenLastCalledWith(
      expect.objectContaining({ endpoint: ENDPOINT, expectedUserId: 7 }),
    );
    expect(localStorage.getItem(SIGNED_OUT)).toBeNull();

    // The record is gone, so a row removed since stays removed.
    await tryRefreshPushSubscription(f.browser, f.api);
    expect(f.createPushSubscription).toHaveBeenCalledTimes(2);
  });

  it("fails enabling, keeping the old-key subscription, when the saved rows can't be read", async () => {
    const f = staleFixture();

    f.pushSubscriptions.mockRejectedValue(new Error("offline"));
    expect(await enablePushNotifications(f.browser, f.api)).toEqual({
      kind: "failed",
      message: "offline",
    });
    expect(f.stale.unsubscribe).not.toHaveBeenCalled();
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(localStorage.getItem(ROTATION)).toBeNull();

    // Once the rows can be read, enabling replaces the old row as usual.
    f.pushSubscriptions.mockResolvedValue(LIST);
    expect((await enablePushNotifications(f.browser, f.api)).kind).toBe("enabled");
    expect(f.removePushSubscription).toHaveBeenCalledExactlyOnceWith(1);
  });
});

describe("signing this browser out", () => {
  const NEW_ENDPOINT = "https://fcm.googleapis.com/fcm/send/renewed";
  const ROTATION = `smartfire.push.rotation.${meFixture.user.id}`;
  const SIGNED_OUT = "smartfire.push.signedOut";

  afterEach(() => {
    mutations.reset();
    vi.restoreAllMocks();
    localStorage.clear();
  });

  /** The server's answer; `ownerId` is whose row it removed. */
  const signedOut = (pushSubscriptionRemoved: boolean, ownerId?: number): SignOutAnswer => {
    const wire = { kind: "navigate", location: "/session/new", pushSubscriptionRemoved } as const;

    return ownerId === undefined ? wire : { ...wire, pushSubscriptionOwnerId: ownerId };
  };

  /** Lets every pending promise and timer callback run. */
  const settle = () => new Promise((resolve) => setTimeout(resolve, 10));

  it("sends this browser's endpoint, then unsubscribes once the server signed it out", async () => {
    const f = fixture("granted");
    const runSignOut = vi.fn(async (_endpoint: string | null) => signedOut(true));

    f.getSubscription.mockResolvedValue(f.subscription);
    await expect(signOutWithPushCleanup(runSignOut, f.browser)).resolves.toEqual({
      location: "/session/new",
    });
    expect(runSignOut).toHaveBeenCalledExactlyOnceWith(ENDPOINT);
    expect(f.unsubscribe).toHaveBeenCalledOnce();
  });

  it("keeps the subscription and rejects with the reason when the server keeps the session", async () => {
    const f = fixture("granted");

    const refusal: SignOutAnswer = {
      kind: "error",
      fieldErrors: { base: ["Too many requests. Try again later."] },
    };

    f.getSubscription.mockResolvedValue(f.subscription);
    await expect(signOutWithPushCleanup(async () => refusal, f.browser)).rejects.toMatchObject({
      tag: "Refused",
      message: "Too many requests. Try again later.",
    });
    expect(f.unsubscribe).not.toHaveBeenCalled();
    expect(localStorage.getItem(SIGNED_OUT)).toBeNull();
  });

  it("forgets the rows this browser was saved under, once the server signed it out", async () => {
    const f = fixture("granted");
    const record = JSON.stringify({ id: 1, endpoint: ENDPOINT });
    const keys = ["smartfire.push.enrolled.7", "smartfire.push.enrolled.8"];
    const kept = () => keys.map((key) => localStorage.getItem(key));

    const refusal: SignOutAnswer = {
      kind: "error",
      fieldErrors: { base: ["Too many requests. Try again later."] },
    };

    for (const key of keys) localStorage.setItem(key, record);

    f.getSubscription.mockResolvedValue(f.subscription);
    await expect(signOutWithPushCleanup(async () => refusal, f.browser)).rejects.toMatchObject({
      tag: "Refused",
    });
    expect(kept()).toEqual([record, record]);

    await signOutWithPushCleanup(async () => signedOut(true, 7), f.browser);
    expect(kept()).toEqual([null, null]);
  });

  it("counts an already ended session as signed out", async () => {
    const f = fixture("granted");

    f.getSubscription.mockResolvedValue(f.subscription);
    await expect(
      signOutWithPushCleanup(async () => {
        throw new ActionError("Unauthorized", "Signed out");
      }, f.browser),
    ).resolves.toEqual({ location: null });
    expect(f.unsubscribe).toHaveBeenCalledOnce();
  });

  it("waits for a key rotation in flight and signs out the endpoint it saved", async () => {
    const f = fixture("granted");

    const stale = {
      ...f.subscription,
      options: { applicationServerKey: STALE_KEY },
      unsubscribe: vi.fn(async () => {
        held = null;

        return true;
      }),
    };

    const renewed = {
      ...f.subscription,
      endpoint: NEW_ENDPOINT,
      options: { applicationServerKey: applicationServerKey(PUBLIC_KEY).buffer },
      toJSON: () => ({ endpoint: NEW_ENDPOINT, keys: { p256dh: "p256-new", auth: "auth-new" } }),
      unsubscribe: vi.fn(async () => {
        held = null;

        return true;
      }),
    };

    let held: Subscription | null = stale;

    f.getSubscription.mockImplementation(async () => held);
    f.subscribe.mockImplementation(async () => {
      held = renewed;

      return renewed;
    });

    // The server's rows: the old-key one, which the rotation replaces in place.
    let rows = [...LIST.pushSubscriptions];
    const saving = Promise.withResolvers<void>();

    f.pushSubscriptions.mockImplementation(async () => ({ pushSubscriptions: rows }));
    f.createPushSubscription.mockImplementation(async (body) => {
      await saving.promise;
      rows = rows.map((row) =>
        row.id === body.replaceSubscriptionId ? { ...row, endpoint: body.endpoint } : row,
      );

      return { pushSubscriptions: rows };
    });

    const runSignOut = vi.fn(async (endpoint: string | null) => {
      const before = rows.length;

      rows = rows.filter((row) => row.endpoint !== endpoint);

      return signedOut(rows.length < before, meFixture.user.id);
    });

    // The rotation has swapped the browser's subscription and is saving the new one...
    mutations.setMe(meFixture);
    const refreshed = tryRefreshPushSubscription(f.browser, f.api);

    await vi.waitFor(() => expect(f.createPushSubscription).toHaveBeenCalledOnce());

    // ...when this browser signs out: it waits for the rotation rather than send the old endpoint.
    const leaving = signOutWithPushCleanup(runSignOut, f.browser);

    await settle();
    expect(runSignOut).not.toHaveBeenCalled();

    saving.resolve();
    await expect(refreshed).resolves.toBe(true);
    await expect(leaving).resolves.toEqual({ location: "/session/new" });
    expect(runSignOut).toHaveBeenCalledExactlyOnceWith(NEW_ENDPOINT);
    expect(renewed.unsubscribe).toHaveBeenCalledOnce();
    expect(held).toBeNull();
    expect(rows).toEqual([]);
    expect(localStorage.getItem(SIGNED_OUT)).toBeNull();
  });

  it("stops a refresh that waited behind the sign-out", async () => {
    const f = fixture("granted");
    const answered = Promise.withResolvers<SignOutAnswer>();

    mutations.setMe(meFixture);
    f.getSubscription.mockResolvedValue(f.subscription);

    const leaving = signOutWithPushCleanup(() => answered.promise, f.browser);
    const refreshed = tryRefreshPushSubscription(f.browser, f.api);

    await settle();
    answered.resolve(signedOut(true));
    await expect(leaving).resolves.toEqual({ location: "/session/new" });
    await expect(refreshed).resolves.toBe(true);
    expect(f.pushSubscriptions).not.toHaveBeenCalled();
    expect(f.createPushSubscription).not.toHaveBeenCalled();
  });

  it("stops enabling when the browser signs out while the permission prompt is open", async () => {
    const f = fixture("default");
    const answered = Promise.withResolvers<NotificationPermission>();

    mutations.setMe(meFixture);
    f.requestPermission.mockReturnValue(answered.promise);

    const enabling = enablePushNotifications(f.browser, f.api);

    await signOutWithPushCleanup(async () => signedOut(true), f.browser);
    answered.resolve("granted");
    await expect(enabling).resolves.toEqual({
      kind: "failed",
      message: "This browser signed out.",
    });
    expect(f.register).not.toHaveBeenCalled();
    expect(f.createPushSubscription).not.toHaveBeenCalled();
  });

  it("drops a subscription that appeared while signing out", async () => {
    const f = fixture("granted");

    const other = {
      ...f.subscription,
      endpoint: NEW_ENDPOINT,
      unsubscribe: vi.fn(async () => true),
    };

    f.getSubscription.mockResolvedValueOnce(f.subscription).mockResolvedValue(other);
    await signOutWithPushCleanup(async () => signedOut(true), f.browser);
    expect(f.unsubscribe).toHaveBeenCalledOnce();
    expect(other.unsubscribe).toHaveBeenCalledOnce();
  });

  it("remembers the account whose row the server removed, not the one a stale tab shows", async () => {
    const f = fixture("granted");
    const [ada, bob] = [7, 8];

    // This tab still shows Ada, but the browser's session is Bob's: signing out removed his row.
    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: ada } });
    f.getSubscription.mockResolvedValue(f.subscription);
    f.unsubscribe.mockRejectedValue(new Error("unsubscribe failed"));
    await signOutWithPushCleanup(async () => signedOut(true, bob), f.browser);
    expect(f.unsubscribe).toHaveBeenCalledOnce();
    expect(JSON.parse(localStorage.getItem(SIGNED_OUT) ?? "null")).toEqual({
      userId: bob,
      endpoint: ENDPOINT,
    });

    // Ada signs in here: the subscription was never hers, so nothing is saved for her.
    f.pushSubscriptions.mockResolvedValue({ pushSubscriptions: [] });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(localStorage.getItem(SIGNED_OUT)).toBeNull();
  });

  it("saves again for the account the server named, even on a page that knows nobody", async () => {
    const f = fixture("granted");

    // The two-step setup screen loads without the shell: the store knows nobody.
    mutations.reset();
    f.getSubscription.mockResolvedValue(f.subscription);
    f.unsubscribe.mockRejectedValue(new Error("unsubscribe failed"));
    await signOutWithPushCleanup(async () => signedOut(true, 7), f.browser);
    expect(JSON.parse(localStorage.getItem(SIGNED_OUT) ?? "null")).toEqual({
      userId: 7,
      endpoint: ENDPOINT,
    });

    // The same account signs back in: its subscription is saved again, for it alone.
    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: 7 } });
    f.pushSubscriptions.mockResolvedValue({ pushSubscriptions: [] });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ endpoint: ENDPOINT, expectedUserId: 7 }),
    );
  });

  it("remembers nobody when the server removed a row without saying whose", async () => {
    const f = fixture("granted");

    // An older server: `pushSubscriptionRemoved` alone, so the tab's own account is no proof.
    mutations.setMe(meFixture);
    f.getSubscription.mockResolvedValue(f.subscription);
    f.unsubscribe.mockRejectedValue(new Error("unsubscribe failed"));
    await signOutWithPushCleanup(async () => signedOut(true), f.browser);
    expect(f.unsubscribe).toHaveBeenCalledOnce();
    expect(localStorage.getItem(SIGNED_OUT)).toBeNull();

    f.pushSubscriptions.mockResolvedValue({ pushSubscriptions: [] });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
  });

  /**
   * The server's session belongs to `session.owner`, whose saved rows `rowsOf` gives; a list or
   * save naming anyone else is refused as the server refuses it, creating nothing.
   */
  function serverSession(
    f: ReturnType<typeof fixture>,
    owner: number,
    rowsOf: (owner: number) => PushSubscriptionList = () => LIST,
  ) {
    const saved: number[] = [];
    const session = { owner, saved };

    const expecting = (expectedUserId: number | undefined) => {
      if (expectedUserId !== undefined && expectedUserId !== session.owner)
        throw new ActionError("Conflict", "Signed in as someone else.");
    };

    f.pushSubscriptions.mockImplementation(async (expectedUserId) => {
      expecting(expectedUserId);

      return rowsOf(session.owner);
    });
    f.createPushSubscription.mockImplementation(async (body) => {
      expecting(body.expectedUserId);
      session.saved.push(session.owner);

      return rowsOf(session.owner);
    });

    return session;
  }

  /** The browser holds `ENDPOINT`, saved as row 1, made for a server key no longer in use. */
  function oldKeySubscription(f: ReturnType<typeof fixture>) {
    const stale = {
      ...f.subscription,
      options: { applicationServerKey: STALE_KEY },
      unsubscribe: vi.fn(async () => true),
    };

    const renewed = {
      ...f.subscription,
      endpoint: NEW_ENDPOINT,
      options: { applicationServerKey: applicationServerKey(PUBLIC_KEY).buffer },
      unsubscribe: vi.fn(async () => true),
    };

    f.getSubscription.mockResolvedValue(stale);
    f.subscribe.mockResolvedValue(renewed);

    return { stale, renewed };
  }

  it("names the account shown at the click, even once the app switches account", async () => {
    const f = fixture("default");
    const [ada, bob] = [7, 8];
    const answered = Promise.withResolvers<NotificationPermission>();
    const session = serverSession(f, ada);

    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: ada } });
    f.requestPermission.mockReturnValue(answered.promise);

    const enabling = enablePushNotifications(f.browser, f.api);

    // While the prompt is open Bob signs in, and this tab's app learns of it.
    session.owner = bob;
    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: bob } });
    answered.resolve("granted");
    await expect(enabling).resolves.toEqual({
      kind: "failed",
      message: "Someone else signed in on this browser. Reload the page to continue.",
    });
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ expectedUserId: ada }),
    );
    expect(session.saved).toEqual([]);
  });

  it("leaves an old-key subscription alone when someone else is signed in already", async () => {
    const f = fixture("granted");
    const [ada, bob] = [7, 8];
    const { stale } = oldKeySubscription(f);
    const session = serverSession(f, bob);
    const rotation = JSON.stringify({ oldId: 1, oldEndpoint: ENDPOINT });
    const signedOutRecord = JSON.stringify({ userId: ada, endpoint: ENDPOINT });

    // A tab still showing Ada, whose subscription this is; the browser's session is Bob's.
    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: ada } });
    localStorage.setItem(ROTATION, rotation);
    localStorage.setItem(SIGNED_OUT, signedOutRecord);
    await expect(enablePushNotifications(f.browser, f.api)).resolves.toEqual({
      kind: "failed",
      message: "Someone else signed in on this browser. Reload the page to continue.",
    });
    expect(f.pushSubscriptions).toHaveBeenCalledExactlyOnceWith(ada);
    expect(stale.unsubscribe).not.toHaveBeenCalled();
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(session.saved).toEqual([]);
    expect(localStorage.getItem(ROTATION)).toBe(rotation);
    expect(localStorage.getItem(SIGNED_OUT)).toBe(signedOutRecord);
  });

  it("keeps the rotation for its account when someone else signs in after the list", async () => {
    const f = fixture("granted");
    const [ada, bob] = [7, 8];
    const { stale, renewed } = oldKeySubscription(f);
    const session = serverSession(f, ada);

    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: ada } });
    // Ada's list named the old-key row; Bob signs in before the new subscription is saved.
    f.subscribe.mockImplementationOnce(async () => {
      session.owner = bob;

      return renewed;
    });
    await expect(enablePushNotifications(f.browser, f.api)).resolves.toEqual({
      kind: "failed",
      message: "Someone else signed in on this browser. Reload the page to continue.",
    });
    expect(f.pushSubscriptions).toHaveBeenCalledExactlyOnceWith(ada);
    expect(stale.unsubscribe).toHaveBeenCalledOnce();
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ endpoint: NEW_ENDPOINT, expectedUserId: ada }),
    );
    expect(renewed.unsubscribe).toHaveBeenCalledOnce();
    expect(session.saved).toEqual([]);
    expect(JSON.parse(localStorage.getItem(ROTATION) ?? "null")).toEqual({
      oldId: 1,
      oldEndpoint: ENDPOINT,
    });

    // Ada is back: her refresh replaces her old row, still listed, with a new subscription.
    session.owner = ada;
    f.getSubscription.mockResolvedValue(null);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenLastCalledWith(
      expect.objectContaining({ endpoint: NEW_ENDPOINT, replaceSubscriptionId: 1 }),
    );
    expect(session.saved).toEqual([ada]);
    expect(localStorage.getItem(ROTATION)).toBeNull();
  });

  it("keeps an account's pending rotation through another account's refreshes", async () => {
    const f = fixture("granted");
    const [ada, bob] = [7, 8];
    const { stale, renewed } = oldKeySubscription(f);
    const adaRotation = `smartfire.push.rotation.${ada}`;
    const rotation = JSON.stringify({ oldId: 1, oldEndpoint: ENDPOINT });

    // Row 1, this browser's old-key subscription, is Ada's; Bob has no rows.
    const session = serverSession(f, bob, (owner) =>
      owner === ada ? LIST : { pushSubscriptions: [] },
    );

    // Ada's rotation stopped before it unsubscribed; then Bob signed in here.
    localStorage.setItem(adaRotation, rotation);

    // Bob's tab: his rows lack Ada's row 1, which is no reason to drop her rotation.
    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: bob } });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.pushSubscriptions).toHaveBeenLastCalledWith(bob);
    expect(localStorage.getItem(adaRotation)).toBe(rotation);

    // A tab still showing Ada, under Bob's session: the list is refused and nothing changes.
    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: ada } });
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.pushSubscriptions).toHaveBeenLastCalledWith(ada);
    expect(f.pushPublicKey).not.toHaveBeenCalled();
    expect(stale.unsubscribe).not.toHaveBeenCalled();
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(localStorage.getItem(adaRotation)).toBe(rotation);

    // Ada signs back in: her refresh finishes the rotation, replacing her row 1.
    session.owner = ada;
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(stale.unsubscribe).toHaveBeenCalledOnce();
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({
        endpoint: renewed.endpoint,
        replaceSubscriptionId: 1,
        expectedUserId: ada,
      }),
    );
    expect(session.saved).toEqual([ada]);
    expect(localStorage.getItem(adaRotation)).toBeNull();
  });

  it("keeps a signed-out record from a tab still showing that account under another's session", async () => {
    const f = fixture("granted");
    const [ada, bob] = [7, 8];
    // Ada's sign-out removed her row; this browser kept its subscription.
    const session = serverSession(f, bob, () => ({ pushSubscriptions: [] }));
    const signedOutRecord = JSON.stringify({ userId: ada, endpoint: ENDPOINT });

    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: ada } });
    localStorage.setItem(SIGNED_OUT, signedOutRecord);
    f.getSubscription.mockResolvedValue(f.subscription);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.pushSubscriptions).toHaveBeenCalledExactlyOnceWith(ada);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(f.unsubscribe).not.toHaveBeenCalled();
    expect(localStorage.getItem(SIGNED_OUT)).toBe(signedOutRecord);

    // Ada signs back in: her subscription is saved for her again.
    session.owner = ada;
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ endpoint: ENDPOINT, expectedUserId: ada }),
    );
    expect(session.saved).toEqual([ada]);
    expect(localStorage.getItem(SIGNED_OUT)).toBeNull();
  });

  it("enrolls nobody when another account signs in while the permission prompt is open", async () => {
    const f = fixture("default");
    const [ada, bob] = [7, 8];
    const answered = Promise.withResolvers<NotificationPermission>();
    const session = serverSession(f, ada);

    mutations.setMe({ ...meFixture, user: { ...meFixture.user, id: ada } });
    f.requestPermission.mockReturnValue(answered.promise);

    const enabling = enablePushNotifications(f.browser, f.api);

    // Another tab signs Ada out and Bob in; this tab still shows Ada.
    session.owner = bob;
    answered.resolve("granted");
    await expect(enabling).resolves.toEqual({
      kind: "failed",
      message: "Someone else signed in on this browser. Reload the page to continue.",
    });
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ endpoint: ENDPOINT, expectedUserId: ada }),
    );
    expect(session.saved).toEqual([]);
    // The subscription made for this attempt belongs to no saved row, so it goes.
    expect(f.subscribe).toHaveBeenCalledOnce();
    expect(f.unsubscribe).toHaveBeenCalledOnce();
  });

  it("leaves a subscription the browser already held when the account changed", async () => {
    const f = fixture("granted");
    const session = serverSession(f, 8);

    mutations.setMe(meFixture);
    f.getSubscription.mockResolvedValue(f.subscription);
    expect((await enablePushNotifications(f.browser, f.api)).kind).toBe("failed");
    expect(session.saved).toEqual([]);
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.unsubscribe).not.toHaveBeenCalled();
  });

  it("enables for the same account that started enabling", async () => {
    const f = fixture("default");
    const session = serverSession(f, meFixture.user.id);

    mutations.setMe(meFixture);
    expect((await enablePushNotifications(f.browser, f.api)).kind).toBe("enabled");
    expect(session.saved).toEqual([meFixture.user.id]);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ expectedUserId: meFixture.user.id }),
    );
    expect(f.unsubscribe).not.toHaveBeenCalled();
  });
});

describe("the row this browser was last saved under", () => {
  const ME = meFixture.user.id;
  const ENROLLED = `smartfire.push.enrolled.${ME}`;
  const THEIRS = "smartfire.push.enrolled.999";
  const CHANGED_ENDPOINT = "https://fcm.googleapis.com/fcm/send/changed";
  const OTHER_DEVICE = "https://fcm.googleapis.com/fcm/send/another-device";

  const enrolled = () => localStorage.getItem(ENROLLED);
  const savedAs = (id: number, endpoint: string) => JSON.stringify({ id, endpoint });

  const saveOf = (endpoint: string, replaceSubscriptionId: number): CreatePushSubscription => ({
    endpoint,
    p256dhKey: "p256",
    authKey: "auth",
    deviceClass: "mobile",
    replaceSubscriptionId,
    expectedUserId: ME,
  });

  beforeEach(() => mutations.setMe(meFixture));
  afterEach(() => {
    mutations.reset();
    vi.restoreAllMocks();
    localStorage.clear();
  });

  /** A browser whose subscription a refresh already saved as row 1. */
  async function enrolledFixture() {
    const f = fixture("granted");
    const server = serving(f, [row(1, ENDPOINT)]);

    f.getSubscription.mockResolvedValue(f.subscription);
    await tryRefreshPushSubscription(f.browser, f.api);
    f.createPushSubscription.mockClear();

    return { ...f, server };
  }

  it("remembers the row enabling saved, and the one a refresh confirms", async () => {
    const f = fixture("granted");
    const server = serving(f, []);

    await expect(enablePushNotifications(f.browser, f.api, ME)).resolves.toMatchObject({
      kind: "enabled",
    });
    expect(enrolled()).toBe(savedAs(1, ENDPOINT));

    localStorage.clear();
    f.getSubscription.mockResolvedValue(f.subscription);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(enrolled()).toBe(savedAs(1, ENDPOINT));
    expect(server.rows()).toEqual([row(1, ENDPOINT)]);
  });

  it("remembers the row saved again for the person who signed out here and came back", async () => {
    const f = fixture("granted");
    const server = serving(f, []);
    const signedOut = JSON.stringify({ userId: ME, endpoint: ENDPOINT });

    localStorage.setItem("smartfire.push.signedOut", signedOut);
    f.getSubscription.mockResolvedValue(f.subscription);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(server.rows()).toEqual([row(1, ENDPOINT)]);
    expect(enrolled()).toBe(savedAs(1, ENDPOINT));
  });

  it("saves a subscription the browser changed with no window open in place of the row it had", async () => {
    const f = fixture("granted");
    const server = serving(f, [row(1, ENDPOINT), row(2, OTHER_DEVICE)]);

    f.getSubscription.mockResolvedValue(f.subscription);
    await tryRefreshPushSubscription(f.browser, f.api);

    // Overnight the browser swapped its subscription, and no page was open to hear of it.
    f.getSubscription.mockResolvedValue(subscriptionTo(f, CHANGED_ENDPOINT));
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);

    expect(f.createPushSubscription).toHaveBeenLastCalledWith(saveOf(CHANGED_ENDPOINT, 1));
    expect(server.rows()).toEqual([row(2, OTHER_DEVICE), row(3, CHANGED_ENDPOINT)]);
    expect(enrolled()).toBe(savedAs(3, CHANGED_ENDPOINT));
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.unsubscribe).not.toHaveBeenCalled();

    // From then on a refresh renews the row it became.
    await tryRefreshPushSubscription(f.browser, f.api);
    expect(f.createPushSubscription).toHaveBeenLastCalledWith(saveOf(CHANGED_ENDPOINT, 3));
    expect(server.rows()).toEqual([row(2, OTHER_DEVICE), row(3, CHANGED_ENDPOINT)]);
  });

  it("leaves a device removed from another one removed, and forgets its row", async () => {
    const f = await enrolledFixture();

    f.server.clear();
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(enrolled()).toBeNull();

    // A subscription the browser changes later doesn't bring the device back either.
    f.getSubscription.mockResolvedValue(subscriptionTo(f, CHANGED_ENDPOINT));
    await expect(tryRefreshPushSubscription(f.browser, f.api, [ENDPOINT])).resolves.toBe(true);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.server.rows()).toEqual([]);
  });

  it("leaves it removed when the browser changed the subscription since", async () => {
    const f = await enrolledFixture();

    f.server.clear();
    f.getSubscription.mockResolvedValue(subscriptionTo(f, CHANGED_ENDPOINT));
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(enrolled()).toBeNull();
  });

  it("leaves it removed when the removal lands as the changed subscription saves", async () => {
    const f = await enrolledFixture();

    f.getSubscription.mockResolvedValue(subscriptionTo(f, CHANGED_ENDPOINT));
    f.createPushSubscription.mockRejectedValueOnce(new ActionError("NotFound", "Not found"));
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(saveOf(CHANGED_ENDPOINT, 1));
    expect(enrolled()).toBeNull();
  });

  it("subscribes again when the browser dropped its subscription, in place of the row still pushed to", async () => {
    const f = await enrolledFixture();

    f.getSubscription.mockResolvedValue(null);
    f.subscribe.mockResolvedValue(subscriptionTo(f, CHANGED_ENDPOINT));
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);

    expect(f.subscribe).toHaveBeenCalledExactlyOnceWith({
      userVisibleOnly: true,
      applicationServerKey: applicationServerKey(PUBLIC_KEY),
    });
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(saveOf(CHANGED_ENDPOINT, 1));
    expect(f.server.rows()).toEqual([row(2, CHANGED_ENDPOINT)]);
    expect(enrolled()).toBe(savedAs(2, CHANGED_ENDPOINT));
    expect(f.requestPermission).not.toHaveBeenCalled();
  });

  it("doesn't subscribe again for a device removed from another one", async () => {
    const f = await enrolledFixture();

    f.server.clear();
    f.getSubscription.mockResolvedValue(null);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(enrolled()).toBeNull();
  });

  it.each(["default", "denied"] as const)(
    "doesn't subscribe again with %s permission",
    async (permission) => {
      const f = await enrolledFixture();
      const browser = { ...f.browser, permission: () => permission };

      f.getSubscription.mockResolvedValue(null);
      await expect(tryRefreshPushSubscription(browser, f.api)).resolves.toBe(true);
      expect(f.subscribe).not.toHaveBeenCalled();
      expect(f.requestPermission).not.toHaveBeenCalled();
    },
  );

  it("doesn't subscribe again while the server has no key to subscribe with", async () => {
    const f = await enrolledFixture();
    const api = { ...f.api, pushPublicKey: async () => ({ publicKey: null }) };

    f.getSubscription.mockResolvedValue(null);
    await expect(tryRefreshPushSubscription(f.browser, api)).resolves.toBe(true);
    expect(f.subscribe).not.toHaveBeenCalled();
    expect(enrolled()).toBe(savedAs(1, ENDPOINT));
  });

  it("tries again when the browser couldn't subscribe, or the new subscription didn't save", async () => {
    const f = await enrolledFixture();
    const renewed = subscriptionTo(f, CHANGED_ENDPOINT);

    f.getSubscription.mockResolvedValue(null);
    f.subscribe.mockRejectedValueOnce(new Error("no active worker"));
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(false);
    expect(enrolled()).toBe(savedAs(1, ENDPOINT));

    f.subscribe.mockResolvedValue(renewed);
    f.createPushSubscription.mockRejectedValueOnce(new ActionError("NetworkError", "Offline"));
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(false);
    expect(enrolled()).toBe(savedAs(1, ENDPOINT));

    // The browser holds the new one now: it still takes the remembered row.
    f.getSubscription.mockResolvedValue(renewed);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.subscribe).toHaveBeenCalledTimes(2);
    expect(f.server.rows()).toEqual([row(2, CHANGED_ENDPOINT)]);
    expect(enrolled()).toBe(savedAs(2, CHANGED_ENDPOINT));
  });

  it.each([
    ["the first, whose save failed", ENDPOINT],
    ["the second, saved before the browser changed it again", OTHER_DEVICE],
  ])("saves the last of a chain of changes in place of %s", async (_whichever, savedUnder) => {
    const f = fixture("granted");
    const server = serving(f, [row(4, savedUnder)]);

    f.getSubscription.mockResolvedValue(subscriptionTo(f, CHANGED_ENDPOINT));
    await expect(
      tryRefreshPushSubscription(f.browser, f.api, [ENDPOINT, OTHER_DEVICE]),
    ).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(saveOf(CHANGED_ENDPOINT, 4));
    expect(server.rows()).toEqual([row(5, CHANGED_ENDPOINT)]);
    expect(enrolled()).toBe(savedAs(5, CHANGED_ENDPOINT));
  });

  it.each([
    ["that can't be read", "{oops"],
    ["of another shape", JSON.stringify({ id: "1", endpoint: ENDPOINT })],
    ["whose row is now another subscription's", savedAs(1, OTHER_DEVICE)],
  ])("drops a record %s, saving nothing", async (_what, record) => {
    const f = fixture("granted");

    localStorage.setItem(ENROLLED, record);
    f.getSubscription.mockResolvedValue(subscriptionTo(f, CHANGED_ENDPOINT));
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(localStorage.getItem(ENROLLED)).toBeNull();
  });

  it("forgets what another account saved here once this one is signed in", async () => {
    const f = fixture("granted");

    localStorage.setItem(THEIRS, savedAs(8, ENDPOINT));
    serving(f, [row(1, ENDPOINT)]);
    f.getSubscription.mockResolvedValue(f.subscription);
    await tryRefreshPushSubscription(f.browser, f.api);
    expect(localStorage.getItem(THEIRS)).toBeNull();
    expect(enrolled()).toBe(savedAs(1, ENDPOINT));

    localStorage.setItem(THEIRS, savedAs(8, ENDPOINT));
    await enablePushNotifications(f.browser, f.api, ME);
    expect(localStorage.getItem(THEIRS)).toBeNull();
    expect(enrolled()).toBe(savedAs(1, ENDPOINT));
  });

  it("changes nothing from a tab still showing an account after someone else signed in", async () => {
    const f = fixture("granted");
    const record = savedAs(1, ENDPOINT);
    const conflict = new ActionError("Conflict", "Signed in as someone else.");

    localStorage.setItem(ENROLLED, record);
    localStorage.setItem(THEIRS, record);
    f.getSubscription.mockResolvedValue(subscriptionTo(f, CHANGED_ENDPOINT));
    f.pushSubscriptions.mockRejectedValueOnce(conflict);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).not.toHaveBeenCalled();
    expect(localStorage.getItem(ENROLLED)).toBe(record);
    expect(localStorage.getItem(THEIRS)).toBe(record);

    // They signed in between the list and the save: the row is still this account's to replace.
    f.createPushSubscription.mockRejectedValueOnce(conflict);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(false);
    expect(localStorage.getItem(ENROLLED)).toBe(record);
  });

  it("forgets the row of a device removed in settings, and no other", async () => {
    const f = fixture("granted");
    const record = savedAs(1, ENDPOINT);

    localStorage.setItem(ENROLLED, record);
    await unsubscribePushEndpoint(OTHER_DEVICE, f.browser);
    expect(localStorage.getItem(ENROLLED)).toBe(record);

    await unsubscribePushEndpoint(ENDPOINT, f.browser);
    expect(localStorage.getItem(ENROLLED)).toBeNull();
  });

  it("repairs nothing, and breaks nothing, where storage is out of reach", async () => {
    const f = fixture("granted");
    const server = serving(f, [row(1, ENDPOINT)]);

    vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new DOMException("blocked", "SecurityError");
    });
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("blocked", "SecurityError");
    });
    vi.spyOn(Storage.prototype, "key").mockImplementation(() => {
      throw new DOMException("blocked", "SecurityError");
    });

    f.getSubscription.mockResolvedValue(f.subscription);
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    expect(f.createPushSubscription).toHaveBeenCalledExactlyOnceWith(saveOf(ENDPOINT, 1));

    f.getSubscription.mockResolvedValue(subscriptionTo(f, CHANGED_ENDPOINT));
    await expect(tryRefreshPushSubscription(f.browser, f.api)).resolves.toBe(true);
    await unsubscribePushEndpoint(OTHER_DEVICE, f.browser);
    expect(f.createPushSubscription).toHaveBeenCalledOnce();
    expect(server.rows()).toEqual([row(1, ENDPOINT)]);
  });
});

describe("the push enrollment lock", () => {
  it("takes the shared Web Lock when the browser has one", async () => {
    const names: string[] = [];

    const locks = {
      request: <T>(name: string, callback: () => Promise<T>) => {
        names.push(name);

        return callback();
      },
    };

    await expect(withPushLock(async () => 1, locks)).resolves.toBe(1);
    expect(names).toEqual([PUSH_ENROLLMENT_LOCK]);
  });

  it("runs one change at a time within the tab otherwise, past a failed one", async () => {
    const events: string[] = [];
    const first = Promise.withResolvers<void>();

    const one = withPushLock(async () => {
      events.push("one:start");
      await first.promise;
      events.push("one:end");
      throw new Error("failed");
    }, null);

    const two = withPushLock(async () => {
      events.push("two");
    }, null);

    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(events).toEqual(["one:start"]);
    first.resolve();
    await expect(one).rejects.toThrow("failed");
    await two;
    expect(events).toEqual(["one:start", "one:end", "two"]);
  });
});

describe("the push enrollment lock where the browser refuses Web Locks", () => {
  it("uses the in-tab queue when the request throws or rejects before running the change", async () => {
    const throwing = {
      request: <T>(_name: string, _callback: () => Promise<T>): Promise<T> => {
        throw new DOMException("opaque origin", "SecurityError");
      },
    };

    const rejecting = {
      request: <T>(_name: string, _callback: () => Promise<T>): Promise<T> =>
        Promise.reject(new DOMException("not fully active", "InvalidStateError")),
    };

    await expect(withPushLock(async () => "thrown", throwing)).resolves.toBe("thrown");
    await expect(withPushLock(async () => "rejected", rejecting)).resolves.toBe("rejected");
  });

  it("rejects with the change's own failure and runs it once", async () => {
    const task = vi.fn(async () => {
      throw new Error("save failed");
    });

    const locks = {
      request: <T>(_name: string, callback: () => Promise<T>) => callback(),
    };

    await expect(withPushLock(task, locks)).rejects.toThrow("save failed");
    expect(task).toHaveBeenCalledOnce();
  });
});

describe("keeping a long-lived app's push subscription fresh", () => {
  class Page extends EventTarget {
    visibilityState: DocumentVisibilityState = "visible";

    show(state: DocumentVisibilityState) {
      this.visibilityState = state;
      this.dispatchEvent(new Event("visibilitychange"));
    }
  }

  /** Lets the refresh's promise chain settle. */
  const settled = () => new Promise((resolve) => setTimeout(resolve, 0));

  it("refreshes at start, then when shown again at most once per interval", async () => {
    const page = new Page();
    let now = 1_000;
    const refresh = vi.fn(async () => true);
    const stop = keepPushSubscriptionFresh(page, () => now, refresh);

    await settled();
    expect(refresh).toHaveBeenCalledTimes(1);
    now += PUSH_REFRESH_INTERVAL_MS - 1;
    page.show("visible");
    expect(refresh).toHaveBeenCalledTimes(1);
    now += 1;
    page.show("hidden");
    expect(refresh).toHaveBeenCalledTimes(1);
    page.show("visible");
    await settled();
    expect(refresh).toHaveBeenCalledTimes(2);
    page.show("visible");
    expect(refresh).toHaveBeenCalledTimes(2);
    now += PUSH_REFRESH_INTERVAL_MS;
    stop();
    page.show("visible");
    expect(refresh).toHaveBeenCalledTimes(2);
    expect(PUSH_REFRESH_INTERVAL_MS).toBe(600_000);
  });

  it("tries a failed refresh again the next time the page is shown", async () => {
    const page = new Page();
    const results = [false, true];
    const refresh = vi.fn(async () => results.shift() ?? true);

    const failing = vi.fn(async (): Promise<boolean> => {
      throw new Error("offline");
    });

    keepPushSubscriptionFresh(page, () => 1_000, refresh);
    await settled();
    page.show("visible");
    await settled();
    expect(refresh).toHaveBeenCalledTimes(2);
    page.show("visible");
    await settled();
    expect(refresh).toHaveBeenCalledTimes(2);

    keepPushSubscriptionFresh(page, () => 1_000, failing);
    await settled();
    page.show("visible");
    await settled();
    expect(failing).toHaveBeenCalledTimes(2);
  });

  it("never runs two refreshes at once", async () => {
    const page = new Page();
    let finish: (finished: boolean) => void = () => undefined;

    const refresh = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          finish = resolve;
        }),
    );

    keepPushSubscriptionFresh(page, () => 1_000, refresh);
    await settled();
    page.show("visible");
    page.show("visible");
    expect(refresh).toHaveBeenCalledTimes(1);
    finish(false);
    await settled();
    page.show("visible");
    await settled();
    expect(refresh).toHaveBeenCalledTimes(2);
  });

  describe("beyond the page being shown", () => {
    const CHANGED = "push-subscription-changed";

    beforeEach(() => {
      vi.useFakeTimers({ now: 1_000 });
    });

    afterEach(() => {
      vi.useRealTimers();
      mutations.reset();
    });

    /** The browser and sync moments a refresh listens for. */
    function moments() {
      const view = new EventTarget();
      const worker = new EventTarget();
      const stopReconnect = vi.fn<() => void>();
      let reconnected: () => void = () => undefined;

      return {
        view,
        worker,
        stopReconnect,
        reconnect: () => reconnected(),
        says: (data: { readonly type: string; readonly oldEndpoint?: string | null }) =>
          worker.dispatchEvent(new MessageEvent("message", { data })),
        sources: {
          view,
          worker,
          onReconnect: (listener: () => void) => {
            reconnected = listener;

            return stopReconnect;
          },
        },
      };
    }

    const flushed = () => vi.advanceTimersByTimeAsync(0);

    it("refreshes when the browser is back online, the worker changes or sync reconnects, at most once per interval", async () => {
      const page = new Page();
      const m = moments();
      const refresh = vi.fn(async (_replaced: readonly string[]) => true);
      const stop = keepPushSubscriptionFresh(page, Date.now, refresh, m.sources);

      page.visibilityState = "hidden";
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(1);

      m.view.dispatchEvent(new Event("online"));
      m.worker.dispatchEvent(new Event("controllerchange"));
      m.reconnect();
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(1);

      vi.setSystemTime(Date.now() + PUSH_REFRESH_INTERVAL_MS);
      m.view.dispatchEvent(new Event("online"));
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(2);

      vi.setSystemTime(Date.now() + PUSH_REFRESH_INTERVAL_MS);
      m.worker.dispatchEvent(new Event("controllerchange"));
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(3);

      vi.setSystemTime(Date.now() + PUSH_REFRESH_INTERVAL_MS);
      m.reconnect();
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(4);
      expect(refresh).toHaveBeenLastCalledWith([]);

      stop();
    });

    it("refreshes at once when the worker says the subscription changed, naming the one replaced", async () => {
      const page = new Page();
      const m = moments();
      const refresh = vi.fn(async (_replaced: readonly string[]) => true);
      const stop = keepPushSubscriptionFresh(page, Date.now, refresh, m.sources);

      await flushed();
      m.says({ type: "badge-pushed" });
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(1);

      m.says({ type: CHANGED, oldEndpoint: "https://push.test/old" });
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(2);
      expect(refresh).toHaveBeenLastCalledWith(["https://push.test/old"]);

      // Saved: a later refresh has nothing left to replace.
      m.says({ type: CHANGED, oldEndpoint: null });
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(3);
      expect(refresh).toHaveBeenLastCalledWith([]);

      stop();
    });

    it("keeps a change that arrives mid-refresh, or whose save failed, until one finishes", async () => {
      const page = new Page();
      const m = moments();
      const finishes: ((finished: boolean) => void)[] = [];

      const refresh = vi.fn(
        (_replaced: readonly string[]) =>
          new Promise<boolean>((resolve) => {
            finishes.push(resolve);
          }),
      );

      const stop = keepPushSubscriptionFresh(page, Date.now, refresh, m.sources);

      await flushed();
      m.says({ type: CHANGED, oldEndpoint: "https://push.test/old" });
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(1);

      finishes[0]?.(true);
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(2);
      expect(refresh).toHaveBeenLastCalledWith(["https://push.test/old"]);

      finishes[1]?.(false);
      await flushed();
      page.show("visible");
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(3);
      expect(refresh).toHaveBeenLastCalledWith(["https://push.test/old"]);

      finishes[2]?.(true);
      await flushed();
      vi.setSystemTime(Date.now() + PUSH_REFRESH_INTERVAL_MS);
      page.show("visible");
      await flushed();
      expect(refresh).toHaveBeenLastCalledWith([]);

      stop();
    });

    it("refreshes a page left open and visible every interval, and never a hidden one", async () => {
      const page = new Page();
      const m = moments();
      const refresh = vi.fn(async (_replaced: readonly string[]) => true);
      const stop = keepPushSubscriptionFresh(page, Date.now, refresh, m.sources);

      await flushed();
      await vi.advanceTimersByTimeAsync(PUSH_REFRESH_INTERVAL_MS);
      expect(refresh).toHaveBeenCalledTimes(2);

      await vi.advanceTimersByTimeAsync(PUSH_REFRESH_INTERVAL_MS);
      expect(refresh).toHaveBeenCalledTimes(3);

      page.visibilityState = "hidden";
      await vi.advanceTimersByTimeAsync(PUSH_REFRESH_INTERVAL_MS * 3);
      expect(refresh).toHaveBeenCalledTimes(3);

      stop();
    });

    it("names every endpoint replaced since the last save when the browser changes it again mid-refresh", async () => {
      const page = new Page();
      const m = moments();
      const finishes: ((finished: boolean) => void)[] = [];

      const refresh = vi.fn(
        (_replaced: readonly string[]) =>
          new Promise<boolean>((resolve) => {
            finishes.push(resolve);
          }),
      );

      const stop = keepPushSubscriptionFresh(page, Date.now, refresh, m.sources);

      await flushed();
      finishes[0]?.(true);
      await flushed();
      m.says({ type: CHANGED, oldEndpoint: "https://push.test/first" });
      await flushed();
      expect(refresh).toHaveBeenLastCalledWith(["https://push.test/first"]);

      // Changed again before that save answered: the row may be under either by now.
      m.says({ type: CHANGED, oldEndpoint: "https://push.test/second" });
      m.says({ type: CHANGED, oldEndpoint: "https://push.test/second" });
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(2);

      finishes[1]?.(true);
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(3);
      expect(refresh).toHaveBeenLastCalledWith([
        "https://push.test/first",
        "https://push.test/second",
      ]);

      finishes[2]?.(true);
      await flushed();
      vi.setSystemTime(Date.now() + PUSH_REFRESH_INTERVAL_MS);
      page.show("visible");
      await flushed();
      expect(refresh).toHaveBeenLastCalledWith([]);

      stop();
    });

    it("saves the last of two quick changes in place of the row the first one made", async () => {
      const SECOND = "https://push.test/second";
      const THIRD = "https://push.test/third";
      const page = new Page();
      const m = moments();
      const f = fixture("granted");
      const server = serving(f, [row(1, ENDPOINT)]);
      const save = f.createPushSubscription.getMockImplementation();
      let answer: () => void = () => undefined;

      mutations.setMe(meFixture);
      f.getSubscription.mockResolvedValue(f.subscription);

      const stop = keepPushSubscriptionFresh(
        page,
        Date.now,
        (replaced) => tryRefreshPushSubscription(f.browser, f.api, replaced),
        m.sources,
      );

      await flushed();

      // The browser swaps the subscription, and again while the first swap is still saving.
      f.createPushSubscription.mockImplementationOnce(async (body) => {
        await new Promise<void>((resolve) => {
          answer = resolve;
        });

        return (await save?.(body)) ?? LIST;
      });
      f.getSubscription.mockResolvedValue(subscriptionTo(f, SECOND));
      m.says({ type: CHANGED, oldEndpoint: ENDPOINT });
      await flushed();
      f.getSubscription.mockResolvedValue(subscriptionTo(f, THIRD));
      m.says({ type: CHANGED, oldEndpoint: SECOND });
      answer();
      await flushed();

      expect(f.createPushSubscription).toHaveBeenLastCalledWith(
        expect.objectContaining({ endpoint: THIRD, replaceSubscriptionId: 2 }),
      );
      expect(server.rows()).toEqual([row(3, THIRD)]);

      stop();
      localStorage.clear();
    });

    it("waits a whole interval after a refresh something else caused", async () => {
      const page = new Page();
      const m = moments();
      const refresh = vi.fn(async (_replaced: readonly string[]) => true);
      const stop = keepPushSubscriptionFresh(page, Date.now, refresh, m.sources);

      await flushed();
      await vi.advanceTimersByTimeAsync(PUSH_REFRESH_INTERVAL_MS - 1_000);
      m.says({ type: CHANGED, oldEndpoint: null });
      await flushed();
      expect(refresh).toHaveBeenCalledTimes(2);

      // An interval after the first refresh, and a second after the one just done.
      await vi.advanceTimersByTimeAsync(1_000);
      expect(refresh).toHaveBeenCalledTimes(2);

      await vi.advanceTimersByTimeAsync(PUSH_REFRESH_INTERVAL_MS - 1_001);
      expect(refresh).toHaveBeenCalledTimes(2);
      await vi.advanceTimersByTimeAsync(1);
      expect(refresh).toHaveBeenCalledTimes(3);

      stop();
    });

    it("refreshes a visible page an interval after each refresh finished, however long it took", async () => {
      const TOOK_MS = 5_000;
      const page = new Page();
      const m = moments();

      const refresh = vi.fn(
        (_replaced: readonly string[]) =>
          new Promise<boolean>((resolve) => {
            setTimeout(() => resolve(true), TOOK_MS);
          }),
      );

      const stop = keepPushSubscriptionFresh(page, Date.now, refresh, m.sources);

      await vi.advanceTimersByTimeAsync(TOOK_MS + PUSH_REFRESH_INTERVAL_MS - 1);
      expect(refresh).toHaveBeenCalledTimes(1);
      await vi.advanceTimersByTimeAsync(1);
      expect(refresh).toHaveBeenCalledTimes(2);

      await vi.advanceTimersByTimeAsync(TOOK_MS + PUSH_REFRESH_INTERVAL_MS);
      expect(refresh).toHaveBeenCalledTimes(3);

      stop();
    });

    it("tries a failing refresh again every interval while the page is visible, on one timer", async () => {
      const page = new Page();
      const m = moments();
      const refresh = vi.fn(async (_replaced: readonly string[]) => false);
      const stop = keepPushSubscriptionFresh(page, Date.now, refresh, m.sources);

      await flushed();
      await vi.advanceTimersByTimeAsync(PUSH_REFRESH_INTERVAL_MS * 2);
      expect(refresh).toHaveBeenCalledTimes(3);
      expect(vi.getTimerCount()).toBe(1);

      page.visibilityState = "hidden";
      await vi.advanceTimersByTimeAsync(PUSH_REFRESH_INTERVAL_MS * 2);
      expect(refresh).toHaveBeenCalledTimes(3);
      expect(vi.getTimerCount()).toBe(1);

      stop();
    });

    it("stops listening to all of it", async () => {
      const page = new Page();
      const m = moments();
      const refresh = vi.fn(async (_replaced: readonly string[]) => true);
      const stop = keepPushSubscriptionFresh(page, Date.now, refresh, m.sources);

      await flushed();
      stop();
      vi.setSystemTime(Date.now() + PUSH_REFRESH_INTERVAL_MS);
      m.view.dispatchEvent(new Event("online"));
      m.worker.dispatchEvent(new Event("controllerchange"));
      m.says({ type: CHANGED, oldEndpoint: "https://push.test/old" });
      page.show("visible");
      await vi.advanceTimersByTimeAsync(PUSH_REFRESH_INTERVAL_MS * 2);

      expect(refresh).toHaveBeenCalledTimes(1);
      expect(m.stopReconnect).toHaveBeenCalledOnce();
      expect(vi.getTimerCount()).toBe(0);
    });

    it("hears sync come back from a dropped connection, not its first connection", () => {
      const reconnected = vi.fn<() => void>();
      const stop = onSyncReconnect(reconnected);

      mutations.setConnection("online");
      expect(reconnected).not.toHaveBeenCalled();

      mutations.setConnection("reconnecting");
      mutations.setConnection("online");
      expect(reconnected).toHaveBeenCalledTimes(1);

      mutations.setConnection("offline");
      mutations.setConnection("online");
      expect(reconnected).toHaveBeenCalledTimes(2);

      stop();
      mutations.setConnection("reconnecting");
      mutations.setConnection("online");
      expect(reconnected).toHaveBeenCalledTimes(2);
    });
  });
});
