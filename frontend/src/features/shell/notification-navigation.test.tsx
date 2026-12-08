import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { act, render } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { NAVIGATE_NOTIFICATION } from "../../service-worker/messages.ts";
import { initialState } from "../../store/state.ts";
import { mutations, store } from "../../store/store.ts";
import { useNotificationNavigation } from "./notification-navigation.ts";

afterEach(() => {
  store.setState(initialState, true);
  vi.unstubAllGlobals();
});

function Shell() {
  useNotificationNavigation();

  return null;
}

async function openApp() {
  const serviceWorker = new EventTarget();

  vi.stubGlobal("navigator", { serviceWorker });

  const root = createRootRoute({ component: Shell });
  const page = createRoute({ getParentRoute: () => root, path: "$" });

  const router = createRouter({
    routeTree: root.addChildren([page]),
    basepath: "/app",
    history: createMemoryHistory({ initialEntries: ["/app/r/99"] }),
  });

  const app = render(<RouterProvider router={router} />);

  await act(() => router.load());

  /** Sends what the service worker sends, and answers whether the app replied. */
  async function click(href: string): Promise<boolean> {
    const event = new MessageEvent("message", { data: { kind: NAVIGATE_NOTIFICATION, href } });
    const postMessage = vi.fn();

    Object.defineProperty(event, "ports", { value: [{ postMessage }] });
    await act(async () => {
      serviceWorker.dispatchEvent(event);
    });

    return postMessage.mock.calls.length > 0;
  }

  return { app, click, location: () => router.history.location };
}

it("answers the worker and opens the destination in place", async () => {
  const f = await openApp();

  expect(await f.click("/app/r/12/t/56?m=34")).toBe(true);
  expect(f.location().href).toBe("/app/r/12/t/56?m=34");
});

it("keeps a bare message link's original query and fragment, like a clicked link", async () => {
  const f = await openApp();

  expect(await f.click("/app/m/34?a=1&a=2#x")).toBe(true);
  expect(f.location().state.smartfireMessageLink).toEqual({
    messageId: 34,
    search: "?a=1&a=2",
    hash: "#x",
  });
});

it("ignores a destination outside the app", async () => {
  const f = await openApp();

  expect(await f.click("https://elsewhere.test/app/r/12")).toBe(false);
  expect(f.location().href).toBe("/app/r/99");
});

it("leaves the click to the worker once another account has signed in", async () => {
  const f = await openApp();

  await act(async () => mutations.markAccountChanged());

  expect(await f.click("/app/r/12")).toBe(false);
  expect(f.location().href).toBe("/app/r/99");
});

it("stops answering when the app unmounts", async () => {
  const f = await openApp();

  f.app.unmount();

  expect(await f.click("/app/r/12")).toBe(false);
});
