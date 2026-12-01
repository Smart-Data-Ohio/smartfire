import { act, cleanup, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HuddleRing } from "../../gen/HuddleRing.ts";
import { incomingCalls, notifyMissedCall, setCallNavigator } from "./alerts.ts";
import { RingBanner } from "./call-alerts.tsx";
import { ENDED_TIMEOUT_MS, RING_TIMEOUT_MS } from "./ring.ts";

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

  it("shows a persistent missed-huddle OS notification when away and navigates on click", () => {
    const created: CreatedNotification[] = [];
    const navigated: number[] = [];

    setCallNavigator(async (roomId) => {
      navigated.push(roomId);
    });

    class FakeNotification {
      static permission: NotificationPermission = "granted";
      readonly close = vi.fn();
      onclick: (() => void) | null = null;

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
    vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    vi.spyOn(window, "focus").mockImplementation(() => undefined);

    notifyMissedCall(sampleRing);

    expect(created).toHaveLength(1);
    expect(created[0]?.title).toBe("Missed huddle from Maya Okafor");
    expect(created[0]?.options).toEqual({
      body: "In Maya Okafor",
      tag: "huddle-invitation-5",
    });
    expect(created[0]?.close).not.toHaveBeenCalled();

    created[0]?.onclick?.();
    expect(navigated).toEqual([5]);
    expect(created[0]?.close).toHaveBeenCalledOnce();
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
});
