import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HuddleRing } from "../../gen/HuddleRing.ts";
import { huddles } from "../../sync/huddles.ts";
import { incomingCalls, notifyMissedCall, setCallNavigator } from "./alerts.ts";
import { RingBanner } from "./call-alerts.tsx";
import { ENDED_TIMEOUT_MS, RING_TIMEOUT_MS, ringStore } from "./ring.ts";

const sampleRing: HuddleRing = {
  activityItemId: 41,
  event: "started",
  state: "unread",
  roomId: 5,
  roomName: "Maya Okafor",
  callerName: "Maya Okafor",
  silent: false,
};

interface CreatedNotification {
  readonly title: string;
  readonly options: NotificationOptions | undefined;
  readonly close: ReturnType<typeof vi.fn>;
  onclick: (() => void) | null;
}

describe("missed huddle alerts", () => {
  beforeEach(() => {
    incomingCalls.reset();
    setCallNavigator(async () => undefined);
  });

  afterEach(() => {
    cleanup();
    incomingCalls.reset();
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it("falls back to a page notification when no service worker is registered, clearing missed state on click", () => {
    const created: CreatedNotification[] = [];
    const navigated: number[] = [];
    const answerSpy = vi.spyOn(huddles, "answerRing").mockResolvedValue(undefined);

    setCallNavigator(async (roomId) => {
      navigated.push(roomId);
    });

    class FakeNotification {
      static permission: NotificationPermission = "granted";
      readonly close = vi.fn();
      onclick: (() => void) | null = null;
      onclose: (() => void) | null = null;

      constructor(title: string, options?: NotificationOptions) {
        created.push({ title, options, close: this.close, onclick: null });
        const index = created.length - 1;

        Object.defineProperty(this, "onclick", {
          set(handler: (() => void) | null) {
            const entry = created[index];

            if (entry !== undefined) {
              entry.onclick = handler;
            }
          },
          get() {
            return created[index]?.onclick ?? null;
          },
        });
      }
    }

    vi.stubGlobal("Notification", FakeNotification);
    Object.defineProperty(navigator, "serviceWorker", { configurable: true, value: undefined });
    vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    vi.spyOn(window, "focus").mockImplementation(() => undefined);

    incomingCalls.received(sampleRing);
    incomingCalls.received({ ...sampleRing, event: "ended", state: "unread" });

    const missedNotification = created.find((entry) =>
      entry.title.startsWith("Missed huddle from "),
    );

    expect(missedNotification).toBeDefined();
    expect(missedNotification?.title).toBe("Missed huddle from Maya Okafor");
    expect(missedNotification?.options).toEqual({
      body: "In Maya Okafor",
      tag: "huddle-5",
      data: { path: "/rooms/5", kind: "huddle-missed", roomId: 5, activityItemId: 41 },
    });
    expect(missedNotification?.close).not.toHaveBeenCalled();

    missedNotification?.onclick?.();
    expect(navigated).toEqual([5]);
    expect(missedNotification?.close).toHaveBeenCalled();
    expect(ringStore.getState().missed).toEqual([]);
    expect(ringStore.getState().ring).toBeNull();
    expect(answerSpy).toHaveBeenCalledWith(41, "read");
  });

  it("keeps a persistent missed-huddle banner on screen after the ended notice expires", async () => {
    vi.useFakeTimers();
    const navigated: number[] = [];

    setCallNavigator(async (roomId) => {
      navigated.push(roomId);
    });

    render(<RingBanner />);

    act(() => {
      incomingCalls.received(sampleRing);
      incomingCalls.received({ ...sampleRing, event: "ended", state: "unread" });
    });

    expect(screen.getByText("Maya Okafor left the huddle")).toBeTruthy();

    act(() => {
      vi.advanceTimersByTime(ENDED_TIMEOUT_MS);
    });

    expect(screen.getByText("Missed huddle from Maya Okafor")).toBeTruthy();
    expect(screen.getByText("In Maya Okafor")).toBeTruthy();

    vi.useRealTimers();
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "Open" }));
    expect(navigated).toEqual([5]);
    expect(screen.queryByText("Missed huddle from Maya Okafor")).toBeNull();
  });

  it("keeps a persistent missed-huddle banner after the 45-second ring timeout until dismissed", async () => {
    vi.useFakeTimers();

    render(<RingBanner />);

    act(() => {
      incomingCalls.received(sampleRing);
      vi.advanceTimersByTime(RING_TIMEOUT_MS);
    });

    expect(screen.getByText("Missed huddle from Maya Okafor")).toBeTruthy();

    vi.useRealTimers();
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "Dismiss" }));
    expect(screen.queryByText("Missed huddle from Maya Okafor")).toBeNull();
  });

  it("uses the service worker registration for persistent missed notifications and closes them on dismiss and reset", async () => {
    const swClose = vi.fn();
    const showNotification = vi.fn().mockResolvedValue(undefined);
    const getNotifications = vi.fn().mockResolvedValue([{ tag: "huddle-5", close: swClose }]);
    const getRegistration = vi.fn().mockResolvedValue({ showNotification, getNotifications });
    const pageNotification = vi.fn();

    class FakeNotification {
      static permission: NotificationPermission = "granted";
      readonly close = vi.fn();

      constructor(title: string) {
        if (title.startsWith("Missed huddle")) {
          pageNotification(title);
        }
      }
    }

    vi.stubGlobal("Notification", FakeNotification);
    Object.defineProperty(navigator, "serviceWorker", {
      configurable: true,
      value: { getRegistration },
    });
    vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");

    notifyMissedCall(sampleRing);

    await vi.waitFor(() => expect(showNotification).toHaveBeenCalledOnce());
    expect(pageNotification).not.toHaveBeenCalled();
    expect(showNotification).toHaveBeenCalledWith("Missed huddle from Maya Okafor", {
      body: "In Maya Okafor",
      tag: "huddle-5",
      data: { path: "/rooms/5", kind: "huddle-missed", roomId: 5, activityItemId: 41 },
    });

    incomingCalls.dismissMissed(5);
    await vi.waitFor(() => expect(swClose).toHaveBeenCalledOnce());
    expect(getNotifications).toHaveBeenCalledWith({ tag: "huddle-5" });

    incomingCalls.reset();
    await vi.waitFor(() => expect(swClose).toHaveBeenCalledTimes(2));
  });

  it("serializes dismiss after an in-flight showNotification so the missed notification is still closed", async () => {
    const shown: Array<{ tag: string; data: unknown; close: ReturnType<typeof vi.fn> }> = [];
    const pendingShows: Array<() => void> = [];

    const showNotification = vi.fn(
      (_title: string, options?: NotificationOptions) =>
        new Promise<void>((resolve) => {
          pendingShows.push(() => {
            shown.push({ tag: options?.tag ?? "", data: options?.data, close: vi.fn() });
            resolve();
          });
        }),
    );

    const getNotifications = vi.fn(async (filter?: { tag?: string }) =>
      filter?.tag === undefined ? shown : shown.filter((item) => item.tag === filter.tag),
    );

    const getRegistration = vi.fn().mockResolvedValue({ showNotification, getNotifications });

    class FakeNotification {
      static permission: NotificationPermission = "granted";
      readonly close = vi.fn();
    }

    vi.stubGlobal("Notification", FakeNotification);
    Object.defineProperty(navigator, "serviceWorker", {
      configurable: true,
      value: { getRegistration },
    });
    vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");

    notifyMissedCall(sampleRing);
    await vi.waitFor(() => expect(showNotification).toHaveBeenCalledOnce());

    // Dismiss runs while showNotification is still in flight; flush microtasks first to prove
    // cleanup waits until showNotification settles instead of running early against an empty list.
    incomingCalls.dismissMissed(5);
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    pendingShows[0]?.();

    await vi.waitFor(() => expect(shown[0]?.close).toHaveBeenCalledOnce());
  });

  it("clears a matching service worker missed notification on a fresh page when read arrives", async () => {
    const matchingClose = vi.fn();
    const otherClose = vi.fn();

    const getNotifications = vi.fn().mockResolvedValue([
      {
        tag: "huddle-5",
        data: { path: "/rooms/5", kind: "huddle-missed", roomId: 5, activityItemId: 41 },
        close: matchingClose,
      },
      {
        tag: "huddle-6",
        data: { path: "/rooms/6", kind: "huddle-missed", roomId: 6, activityItemId: 99 },
        close: otherClose,
      },
    ]);

    const getRegistration = vi.fn().mockResolvedValue({
      showNotification: vi.fn().mockResolvedValue(undefined),
      getNotifications,
    });

    Object.defineProperty(navigator, "serviceWorker", {
      configurable: true,
      value: { getRegistration },
    });

    // Fresh page: ringStore.missed is empty, yet reading item 41 still closes its SW notification.
    expect(ringStore.getState().missed).toEqual([]);
    incomingCalls.received({ ...sampleRing, event: "missed", state: "read" });

    await vi.waitFor(() => expect(matchingClose).toHaveBeenCalledOnce());
    expect(otherClose).not.toHaveBeenCalled();
  });

  it("does not close an active server ringing push when huddle_started arrives", async () => {
    const serverPushClose = vi.fn();
    const oldMissedClose = vi.fn();

    const getNotifications = vi.fn().mockResolvedValue([
      {
        tag: "huddle-5",
        data: { path: "/rooms/5" },
        close: serverPushClose,
      },
      {
        tag: "huddle-5",
        data: { path: "/rooms/5", kind: "huddle-missed", roomId: 5, activityItemId: 40 },
        close: oldMissedClose,
      },
    ]);

    const getRegistration = vi.fn().mockResolvedValue({
      showNotification: vi.fn().mockResolvedValue(undefined),
      getNotifications,
    });

    Object.defineProperty(navigator, "serviceWorker", {
      configurable: true,
      value: { getRegistration },
    });

    incomingCalls.received(sampleRing);

    await vi.waitFor(() => expect(oldMissedClose).toHaveBeenCalledOnce());
    expect(serverPushClose).not.toHaveBeenCalled();
  });
});
