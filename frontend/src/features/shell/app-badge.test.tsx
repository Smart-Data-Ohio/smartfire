import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { sidebarFixture, sidebarRowFixture } from "../../api/testing.ts";
import { initialState } from "../../store/state.ts";
import { mutations, store } from "../../store/store.ts";
import { useAppIndicators } from "./app-shell.tsx";

let badgeCount = 0;

const setAppBadge = vi.fn(async (count: number) => {
  badgeCount = count;
});

const clearAppBadge = vi.fn(async () => {
  badgeCount = 0;
});

const serviceWorker = new EventTarget();

function openApp() {
  mutations.setConnection("online");
  mutations.setSidebarCaughtUp(true);
  vi.stubGlobal("navigator", { setAppBadge, clearAppBadge, serviceWorker });

  return renderHook(() => useAppIndicators(null, null));
}

function unreadRow(id: number) {
  const row = sidebarRowFixture(id, `Room ${id}`);

  return { ...row, membership: { ...row.membership, unreadAt: row.room.createdAt } };
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  store.setState(initialState, true);
  vi.unstubAllGlobals();
  vi.clearAllMocks();
  badgeCount = 0;
});

it("lowers the push badge when rooms are read and clears it when all are read", async () => {
  mutations.loadSidebar(sidebarFixture([unreadRow(1), unreadRow(2)]), 0);
  openApp();
  expect(setAppBadge).toHaveBeenLastCalledWith(2);
  await act(async () => mutations.markRoomRead(1));
  expect(setAppBadge).toHaveBeenLastCalledWith(1);
  await act(async () => mutations.markRoomRead(2));
  expect(clearAppBadge).toHaveBeenCalledOnce();
});

it("clears a stale push badge on opening an app with no unread rooms", () => {
  mutations.loadSidebar(sidebarFixture([]), 0);
  openApp();
  expect(clearAppBadge).toHaveBeenCalledOnce();
});

it("updates for cable rows, thread-only notifications, hiding, and removal", async () => {
  mutations.loadSidebar(sidebarFixture([]), 0);
  openApp();
  const row = { ...sidebarRowFixture(1, "Room"), notificationCount: 3, threadNotificationCount: 3 };
  await act(async () =>
    mutations.applyEvents(
      [{ topic: "user:1", seq: 1, type: "sidebar.row.upserted", data: row }],
      Date.now(),
    ),
  );
  expect(setAppBadge).toHaveBeenLastCalledWith(1);
  await act(async () =>
    mutations.applyEvents(
      [
        {
          topic: "user:1",
          seq: 2,
          type: "sidebar.row.upserted",
          data: { ...row, membership: { ...row.membership, involvement: "invisible" } },
        },
      ],
      Date.now(),
    ),
  );
  expect(clearAppBadge).toHaveBeenCalledTimes(2);
  await act(async () =>
    mutations.applyEvents(
      [{ topic: "user:1", seq: 3, type: "sidebar.row.upserted", data: row }],
      Date.now(),
    ),
  );
  expect(setAppBadge).toHaveBeenCalledTimes(2);
  await act(async () =>
    mutations.applyEvents(
      [{ topic: "user:1", seq: 4, type: "sidebar.row.removed", data: { roomId: 1 } }],
      Date.now(),
    ),
  );
  expect(clearAppBadge).toHaveBeenCalledTimes(3);
});

it("keeps the push badge until the sidebar snapshot is known", () => {
  openApp();
  expect(setAppBadge).not.toHaveBeenCalled();
  expect(clearAppBadge).not.toHaveBeenCalled();
});

it("does nothing on browsers without badging support", () => {
  mutations.loadSidebar(sidebarFixture([unreadRow(1)]), 0);
  vi.stubGlobal("navigator", {});
  expect(() => renderHook(() => useAppIndicators(null, null))).not.toThrow();
});

it("handles a browser rejecting a badge update", async () => {
  setAppBadge.mockRejectedValueOnce(new DOMException("Denied", "NotAllowedError"));
  mutations.loadSidebar(sidebarFixture([unreadRow(1)]), 0);
  openApp();
  await act(async () => mutations.markRoomRead(1));
  expect(clearAppBadge).toHaveBeenCalledOnce();
});

it("restores zero after a delayed push overwrites a badge cleared by reading", async () => {
  mutations.loadSidebar(sidebarFixture([unreadRow(1)]), 0);
  openApp();
  await act(async () => mutations.markRoomRead(1));
  expect(clearAppBadge).toHaveBeenCalledOnce();
  await setAppBadge(4);
  await act(async () => {
    serviceWorker.dispatchEvent(new MessageEvent("message", { data: { type: "badge-pushed" } }));
  });
  expect(clearAppBadge).toHaveBeenCalledTimes(2);
});

it("reasserts the current badge when the window becomes visible", async () => {
  mutations.loadSidebar(sidebarFixture([unreadRow(1)]), 0);
  openApp();
  vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
  await act(async () => document.dispatchEvent(new Event("visibilitychange")));
  expect(setAppBadge).toHaveBeenCalledOnce();
  vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
  await act(async () => document.dispatchEvent(new Event("visibilitychange")));
  expect(setAppBadge).toHaveBeenCalledTimes(2);
});

it.each(["connecting", "reconnecting", "offline"] as const)(
  "keeps a fresh push badge while sync is %s, then until the sidebar catches up",
  async (connection) => {
    mutations.loadSidebar(sidebarFixture([]), 0);
    openApp();
    await act(async () => mutations.setConnection(connection));
    await setAppBadge(1);
    await act(async () => {
      serviceWorker.dispatchEvent(new MessageEvent("message", { data: { type: "badge-pushed" } }));
    });
    expect(badgeCount).toBe(1);
    vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
    await act(async () => document.dispatchEvent(new Event("visibilitychange")));
    expect(badgeCount).toBe(1);
    await act(async () => mutations.loadSidebar(sidebarFixture([unreadRow(1), unreadRow(2)]), 0));
    expect(badgeCount).toBe(1);
    await act(async () => mutations.setConnection("online"));
    expect(badgeCount).toBe(1);
    await act(async () => mutations.setSidebarCaughtUp(true));
    expect(badgeCount).toBe(2);
  },
);

it("clears the old account badge once, then leaves another account's badge alone", async () => {
  mutations.loadSidebar(sidebarFixture([unreadRow(1)]), 0);
  openApp();
  await act(async () => mutations.markAccountChanged());
  expect(clearAppBadge).toHaveBeenCalledOnce();
  await setAppBadge(1);
  await act(async () => {
    serviceWorker.dispatchEvent(new MessageEvent("message", { data: { type: "badge-pushed" } }));
  });
  vi.spyOn(document, "visibilityState", "get").mockReturnValue("visible");
  await act(async () => document.dispatchEvent(new Event("visibilitychange")));
  expect(clearAppBadge).toHaveBeenCalledOnce();
  expect(badgeCount).toBe(1);
});

it("does not reassert while loading and removes its event listeners on unmount", async () => {
  const app = openApp();
  await act(async () => {
    serviceWorker.dispatchEvent(new MessageEvent("message", { data: { type: "badge-pushed" } }));
    document.dispatchEvent(new Event("visibilitychange"));
  });
  expect(clearAppBadge).not.toHaveBeenCalled();
  await act(async () => mutations.loadSidebar(sidebarFixture([]), 0));
  expect(clearAppBadge).toHaveBeenCalledOnce();
  await act(async () => {
    serviceWorker.dispatchEvent(new MessageEvent("message", { data: { type: "badge-pushed" } }));
  });
  expect(clearAppBadge).toHaveBeenCalledTimes(2);
  app.unmount();
  serviceWorker.dispatchEvent(new MessageEvent("message", { data: { type: "badge-pushed" } }));
  expect(clearAppBadge).toHaveBeenCalledTimes(2);
});

it("shows the unread bullet in the tab title when Activity has unread items even with no unread rooms", async () => {
  mutations.loadSidebar(sidebarFixture([]), 0);
  openApp();
  expect(document.title).toBe("Smartfire");

  await act(async () =>
    mutations.setActivityUnreadCount(
      { unreadCount: 1, unreadRevision: 1, evaluatedAt: "2026-10-10T12:00:00.000000Z" },
      0,
    ),
  );
  expect(document.title).toBe("• Smartfire");
  expect(clearAppBadge).toHaveBeenCalledOnce();
});
