import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { meFixture } from "../../api/testing.ts";
import { initialState } from "../../store/state.ts";
import { mutations, store } from "../../store/store.ts";
import { YouPanel, youStatusLabel } from "./sidebar.tsx";

async function renderYouPanel() {
  const rootRoute = createRootRoute({ component: YouPanel });
  const indexRoute = createRoute({ getParentRoute: () => rootRoute, path: "/" });

  const router = createRouter({
    routeTree: rootRoute.addChildren([indexRoute]),
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  await router.load();

  return render(<RouterProvider router={router} />);
}

afterEach(() => {
  cleanup();
  store.setState(initialState, true);
});

describe("youStatusLabel", () => {
  it("matches effective presence and never falls back to Active when offline, away, DND, or invisible", () => {
    expect(youStatusLabel({ userId: 1, presence: "online", statusText: null }, "auto")).toBe(
      "Active",
    );
    expect(youStatusLabel({ userId: 1, presence: "idle", statusText: null }, "auto")).toBe("Away");
    expect(youStatusLabel({ userId: 1, presence: "dnd", statusText: null }, "dnd")).toBe(
      "Do not disturb",
    );
    expect(youStatusLabel({ userId: 1, presence: "offline", statusText: null }, "auto")).toBe(
      "Offline",
    );
    expect(youStatusLabel({ userId: 1, presence: "offline", statusText: null }, "invisible")).toBe(
      "Invisible",
    );
    expect(
      youStatusLabel({ userId: 1, presence: "offline", statusText: "Focus" }, "invisible"),
    ).toBe("Focus");
    expect(youStatusLabel(null, "auto")).toBeNull();
    expect(youStatusLabel(null, "dnd")).toBe("Do not disturb");
    expect(youStatusLabel(null, "invisible")).toBe("Invisible");
    expect(youStatusLabel({ userId: 1, presence: "online", statusText: null }, "invisible")).toBe(
      "Active",
    );
  });
});

describe("YouPanel", () => {
  it("shows Offline next to an offline avatar dot instead of a hardcoded Active label", async () => {
    mutations.setMe({ ...meFixture, presenceSetting: "auto" });
    mutations.setPresence([{ userId: meFixture.user.id, presence: "offline", statusText: null }]);

    const { container } = await renderYouPanel();

    expect(screen.getByText("Offline")).toBeTruthy();
    expect(screen.queryByText("Active")).toBeNull();
    expect(container.querySelector('[data-presence="offline"]')).toBeTruthy();
  });

  it("shows Active next to an online avatar dot and Invisible when set to invisible", async () => {
    mutations.setMe({ ...meFixture, presenceSetting: "auto" });
    mutations.setPresence([{ userId: meFixture.user.id, presence: "online", statusText: null }]);

    const { container } = await renderYouPanel();

    expect(screen.getByText("Active")).toBeTruthy();
    expect(container.querySelector('[data-presence="online"]')).toBeTruthy();

    cleanup();
    mutations.setMe({ ...meFixture, presenceSetting: "invisible" });
    mutations.setPresence([{ userId: meFixture.user.id, presence: "offline", statusText: null }]);

    const rendered = await renderYouPanel();

    expect(screen.getByText("Invisible")).toBeTruthy();
    expect(screen.queryByText("Active")).toBeNull();
    expect(rendered.container.querySelector('[data-presence="offline"]')).toBeTruthy();
  });
});
