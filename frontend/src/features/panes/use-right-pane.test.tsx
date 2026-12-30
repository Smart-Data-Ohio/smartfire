import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
  useParams,
} from "@tanstack/react-router";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it } from "vitest";
import { mutations } from "../../store/store.ts";
import { closeStorage, openPane, openStorage } from "./pane-store.ts";
import { usePaneNavigation, useRoomPaneLifecycle } from "./use-right-pane.ts";

function ThreadListProbe({ roomId }: { readonly roomId: number }) {
  const navigation = usePaneNavigation(roomId);

  return (
    <button type="button" onClick={() => navigation.openThread(7)}>
      Listed thread
    </button>
  );
}

function Probe() {
  const { roomId } = useParams({ strict: false });

  useRoomPaneLifecycle(roomId ?? 0);

  const navigation = usePaneNavigation(roomId ?? 0);

  return (
    <>
      <output>{JSON.stringify(navigation.view)}</output>
      <button type="button" onClick={navigation.closeTop}>
        Back
      </button>
      <button type="button" onClick={navigation.closeAll}>
        Close
      </button>
      <button type="button" onClick={() => navigation.toggle("files")}>
        Files
      </button>
      <button type="button" onClick={() => navigation.toggle("members")}>
        Members
      </button>
      <button type="button" onClick={() => navigation.openThread(7)}>
        Thread
      </button>
      <button type="button" onClick={() => navigation.toggle("details")}>
        Details
      </button>
      <button type="button" onClick={() => navigation.push("files")}>
        Push files
      </button>
      {navigation.view?.kind === "pane" && navigation.view.pane === "threads" ? (
        <ThreadListProbe roomId={roomId ?? 0} />
      ) : null}
    </>
  );
}

async function mount(path: string) {
  const root = createRootRoute({ component: Probe });

  const room = createRoute({
    getParentRoute: () => root,
    path: "/r/$roomId",
    params: {
      parse: ({ roomId }) => ({ roomId: Number(roomId) }),
      stringify: ({ roomId }) => ({ roomId: String(roomId) }),
    },
  });

  const controls = ["threads", "files", "pins"].map((pane) =>
    createRoute({ getParentRoute: () => room, path: pane }),
  );

  const thread = createRoute({
    getParentRoute: () => room,
    path: "t/$threadId",
    params: {
      parse: ({ threadId }) => ({ threadId: Number(threadId) }),
      stringify: ({ threadId }) => ({ threadId: String(threadId) }),
    },
  });

  const draft = createRoute({ getParentRoute: () => room, path: "t/new" });

  const notifications = createRoute({ getParentRoute: () => room, path: "notifications" });

  const router = createRouter({
    routeTree: root.addChildren([room.addChildren([...controls, thread, draft, notifications])]),
    history: createMemoryHistory({ initialEntries: [path] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  return router;
}

afterEach(() => {
  openPane(null);
  closeStorage();
  mutations.reset();
});

describe("URL pane navigation", () => {
  it("opens the mapped pane and closes both the pane and its URL", async () => {
    const router = await mount("/r/4/files");
    const user = userEvent.setup();

    expect(screen.getByRole("status").textContent).toBe('{"kind":"pane","pane":"files"}');
    await user.click(screen.getByRole("button", { name: "Close" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4"));
    expect(screen.getByRole("status").textContent).toBe("null");
  });

  it("keeps header changes in the URL, and leaves it for a local-only pane", async () => {
    const router = await mount("/r/4/pins");
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "Files" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4/files"));
    await user.click(screen.getByRole("button", { name: "Members" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4"));
    expect(screen.getByRole("status").textContent).toBe('{"kind":"pane","pane":"members"}');
  });

  it("returns from a thread to the routed list, then closes that list's URL", async () => {
    const router = await mount("/r/4/threads");
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "Thread" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4/t/7"));
    await user.click(screen.getByRole("button", { name: "Back" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4/threads"));
    await user.click(screen.getByRole("button", { name: "Back" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4"));
    expect(screen.getByRole("status").textContent).toBe("null");
  });

  it("keeps a routed return list after its nested navigation caller unmounts", async () => {
    const router = await mount("/r/4/threads");
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "Listed thread" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4/t/7"));
    expect(screen.queryByRole("button", { name: "Listed thread" })).toBeNull();
    await user.click(screen.getByRole("button", { name: "Back" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4/threads"));
    expect(screen.getByRole("button", { name: "Listed thread" })).toBeTruthy();
  });

  it("retains the existing local pane behavior on a base room URL", async () => {
    const router = await mount("/r/4");
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "Files" }));
    expect(router.state.location.pathname).toBe("/r/4");
    await user.click(screen.getByRole("button", { name: "Thread" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4/t/7"));
    await user.click(screen.getByRole("button", { name: "Back" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4"));
    expect(screen.getByRole("status").textContent).toBe('{"kind":"pane","pane":"files"}');
  });

  it("clears a routed list on browser Back to the base room", async () => {
    const router = await mount("/r/4");

    await act(() => router.navigate({ href: "/r/4/files" }));
    expect(screen.getByRole("status").textContent).toBe('{"kind":"pane","pane":"files"}');
    await act(async () => router.history.back());
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4"));
    expect(screen.getByRole("status").textContent).toBe("null");
  });

  it("forgets a thread's routed return list after visiting another room", async () => {
    const router = await mount("/r/4/threads");
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "Thread" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4/t/7"));
    await act(() => router.navigate({ href: "/r/5/t/8" }));
    await act(() => router.navigate({ href: "/r/4/t/7" }));
    await user.click(screen.getByRole("button", { name: "Back" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4"));
    expect(screen.getByRole("status").textContent).toBe("null");
  });

  it("closes a local pane opened after leaving the notification URL when Back returns there", async () => {
    const router = await mount("/r/4/notifications");
    const user = userEvent.setup();

    await act(() => router.navigate({ href: "/r/4" }));
    await user.click(screen.getByRole("button", { name: "Members" }));
    expect(screen.getByRole("status").textContent).toBe('{"kind":"pane","pane":"members"}');
    await act(async () => router.history.back());
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4/notifications"));
    await waitFor(() => expect(screen.getByRole("status").textContent).toBe("null"));
  });

  it("pushes a pane over the details, and Back returns to them before closing", async () => {
    const router = await mount("/r/4");
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "Details" }));
    await user.click(screen.getByRole("button", { name: "Push files" }));
    expect(router.state.location.pathname).toBe("/r/4");
    expect(screen.getByRole("status").textContent).toBe('{"kind":"pane","pane":"files"}');
    await user.click(screen.getByRole("button", { name: "Back" }));
    expect(screen.getByRole("status").textContent).toBe('{"kind":"pane","pane":"details"}');
    await user.click(screen.getByRole("button", { name: "Back" }));
    expect(screen.getByRole("status").textContent).toBe("null");
  });

  it("pushes a pane from a routed list without keeping the list to return to", async () => {
    const router = await mount("/r/4/pins");
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "Push files" }));
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4"));
    expect(screen.getByRole("status").textContent).toBe('{"kind":"pane","pane":"files"}');
  });
});

describe("agent storage", () => {
  const view = () => screen.getByRole("status").textContent;
  const click = (name: string) => userEvent.setup().click(screen.getByRole("button", { name }));
  const show = () => act(() => openStorage({ kind: "file", agentId: 4, path: "a.md" }));

  it("covers a thread, and Back uncovers it without leaving its URL", async () => {
    const router = await mount("/r/4/t/7");

    show();
    expect(view()).toBe('{"kind":"storage"}');
    await click("Back");
    expect(view()).toBe('{"kind":"thread","threadId":7}');
    expect(router.state.location.pathname).toBe("/r/4/t/7");
  });

  it("closes along with what's under it", async () => {
    const router = await mount("/r/4/t/7");

    show();
    await click("Close");
    await waitFor(() => expect(router.state.location.pathname).toBe("/r/4"));
    expect(view()).toBe("null");
  });

  it("gives way to a header button: the pane under it shows, another one opens", async () => {
    await mount("/r/4");
    await click("Members");
    show();
    await click("Members");
    expect(view()).toBe('{"kind":"pane","pane":"members"}');
    show();
    await click("Files");
    expect(view()).toBe('{"kind":"pane","pane":"files"}');
  });

  it("gives way to a thread and to the notification URL", async () => {
    const router = await mount("/r/4");

    show();
    await click("Thread");
    await waitFor(() => expect(view()).toBe('{"kind":"thread","threadId":7}'));
    show();
    await act(() => router.navigate({ href: "/r/4/notifications" }));
    expect(view()).toBe("null");
  });
});
