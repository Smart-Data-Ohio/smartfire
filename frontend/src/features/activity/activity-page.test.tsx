import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { meFixture } from "../../api/testing.ts";
import { mutations, store } from "../../store/store.ts";
import { installMockNetwork, type MockNetwork } from "../../test/mock-network.ts";
import { removeToast, toastSnapshot } from "../../ui/toast-store.ts";
import { ActivityPage } from "./activity-page.tsx";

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
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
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

async function mountPage() {
  const root = createRootRoute({ component: Outlet });

  const activity = createRoute({
    getParentRoute: () => root,
    path: "/activity",
    component: () => <ActivityPage tab="all" status="unread" onFilterChange={() => {}} />,
  });

  const router = createRouter({
    routeTree: root.addChildren([activity]),
    history: createMemoryHistory({ initialEntries: ["/activity"] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  return userEvent.setup();
}

describe("ActivityPage mark all as read", () => {
  it("shows Mark all as read while unread items exist and clears them on click", async () => {
    const user = await mountPage();

    const button = await screen.findByRole("button", { name: "Mark all as read" });

    await user.click(button);

    await waitFor(() => expect(store.getState().activity.unreadCount).toBe(0));
    await waitFor(() =>
      expect(screen.queryByRole("button", { name: "Mark all as read" })).toBeNull(),
    );
  });
});
