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
import { type CallPhase, callStore, initialCallState } from "../huddle/call-store.ts";
import { useNotificationNavigation } from "./notification-navigation.ts";

afterEach(() => {
  store.setState(initialState, true);
  callStore.setState(initialCallState, true);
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

  /** Sends what the service worker sends, and gives back each answer the app posted. */
  async function answers(href: string | null): Promise<readonly (boolean | string)[]> {
    const event = new MessageEvent("message", { data: { kind: NAVIGATE_NOTIFICATION, href } });
    const postMessage = vi.fn<(answer: boolean | string) => void>();

    Object.defineProperty(event, "ports", { value: [{ postMessage }] });
    await act(async () => {
      serviceWorker.dispatchEvent(event);
    });

    return postMessage.mock.calls.map(([answer]) => answer);
  }

  /** Whether the app replied to a click on `href`. */
  const click = async (href: string): Promise<boolean> => (await answers(href)).length > 0;

  return { app, click, answers, location: () => router.history.location };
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

it.each(["/app/about", "/app/two_factor/setup", "/app/session/new", "/app/oauth/error"])(
  "leaves %s to the worker: opening it in place would take the shell, and its call, down",
  async (href) => {
    const f = await openApp();

    callStore.setState({ phase: "connected" });

    expect(await f.click(href)).toBe(false);
    expect(f.location().href).toBe("/app/r/99");
  },
);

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

it.each<CallPhase>(["prejoin", "connecting", "connected", "reconnecting"])(
  "tells the worker a call is %s, so a page outside the app doesn't load over it",
  async (phase) => {
    const f = await openApp();

    callStore.setState({ phase });

    expect(await f.answers(null)).toEqual(["in-call"]);
    expect(f.location().href).toBe("/app/r/99");
  },
);

it.each<CallPhase>(["idle", "failed"])(
  "leaves a page outside the app to the worker while the call is %s",
  async (phase) => {
    const f = await openApp();

    callStore.setState({ phase });

    expect(await f.answers(null)).toEqual(["unhandled"]);
    expect(f.location().href).toBe("/app/r/99");
  },
);

it("opens an app destination in place during a call, which keeps the call", async () => {
  const f = await openApp();

  callStore.setState({ phase: "connected" });

  expect(await f.answers("/app/r/12/t/56?m=34")).toEqual([true]);
  expect(f.location().href).toBe("/app/r/12/t/56?m=34");
});
