import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { sidebarRowFixture } from "../../api/testing.ts";
import type { GroupMentionCheck } from "../../gen/GroupMentionCheck.ts";
import type { RoomKind } from "../../store/model.ts";
import { initialState } from "../../store/state.ts";
import { store } from "../../store/store.ts";
import { composerActions } from "../../sync/composer-actions.ts";
import { actions } from "../../sync/runtime.ts";
import { NewThreadPane } from "./new-thread-pane.tsx";
import { messageFixture } from "./test-fixtures.ts";

/** Room 4 in the sidebar as a `kind` room, which is all the pane knows of it. */
function sidebarWithRoom(kind: RoomKind) {
  return { ...initialState.sidebar, rows: { 4: sidebarRowFixture(4, "general", kind) } };
}

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  store.setState(initialState, true);
  sessionStorage.clear();
});

it("starts a thread with all files from its grouped composer", async () => {
  store.setState({ messages: { 1: messageFixture(1) } });
  const create = vi.spyOn(actions.threads, "create").mockRejectedValue(new Error("Keep the draft"));
  vi.spyOn(actions, "noteActivity").mockImplementation(() => undefined);
  vi.spyOn(actions, "setTyping").mockImplementation(() => undefined);
  vi.spyOn(actions.messages, "startUpload").mockImplementation(async (body) => ({
    signedId: `signed-${body.filename}`,
    uploadUrl: "/put",
  }));
  vi.stubGlobal("matchMedia", (query: string) =>
    Object.assign(new EventTarget(), {
      matches: query.includes("prefers-reduced-motion") || query.includes("pointer: fine"),
      media: query,
      onchange: null,
    }),
  );
  vi.stubGlobal(
    "XMLHttpRequest",
    class {
      status = 204;
      upload = { onprogress: null };
      onload: (() => void) | null = null;
      onerror = null;
      onabort = null;
      open() {}
      setRequestHeader() {}
      abort() {}
      send() {
        queueMicrotask(() => this.onload?.());
      }
    },
  );
  const root = createRootRoute({ component: () => <NewThreadPane roomId={4} parentId={1} /> });

  const router = createRouter({
    routeTree: root,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  const { container } = render(<RouterProvider router={router} />);
  await act(() => router.load());
  const picker = container.querySelector<HTMLInputElement>('input[type="file"]');

  if (picker === null) throw new Error("no file input");
  fireEvent.change(picker, {
    target: {
      files: [
        new File(["one"], "one.txt"),
        new File(["two"], "two.txt"),
        new File(["three"], "three.txt"),
      ],
    },
  });
  await waitFor(() => expect(container.querySelectorAll('[data-phase="done"]')).toHaveLength(3));
  fireEvent.keyDown(screen.getByRole("textbox", { name: "Reply…" }), { key: "Enter" });
  await waitFor(() =>
    expect(create).toHaveBeenCalledWith(
      4,
      1,
      "",
      expect.objectContaining({
        attachmentSignedId: null,
        attachmentSignedIds: ["signed-one.txt", "signed-two.txt", "signed-three.txt"],
      }),
    ),
  );
});

it("holds file adds while the new thread is being created, then adds again after a failure", async () => {
  store.setState({ messages: { 1: messageFixture(1) } });

  let fail: (error: Error) => void = () => undefined;

  const create = vi.spyOn(actions.threads, "create").mockReturnValueOnce(
    new Promise((_, reject) => {
      fail = reject;
    }),
  );

  vi.spyOn(actions, "noteActivity").mockImplementation(() => undefined);
  vi.spyOn(actions, "setTyping").mockImplementation(() => undefined);
  vi.spyOn(actions.messages, "startUpload").mockImplementation(async (body) => ({
    signedId: `signed-${body.filename}`,
    uploadUrl: "/put",
  }));
  vi.stubGlobal("matchMedia", (query: string) =>
    Object.assign(new EventTarget(), {
      matches: query.includes("prefers-reduced-motion") || query.includes("pointer: fine"),
      media: query,
      onchange: null,
    }),
  );
  vi.stubGlobal(
    "XMLHttpRequest",
    class {
      status = 204;
      upload = { onprogress: null };
      onload: (() => void) | null = null;
      onerror = null;
      onabort = null;
      open() {}
      setRequestHeader() {}
      abort() {}
      send() {
        queueMicrotask(() => this.onload?.());
      }
    },
  );

  const root = createRootRoute({ component: () => <NewThreadPane roomId={4} parentId={1} /> });

  const router = createRouter({
    routeTree: root,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  const { container } = render(<RouterProvider router={router} />);
  await act(() => router.load());
  const picker = container.querySelector<HTMLInputElement>('input[type="file"]');

  if (picker === null) throw new Error("no file input");

  fireEvent.change(screen.getByRole("textbox", { name: "Reply…" }), {
    target: { value: "Lunch plans" },
  });
  fireEvent.keyDown(screen.getByRole("textbox", { name: "Reply…" }), { key: "Enter" });
  await waitFor(() => expect(create).toHaveBeenCalledTimes(1));

  fireEvent.click(screen.getByRole("button", { name: "Attach and more" }));
  const upload = await screen.findByRole("menuitem", { name: "Upload a file" });
  expect(upload.getAttribute("aria-disabled")).toBe("true");
  fireEvent.change(picker, { target: { files: [new File(["late"], "late.txt")] } });
  expect(screen.queryByText("late.txt")).toBeNull();
  expect(container.querySelector('[data-phase="uploading"], [data-phase="done"]')).toBeNull();

  await act(async () => fail(new Error("Keep the draft")));
  await screen.findByDisplayValue("Lunch plans");

  fireEvent.change(picker, { target: { files: [new File(["again"], "again.txt")] } });
  await screen.findByText("again.txt");
});

it("starts a private thread once the Private switch is on, and says who will see it", async () => {
  store.setState({ messages: { 1: messageFixture(1) }, sidebar: sidebarWithRoom("open") });
  const create = vi.spyOn(actions.threads, "create").mockRejectedValue(new Error("Keep the draft"));
  vi.spyOn(actions, "noteActivity").mockImplementation(() => undefined);
  vi.spyOn(actions, "setTyping").mockImplementation(() => undefined);
  vi.stubGlobal("matchMedia", (query: string) =>
    Object.assign(new EventTarget(), { matches: false, media: query, onchange: null }),
  );
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );

  const root = createRootRoute({ component: () => <NewThreadPane roomId={4} parentId={1} /> });

  const router = createRouter({
    routeTree: root,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  const toggle = screen.getByRole("switch", { name: /Private thread/ });

  expect(toggle.getAttribute("aria-checked")).toBe("false");
  expect(screen.getByText("Everyone in the room can see it.")).toBeTruthy();

  fireEvent.click(toggle);

  expect(toggle.getAttribute("aria-checked")).toBe("true");
  expect(screen.getByRole("heading", { name: "New private thread" })).toBeTruthy();
  expect(screen.getByText(/Only you, admins, and people you add or mention/)).toBeTruthy();

  fireEvent.change(screen.getByRole("textbox", { name: "Reply…" }), {
    target: { value: "Just us" },
  });
  fireEvent.keyDown(screen.getByRole("textbox", { name: "Reply…" }), { key: "Enter" });

  await waitFor(() =>
    expect(create).toHaveBeenCalledWith(
      4,
      1,
      "Just us",
      expect.objectContaining({ visibility: "private" }),
    ),
  );
});

it("starts a public thread by default", async () => {
  store.setState({ messages: { 1: messageFixture(1) } });
  const create = vi.spyOn(actions.threads, "create").mockRejectedValue(new Error("Keep the draft"));
  vi.spyOn(actions, "noteActivity").mockImplementation(() => undefined);
  vi.spyOn(actions, "setTyping").mockImplementation(() => undefined);
  vi.stubGlobal("matchMedia", (query: string) =>
    Object.assign(new EventTarget(), { matches: false, media: query, onchange: null }),
  );
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );

  const root = createRootRoute({ component: () => <NewThreadPane roomId={4} parentId={1} /> });

  const router = createRouter({
    routeTree: root,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  fireEvent.change(screen.getByRole("textbox", { name: "Reply…" }), {
    target: { value: "Everyone" },
  });
  fireEvent.keyDown(screen.getByRole("textbox", { name: "Reply…" }), { key: "Enter" });

  await waitFor(() =>
    expect(create).toHaveBeenCalledWith(
      4,
      1,
      "Everyone",
      expect.objectContaining({ visibility: "public" }),
    ),
  );
});

it("offers the Private switch only once the room is known not to be a direct message", async () => {
  store.setState({ messages: { 1: messageFixture(1) } });
  vi.spyOn(actions, "noteActivity").mockImplementation(() => undefined);
  vi.spyOn(actions, "setTyping").mockImplementation(() => undefined);
  vi.stubGlobal("matchMedia", (query: string) =>
    Object.assign(new EventTarget(), { matches: false, media: query, onchange: null }),
  );
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );

  const root = createRootRoute({ component: () => <NewThreadPane roomId={4} parentId={1} /> });

  const router = createRouter({
    routeTree: root,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  // Nothing says what the room is yet: no switch to flash away.
  expect(screen.getByRole("textbox", { name: "Thread name (optional)" })).toBeTruthy();
  expect(screen.queryByRole("switch", { name: /Private thread/ })).toBeNull();

  act(() => store.setState({ sidebar: sidebarWithRoom("direct") }));

  expect(screen.queryByRole("switch", { name: /Private thread/ })).toBeNull();

  act(() => store.setState({ sidebar: sidebarWithRoom("open") }));

  expect(screen.getByRole("switch", { name: /Private thread/ })).toBeTruthy();
});

it("keeps the thread as it was submitted while its group mention is checked", async () => {
  store.setState({
    messages: { 1: messageFixture(1) },
    sidebar: sidebarWithRoom("open"),
  });
  const create = vi.spyOn(actions.threads, "create").mockRejectedValue(new Error("Keep the draft"));
  vi.spyOn(actions, "setTyping").mockImplementation(() => undefined);
  vi.stubGlobal("matchMedia", (query: string) =>
    Object.assign(new EventTarget(), { matches: false, media: query, onchange: null }),
  );
  vi.stubGlobal(
    "ResizeObserver",
    class {
      observe() {}
      unobserve() {}
      disconnect() {}
    },
  );
  const answer = Promise.withResolvers<GroupMentionCheck>();
  vi.spyOn(composerActions, "checkGroupMentions").mockReturnValue(answer.promise);
  const root = createRootRoute({ component: () => <NewThreadPane roomId={4} parentId={1} /> });

  const router = createRouter({
    routeTree: root,
    history: createMemoryHistory({ initialEntries: ["/"] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());
  const input = screen.getByRole("textbox", { name: "Reply…" });
  fireEvent.change(input, { target: { value: "Heads up @channel" } });
  fireEvent.click(screen.getByRole("button", { name: "Send message" }));
  const toggle = screen.getByRole("switch", { name: /Private thread/ });
  expect(toggle).toHaveProperty("disabled", true);
  await act(async () => answer.resolve({ kinds: [], count: null, confirm: false }));
  await waitFor(() =>
    expect(create).toHaveBeenCalledWith(
      4,
      1,
      "Heads up @channel",
      expect.objectContaining({ visibility: "public" }),
    ),
  );
  await waitFor(() => expect(toggle).toHaveProperty("disabled", false));
});
