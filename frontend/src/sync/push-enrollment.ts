import type { CreatePushSubscription } from "../gen/CreatePushSubscription.ts";
import type { DeviceClass } from "../gen/DeviceClass.ts";
import type { PushPublicKey } from "../gen/PushPublicKey.ts";
import type { PushSubscriptionList } from "../gen/PushSubscriptionList.ts";
import { browserDeviceClass } from "../lib/device-class.ts";
import { store } from "../store/store.ts";
import { settings } from "./settings.ts";

export type PushPermission = NotificationPermission | "unsupported";

export type PushEnrollmentOutcome =
  | { readonly kind: "enabled"; readonly list: PushSubscriptionList; readonly endpoint: string }
  | { readonly kind: "denied"; readonly permission: "denied" | "default" }
  | { readonly kind: "unsupported" }
  | { readonly kind: "failed"; readonly message: string };

type Worker = Pick<
  ServiceWorker,
  "state" | "scriptURL" | "addEventListener" | "removeEventListener"
>;

type Subscription = Pick<PushSubscription, "endpoint" | "toJSON" | "unsubscribe"> & {
  readonly options?: Pick<PushSubscriptionOptions, "applicationServerKey">;
};

/** Service worker install fetches the whole SPA precache, which takes a while on a phone. */
export const WORKER_ACTIVATION_TIMEOUT_MS = 30_000;

/** The browser boundary, narrowed so tests need fake only the APIs browsers implement. */
export interface PushRegistration {
  readonly scope: string;
  readonly active: Worker | null;
  readonly installing: Worker | null;
  readonly waiting: Worker | null;
  readonly pushManager: {
    getSubscription(): Promise<Subscription | null>;
    subscribe(options: PushSubscriptionOptionsInit): Promise<Subscription>;
  };
}

export interface PushBrowser {
  readonly origin: string;
  readonly workerUrl: string;
  readonly deviceClass: DeviceClass;
  permission(): NotificationPermission;
  requestPermission(): Promise<NotificationPermission>;
  register(): Promise<PushRegistration>;
  currentRegistration(): Promise<PushRegistration | undefined>;
}

export interface PushEnrollmentApi {
  pushPublicKey(): Promise<PushPublicKey>;
  createPushSubscription(body: CreatePushSubscription): Promise<PushSubscriptionList>;
}

/** A null boot URL selects the classic UI's worker; an explicit click can install it too. */
export function pushBrowser(): PushBrowser | null {
  if (
    !("Notification" in window) ||
    !("PushManager" in window) ||
    !("serviceWorker" in navigator)
  ) {
    return null;
  }

  const workerUrl = store.getState().boot?.serviceWorkerUrl ?? "/service-worker.js";

  return {
    origin: window.location.origin,
    workerUrl,
    deviceClass: browserDeviceClass(),
    permission: () => Notification.permission,
    requestPermission: () => Notification.requestPermission(),
    register: () =>
      navigator.serviceWorker.register(workerUrl, { scope: "/", updateViaCache: "none" }),
    currentRegistration: () => navigator.serviceWorker.getRegistration("/"),
  };
}

/** This browser's push state as the browser alone knows it (not whether the server saved it). */
export interface BrowserPush {
  readonly permission: PushPermission;
  readonly subscribed: boolean;
  /** The browser subscription's endpoint, to match against the server's saved devices. */
  readonly endpoint: string | null;
}

/** Read the browser's state without registering anything or asking for permission. */
export async function inspectPush(browser = pushBrowser()): Promise<BrowserPush> {
  if (browser === null) return { permission: "unsupported", subscribed: false, endpoint: null };

  const permission = browser.permission();
  const registration = await browser.currentRegistration();
  const subscription = (await registration?.pushManager.getSubscription()) ?? null;

  return {
    permission,
    subscribed: subscription !== null,
    endpoint: subscription?.endpoint ?? null,
  };
}

/** Base64url VAPID public keys are passed as bytes, including on Safari. */
export function applicationServerKey(encoded: string): Uint8Array<ArrayBuffer> {
  const base64 = encoded.replaceAll("-", "+").replaceAll("_", "/");
  const binary = atob(base64.padEnd(Math.ceil(base64.length / 4) * 4, "="));
  const bytes = new Uint8Array(binary.length);

  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index);
  }

  // VAPID uses an uncompressed P-256 point: a 0x04 prefix and two 32-byte coordinates.
  if (bytes.length !== 65 || bytes[0] !== 4) throw new Error("The push public key is invalid.");

  return bytes;
}

async function selectedWorker(registration: PushRegistration, browser: PushBrowser): Promise<void> {
  const script = new URL(browser.workerUrl, browser.origin).href;

  const selected = () =>
    registration.active?.scriptURL === script && registration.active.state === "activated";

  if (registration.scope !== new URL("/", browser.origin).href) {
    throw new Error("The push worker does not have the root scope.");
  }

  if (selected()) return;

  /** The newest live worker running the selected script. */
  const candidate = () =>
    [registration.installing, registration.waiting, registration.active].find(
      (worker) => worker != null && worker.scriptURL === script && worker.state !== "redundant",
    ) ?? null;

  const first = registration.installing ?? registration.waiting ?? registration.active;

  if (first === null || first.scriptURL !== script) {
    throw new Error("The selected push worker is unavailable.");
  }

  await new Promise<void>((resolve, reject) => {
    let worker: Worker = first;

    const finish = (error: Error | null) => {
      clearTimeout(timeout);
      worker.removeEventListener("statechange", changed);

      if (error === null) resolve();
      else reject(error);
    };

    const changed = () => {
      if (selected()) {
        finish(null);
      } else if (worker.state === "redundant") {
        // A newer install of the same script (a deploy mid-enrollment) supersedes this one.
        const next = candidate();

        if (next === null) {
          finish(new Error("The push worker failed to install."));
        } else {
          worker.removeEventListener("statechange", changed);
          worker = next;
          worker.addEventListener("statechange", changed);
          changed();
        }
      }
    };

    const timeout = setTimeout(
      () => finish(new Error("The push worker did not activate.")),
      WORKER_ACTIVATION_TIMEOUT_MS,
    );

    worker.addEventListener("statechange", changed);
    changed();
  });
}

/** Whether `subscription` was made for `key`; unknown (no options) counts as the same. */
function subscribedWithKey(subscription: Subscription, key: Uint8Array): boolean {
  const current = subscription.options?.applicationServerKey;

  if (current == null) return true;

  const bytes = new Uint8Array(current);

  return bytes.length === key.length && bytes.every((byte, index) => byte === key[index]);
}

async function savePushSubscription(
  subscription: Subscription,
  deviceClass: DeviceClass,
  api: PushEnrollmentApi,
): Promise<PushSubscriptionList> {
  const json = subscription.toJSON();
  const p256dhKey = json.keys?.p256dh;
  const authKey = json.keys?.auth;

  if (p256dhKey === undefined || authKey === undefined) {
    throw new Error("The browser did not provide push encryption keys.");
  }

  return api.createPushSubscription({
    endpoint: subscription.endpoint,
    p256dhKey,
    authKey,
    deviceClass,
  });
}

export async function tryRefreshPushSubscription(
  browser = pushBrowser(),
  api: PushEnrollmentApi = settings,
): Promise<void> {
  if (store.getState().me === null || browser === null || browser.permission() !== "granted")
    return;

  try {
    const registration = await browser.currentRegistration();
    const subscription = await registration?.pushManager.getSubscription();

    if (subscription != null) await savePushSubscription(subscription, browser.deviceClass, api);
  } catch {
    return;
  }
}

/** How often showing the tab again may re-save its push subscription. */
export const PUSH_REFRESH_INTERVAL_MS = 10 * 60_000;

/** The page events `keepPushSubscriptionFresh` listens to. */
export type VisibilitySource = Pick<
  Document,
  "visibilityState" | "addEventListener" | "removeEventListener"
>;

/**
 * Re-saves the push subscription now and whenever the page is shown again, at most once per
 * `PUSH_REFRESH_INTERVAL_MS`, so an installed phone app that stays in memory for days still
 * reports a subscription the browser rotated. Returns a function that stops listening.
 */
export function keepPushSubscriptionFresh(
  page: VisibilitySource = document,
  now: () => number = Date.now,
  refresh: () => Promise<void> = () => tryRefreshPushSubscription(),
): () => void {
  let refreshedAt = now();

  void refresh();

  const shown = () => {
    if (page.visibilityState !== "visible" || now() - refreshedAt < PUSH_REFRESH_INTERVAL_MS)
      return;

    refreshedAt = now();
    void refresh();
  };

  page.addEventListener("visibilitychange", shown);

  return () => page.removeEventListener("visibilitychange", shown);
}

/**
 * Call directly in the click handler. The permission request runs before the first await,
 * preserving browser user activation; mounting or inspecting state never prompts.
 */
export async function enablePushNotifications(
  browser = pushBrowser(),
  api: PushEnrollmentApi = settings,
): Promise<PushEnrollmentOutcome> {
  if (browser === null) return { kind: "unsupported" };

  try {
    const permission = browser.permission();
    const granted = permission === "default" ? await browser.requestPermission() : permission;

    if (granted !== "granted") return { kind: "denied", permission: granted };

    const { publicKey } = await api.pushPublicKey();

    if (publicKey === null)
      return { kind: "failed", message: "Push notifications are not configured." };

    const key = applicationServerKey(publicKey);
    const registration = await browser.register();

    await selectedWorker(registration, browser);

    let existing = await registration.pushManager.getSubscription();

    // A subscription made for an earlier VAPID key never receives this server's pushes.
    if (existing !== null && !subscribedWithKey(existing, key)) {
      await existing.unsubscribe();
      existing = null;
    }

    const subscription =
      existing ??
      (await registration.pushManager.subscribe({
        userVisibleOnly: true,
        applicationServerKey: key,
      }));

    const list = await savePushSubscription(subscription, browser.deviceClass, api);

    return { kind: "enabled", list, endpoint: subscription.endpoint };
  } catch (error) {
    return {
      kind: "failed",
      message: error instanceof Error ? error.message : "Couldn't enable push notifications.",
    };
  }
}

/** Called after the server removes a device; other browsers' subscriptions stay untouched. */
export async function unsubscribePushEndpoint(
  endpoint: string,
  browser = pushBrowser(),
): Promise<void> {
  if (browser === null) return;

  const registration = await browser.currentRegistration();
  const subscription = (await registration?.pushManager.getSubscription()) ?? null;

  if (subscription?.endpoint === endpoint) await subscription.unsubscribe();
}
