import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { PushSubscriptionList } from "../../gen/PushSubscriptionList.ts";
import type { Settings } from "../../gen/Settings.ts";
import { settings } from "../../sync/settings.ts";
import { DevicesSection } from "./devices-section.tsx";
import { SettingsContext } from "./settings-parts.tsx";

const PUBLIC_KEY =
  "BGsX0fLhLEJH-Lzm5WOkQPJ3A32BLeszoPShOUXYmMKWT-NC4v4af5uO5-tKfA-eFivOM1drMV7Oy7ZAaDe_UfU=";

const ENDPOINT = "https://fcm.googleapis.com/fcm/send/this-browser";

const RENEWED = "https://fcm.googleapis.com/fcm/send/renewed";

/** The account the settings view loaded; the app's store knows nobody in these tests. */
const USER_ID = 7;

// SAFETY: the Devices section reads only the loaded profile's user id.
const LOADED = { profile: { userId: USER_ID } } as Settings;

/** The section inside the settings view, as its route renders it. */
function renderSection() {
  const state = { settings: LOADED, replace: () => undefined, update: () => undefined };

  render(
    <SettingsContext value={state}>
      <DevicesSection />
    </SettingsContext>,
  );
}

/** The server key's bytes, as a browser reports the key a subscription was made for. */
function keyBytes(encoded: string): ArrayBuffer {
  const base64 = encoded.replaceAll("-", "+").replaceAll("_", "/");

  return Uint8Array.from(atob(base64), (char) => char.charCodeAt(0)).buffer;
}

function device(id: number, endpoint: string) {
  return { id, endpoint, browser: "Chrome", version: "144", platform: "Linux" };
}

class Worker extends EventTarget {
  readonly scriptURL = `${window.location.origin}/service-worker.js`;
  readonly state = "activated";
}

function subscription(endpoint: string, key: ArrayBuffer) {
  return {
    endpoint,
    options: { applicationServerKey: key },
    toJSON: () => ({ endpoint, keys: { p256dh: "p256", auth: "auth" } }),
    unsubscribe: vi.fn(async () => true),
  };
}

/** A browser that already granted push and holds a subscription made for `key`. */
function browserSubscribedWith(key: ArrayBuffer) {
  const held = subscription(ENDPOINT, key);
  const renewed = subscription(RENEWED, keyBytes(PUBLIC_KEY));
  const getSubscription = vi.fn(async () => held);
  const subscribe = vi.fn(async () => renewed);

  const registration = {
    scope: `${window.location.origin}/`,
    active: new Worker(),
    installing: null,
    waiting: null,
    pushManager: { getSubscription, subscribe },
  };

  vi.stubGlobal("Notification", {
    permission: "granted",
    requestPermission: async () => "granted",
  });
  vi.stubGlobal("PushManager", class {});
  vi.stubGlobal("navigator", {
    serviceWorker: {
      register: async () => registration,
      getRegistration: async () => registration,
    },
  });

  const saved: PushSubscriptionList = { pushSubscriptions: [device(1, ENDPOINT)] };

  vi.spyOn(settings, "pushPublicKey").mockResolvedValue({ publicKey: PUBLIC_KEY });

  const pushSubscriptions = vi.spyOn(settings, "pushSubscriptions").mockResolvedValue(saved);

  const createPushSubscription = vi
    .spyOn(settings, "createPushSubscription")
    .mockResolvedValue({ pushSubscriptions: [device(1, ENDPOINT), device(2, RENEWED)] });

  const removePushSubscription = vi
    .spyOn(settings, "removePushSubscription")
    .mockResolvedValue({ pushSubscriptions: [device(2, RENEWED)] });

  return { held, subscribe, pushSubscriptions, createPushSubscription, removePushSubscription };
}

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("DevicesSection, this browser", () => {
  it("offers to finish setting up a saved subscription made for an old server key", async () => {
    const f = browserSubscribedWith(new Uint8Array(65).fill(4).buffer);

    renderSection();

    fireEvent.click(await screen.findByRole("button", { name: "Finish setting up" }));

    expect(await screen.findByText("Notifications are on")).toBeTruthy();
    expect(f.held.unsubscribe).toHaveBeenCalledOnce();
    expect(f.subscribe).toHaveBeenCalledOnce();
    // Before the shell knows who is signed in, enabling names the account Settings loaded.
    expect(f.pushSubscriptions).toHaveBeenCalledWith(USER_ID);
    expect(f.createPushSubscription).toHaveBeenCalledWith(
      expect.objectContaining({ endpoint: RENEWED, expectedUserId: USER_ID }),
    );
    await waitFor(() => expect(f.removePushSubscription).toHaveBeenCalledExactlyOnceWith(1));
  });

  it("shows notifications on for a saved subscription made for the current key", async () => {
    const f = browserSubscribedWith(keyBytes(PUBLIC_KEY));

    renderSection();

    expect(await screen.findByText("Notifications are on")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Finish setting up" })).toBeNull();
    expect(f.held.unsubscribe).not.toHaveBeenCalled();
  });

  it("offers to finish setting up a browser removed elsewhere, even one made for an old key", async () => {
    const f = browserSubscribedWith(new Uint8Array(65).fill(4).buffer);

    vi.spyOn(settings, "pushSubscriptions").mockResolvedValue({ pushSubscriptions: [] });
    renderSection();

    expect(await screen.findByText("Notifications aren't set up yet")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Finish setting up" })).toBeTruthy();
    expect(screen.queryByText("Notifications need setting up again")).toBeNull();
    expect(f.createPushSubscription).not.toHaveBeenCalled();
  });
});
