import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { meFixture } from "../../api/testing.ts";
import { activityLoadStart } from "../../store/activity.ts";
import { mutations, store } from "../../store/store.ts";
import { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { installMockNetwork, type MockNetwork } from "../../test/mock-network.ts";
import { removeToast, toastSnapshot } from "../../ui/toast-store.ts";
import { Rail } from "./rail.tsx";

let network: MockNetwork;

beforeAll(() => {
  network = installMockNetwork();

  const meta = document.createElement("meta");

  meta.name = "csrf-token";
  meta.content = network.server.csrfToken();
  document.head.append(meta);
});

afterAll(() => network.restore());

beforeEach(() => {
  vi.stubGlobal("matchMedia", (media: string) =>
    Object.assign(new EventTarget(), { media, matches: false, onchange: null }),
  );
  network.server.reset();
  mutations.reset();
  mutations.setMe(meFixture);
});

afterEach(() => {
  vi.restoreAllMocks();

  for (const shown of toastSnapshot()) {
    removeToast(shown.id);
  }
});

async function mountRail() {
  const root = createRootRoute({ component: Outlet });
  const index = createRoute({ getParentRoute: () => root, path: "/", component: Rail });
  const activity = createRoute({ getParentRoute: () => root, path: "/activity", component: Rail });

  const router = createRouter({
    routeTree: root.addChildren([index, activity]),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  return userEvent.setup();
}

describe("Rail Activity context menu", () => {
  it("opens on right-click and marks all activity as read", async () => {
    const user = await mountRail();

    await waitFor(() => expect(store.getState().activity.unreadCount).toBeGreaterThan(0));

    const activityButton = screen.getByRole("button", { name: "Activity" });

    fireEvent.contextMenu(activityButton, { clientX: 24, clientY: 160 });

    const markAll = await screen.findByRole("menuitem", { name: "Mark all as read" });

    expect(markAll.getAttribute("aria-disabled")).toBeNull();
    await user.click(markAll);

    await waitFor(() => expect(store.getState().activity.unreadCount).toBe(0));
  });

  it("opens on Shift+F10 and shows a disabled item once the unread inbox is verified empty", async () => {
    mutations.landActivityPage(
      "all",
      "unread",
      {
        items: [],
        users: [],
        unreadCount: 0,
        unreadRevision: 100,
        evaluatedAt: "2026-10-10T12:00:00.000000000Z",
        nextCursor: null,
      },
      "replace",
      activityLoadStart(store.getState(), "all", "unread"),
    );

    await mountRail();

    const activityButton = screen.getByRole("button", { name: "Activity" });

    fireEvent.keyDown(activityButton, { key: "F10", shiftKey: true });

    const markAll = await screen.findByRole("menuitem", { name: /Mark all as read/ });

    expect(markAll.getAttribute("aria-disabled")).toBe("true");
    expect(markAll.textContent).toContain("All caught up");
  });

  it("keeps Mark all as read enabled on a cold Inbox cache even when unreadCount is 0", async () => {
    mutations.setActivityUnreadCount({
      unreadCount: 0,
      unreadRevision: 100,
      evaluatedAt: "2026-10-10T12:00:00.000000000Z",
    });

    const spy = vi.spyOn(actions.activity, "markAllRead").mockResolvedValueOnce(0);
    const user = await mountRail();
    const activityButton = screen.getByRole("button", { name: "Activity" });

    fireEvent.contextMenu(activityButton, { clientX: 24, clientY: 160 });

    const markAll = await screen.findByRole("menuitem", { name: "Mark all as read" });

    expect(markAll.getAttribute("aria-disabled")).toBeNull();
    await user.click(markAll);
    expect(spy).toHaveBeenCalledTimes(1);
  });

  it("shows a danger toast when marking all activity as read fails", async () => {
    mutations.setActivityUnreadCount({
      unreadCount: 3,
      unreadRevision: 100,
      evaluatedAt: "2026-10-10T12:00:00.000000000Z",
    });

    vi.spyOn(actions.activity, "markAllRead").mockRejectedValueOnce(
      new ActionError("Network", "offline"),
    );

    const user = await mountRail();
    const activityButton = screen.getByRole("button", { name: "Activity" });

    fireEvent.contextMenu(activityButton, { clientX: 24, clientY: 160 });
    await user.click(await screen.findByRole("menuitem", { name: "Mark all as read" }));

    await waitFor(() =>
      expect(toastSnapshot().map((shown) => shown.title)).toContain(
        "Couldn't mark all activity as read",
      ),
    );
  });
});
