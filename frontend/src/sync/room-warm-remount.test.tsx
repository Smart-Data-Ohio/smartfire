import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from "@tanstack/react-router";
import { act, render, screen } from "@testing-library/react";
import { Effect, Layer, ManagedRuntime } from "effect";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  FakeApi,
  messageFixture,
  pageFixture,
  roomDetailFixture,
  sidebarFixture,
  sidebarRowFixture,
} from "../api/testing.ts";
import { RoomRoute } from "../features/room/room-route.tsx";
import { initialState } from "../store/state.ts";
import { mutations, store } from "../store/store.ts";
import { SyncServices } from "./layers.ts";
import { actions } from "./runtime.ts";
import * as session from "./session.ts";
import { MemorySocket, TestLifecycle } from "./testing.ts";

const ROOM = 4;

/** The thread's parent: far before the unread divider, so only a lookup loads it. */
const PARENT = 7;

/** Over the 50 unread that open a room at its divider instead of the newest page. */
const unread = { firstUnreadMessageId: 100, count: 60 };

const note = (id: number) => messageFixture(id, ROOM);

/** The real session over a fake API, standing in for the app's runtime. */
const runtime = ManagedRuntime.make(
  SyncServices.pipe(
    Layer.provideMerge(
      Layer.mergeAll(FakeApi.layerClient, MemorySocket.layer, TestLifecycle.layer),
    ),
  ),
);

beforeEach(async () => {
  vi.stubGlobal("matchMedia", (query: string) =>
    Object.assign(new EventTarget(), {
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
    }),
  );
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  Element.prototype.scrollTo = () => undefined;
  Object.defineProperty(document, "fonts", { value: new EventTarget(), configurable: true });
  // Whatever else the room asks the app's own runtime for stays unanswered.
  vi.spyOn(globalThis, "fetch").mockImplementation(() => new Promise(() => undefined));
  vi.spyOn(actions, "openRoom").mockImplementation((roomId, focus) =>
    runtime.runPromise(session.openRoom(roomId, focus)),
  );
  vi.spyOn(actions, "closeRoom").mockImplementation((roomId) => {
    runtime.runFork(session.closeRoom(roomId));
  });
  vi.spyOn(actions, "loadAround").mockImplementation((roomId, messageId) =>
    runtime.runPromise(session.loadAround(roomId, messageId)),
  );

  const row = { ...sidebarRowFixture(ROOM, "general"), unreadCount: unread.count };

  mutations.loadSidebar(sidebarFixture([row]), 0);

  await runtime.runPromise(
    Effect.gen(function* () {
      const api = yield* FakeApi;

      yield* api.reply(`GET /rooms/${ROOM}`, roomDetailFixture(ROOM, unread));
      // Pages answer a moment later, as over the network.
      yield* api.route(`GET /rooms/${ROOM}/messages`, (request) =>
        Effect.as(
          Effect.sleep("5 millis"),
          request.query?.around === String(PARENT)
            ? pageFixture([note(6), note(PARENT), note(8)], 5, 9)
            : pageFixture([note(99), note(100), note(101)], 98, 102),
        ),
      );
    }),
  );
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  session.resetRoomVisits();
  mutations.reset();
  store.setState(initialState, true);
});

/** The room at `/r/4/t/new?parent=`, drafting a thread on `parent`. */
function renderDraft(parent: number) {
  const root = createRootRoute({ component: Outlet });

  const room = createRoute({
    getParentRoute: () => root,
    path: "/r/$roomId",
    params: {
      parse: ({ roomId }) => ({ roomId: Number(roomId) }),
      stringify: ({ roomId }) => ({ roomId: String(roomId) }),
    },
    component: RoomRoute,
  });

  const draft = createRoute({
    getParentRoute: () => room,
    path: "t/new",
    validateSearch: (search: { readonly parent?: unknown }) => ({
      parent: Number(search.parent),
    }),
    component: () => null,
  });

  const router = createRouter({
    routeTree: root.addChildren([room.addChildren([draft])]),
    basepath: "/app",
    history: createMemoryHistory({ initialEntries: [`/app/r/${ROOM}/t/new?parent=${parent}`] }),
  });

  return { router, view: render(<RouterProvider router={router} />) };
}

/** Lets the session's requests and the store's updates run out. */
const settle = () => act(() => new Promise((resolve) => setTimeout(resolve, 50)));

it("looks up a thread parent outside the divider window when a cached room remounts", async () => {
  // A first visit drafts on a message in the divider window: it loads the pane's chunk and
  // leaves that window cached.
  const first = renderDraft(100);

  await act(() => first.router.load());
  // Loading the chunk can take a slow machine over the default second.
  expect(await screen.findByText("Message 100", {}, { timeout: 15_000 })).toBeDefined();
  first.view.unmount();
  await settle();
  expect(store.getState().timelines[ROOM]?.status).toBe("ready");
  expect(store.getState().messages[PARENT]).toBeUndefined();

  // Back in the room, the pane mounts in the room's own commit: its lookup effect runs in the
  // same flush as the room's open, and must land in the visit that open begins.
  const again = renderDraft(PARENT);

  await act(() => again.router.load());
  await settle();

  expect(screen.getByText(`Message ${PARENT}`)).toBeDefined();
  expect(screen.queryByText("Message not found")).toBeNull();
}, 30_000);
