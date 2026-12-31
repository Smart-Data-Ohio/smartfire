import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { userFixture } from "../../api/testing.ts";
import type { User } from "../../store/model.ts";
import { mutations } from "../../store/store.ts";
import { PersonLink } from "./people-page.tsx";

afterEach(() => mutations.reset());

async function openApp(user: User) {
  mutations.mergeUsers([user]);

  const root = createRootRoute();

  const home = createRoute({
    getParentRoute: () => root,
    path: "/",
    component: () => <PersonLink userId={user.id}>{user.name}</PersonLink>,
  });

  const router = createRouter({
    routeTree: root.addChildren([
      home,
      createRoute({ getParentRoute: () => root, path: "agents/$agentId" }),
      createRoute({ getParentRoute: () => root, path: "people/$userId" }),
    ]),
    basepath: "/app",
    history: createMemoryHistory({ initialEntries: ["/app/"] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  /** Clicks the person's link; answers whether the app kept the browser from loading a page. */
  async function follow(): Promise<boolean> {
    let handledInApp = false;

    const seen = (event: MouseEvent) => {
      handledInApp = event.defaultPrevented;
    };

    document.addEventListener("click", seen);
    await act(async () => {
      fireEvent.click(screen.getByRole("link", { name: user.name }));
    });
    document.removeEventListener("click", seen);

    return handledInApp;
  }

  return { follow, location: () => router.history.location };
}

it("opens a bot's agent profile in the running app, without loading a page", async () => {
  const bot: User = {
    ...userFixture(2, "Scout"),
    role: "bot",
    agent: { agentId: 7, kind: "workspace", status: "idle", suspended: false, ownerName: null },
  };

  const f = await openApp(bot);

  expect(screen.getByRole("link", { name: "Scout" }).getAttribute("href")).toBe("/app/agents/7");
  expect(await f.follow()).toBe(true);
  expect(f.location().href).toBe("/app/agents/7");
});

it("opens a person's page in the running app", async () => {
  const f = await openApp(userFixture(3, "Ada"));

  expect(await f.follow()).toBe(true);
  expect(f.location().href).toBe("/app/people/3");
});
