/**
 * A browser holding a push subscription, as `pushBrowser()` finds it: `Notification`,
 * `PushManager` and a root service worker registration whose subscription is `endpoint`.
 * Defined on the real globals (not `vi.stubGlobal`, whose unstubbing would also take back the
 * mock network's `fetch`); `restore` removes them.
 */
import { vi } from "vitest";

export interface FakePushBrowser {
  readonly endpoint: string;
  /** Whether the browser still holds the subscription. */
  subscribed(): boolean;
  readonly unsubscribe: ReturnType<typeof vi.fn<() => Promise<boolean>>>;
  restore(): void;
}

export function installFakePushBrowser(
  endpoint = "https://fcm.googleapis.com/fcm/send/this-browser",
): FakePushBrowser {
  let held = true;

  const unsubscribe = vi.fn(async () => {
    held = false;

    return true;
  });

  const subscription = {
    endpoint,
    toJSON: () => ({ endpoint, keys: { p256dh: "p256", auth: "auth" } }),
    unsubscribe,
  };

  const registration = {
    scope: `${window.location.origin}/`,
    active: null,
    installing: null,
    waiting: null,
    pushManager: {
      getSubscription: async () => (held ? subscription : null),
      subscribe: async () => {
        held = true;

        return subscription;
      },
    },
  };

  Object.defineProperty(window, "Notification", {
    value: { permission: "granted" },
    configurable: true,
  });
  Object.defineProperty(window, "PushManager", { value: class {}, configurable: true });
  Object.defineProperty(navigator, "serviceWorker", {
    value: { getRegistration: async () => registration, register: async () => registration },
    configurable: true,
  });

  return {
    endpoint,
    subscribed: () => held,
    unsubscribe,
    restore: () => {
      Reflect.deleteProperty(window, "Notification");
      Reflect.deleteProperty(window, "PushManager");
      Reflect.deleteProperty(navigator, "serviceWorker");
    },
  };
}
