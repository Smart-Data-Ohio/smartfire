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
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { sidebarFixture, sidebarRowFixture } from "../../api/testing.ts";
import type { SwarmWork } from "../../gen/SwarmWork.ts";
import { mutations } from "../../store/store.ts";
import { actions } from "../../sync/runtime.ts";
import { BOARD, boardDetail, boardThread } from "../../test/board-fixtures.ts";
import { removeToast, toastSnapshot } from "../../ui/toast-store.ts";
import { PostWork } from "../boards/post-work.tsx";
import { NO_RECEIVER_HANDOFF } from "./handoff-access.ts";
import { HandoffArrival } from "./handoff-arrival.tsx";
import {
  factsFixture,
  threadDetailFixture,
  workDetailFixture,
  workPermissionsFixture,
} from "./test-fixtures.ts";
import { WorkBar } from "./work-bar.tsx";

const THREAD = 7;

/**
 * `stay` is the thread pane's own UI (the work bar, a board post), which stays mounted on the
 * handoff URL. Without it, only the arrival is mounted, as the child route.
 */
async function mount(path: string, stay?: ReactNode) {
  const root = createRootRoute({ component: Outlet });

  const thread = createRoute({
    getParentRoute: () => root,
    path: "/r/$roomId/t/$threadId",
    component: () => (
      <>
        <p>Thread destination</p>
        {stay}
        <Outlet />
      </>
    ),
  });

  const handoff = createRoute({
    getParentRoute: () => thread,
    path: "handoff",
    component: () => (stay === undefined ? <HandoffArrival threadId={THREAD} /> : null),
  });

  const router = createRouter({
    routeTree: root.addChildren([thread.addChildren([handoff])]),
    history: createMemoryHistory({ initialEntries: [path] }),
  });

  render(<RouterProvider router={router} />);
  await act(() => router.load());

  return router;
}

function titles(): string[] {
  return toastSnapshot().map((record) => record.title);
}

beforeEach(() => {
  // jsdom has no matchMedia; avatars and motion ask it which theme is on screen.
  window.matchMedia = (query: string) =>
    Object.assign(new EventTarget(), {
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
    });
  Element.prototype.scrollIntoView = () => undefined;
});

afterEach(() => {
  for (const record of toastSnapshot()) {
    removeToast(record.id);
  }

  vi.restoreAllMocks();
  mutations.reset();
});

describe("HandoffArrival", () => {
  it("tells a non-manager on a board post why, and replaces the handoff URL with the thread", async () => {
    mutations.loadThreadDetail(
      threadDetailFixture(
        THREAD,
        factsFixture(),
        workDetailFixture(),
        workPermissionsFixture({ canManageWork: false }),
      ),
    );

    const router = await mount(`/r/4/t/${THREAD}/handoff`);

    await waitFor(() => expect(titles()).toContain("You cannot manage work in this thread"));
    await waitFor(() => expect(router.history.location.pathname).toBe(`/r/4/t/${THREAD}`));
    expect(router.history.length).toBe(1);
    expect(screen.queryByRole("dialog")).toBeNull();

    await act(async () => {
      await Promise.resolve();
    });
    expect(router.history.location.pathname).toBe(`/r/4/t/${THREAD}`);
  });

  it("tells a manager with nobody to receive the work why, and replaces the handoff URL", async () => {
    mutations.loadThreadDetail(
      threadDetailFixture(THREAD, factsFixture(), workDetailFixture({ handoffReceivers: [] })),
    );

    const router = await mount(`/r/4/t/${THREAD}/handoff`);

    await waitFor(() => expect(titles()).toContain(NO_RECEIVER_HANDOFF));
    expect(titles()).toContain(
      "No agent here can take this work. An agent needs to be in this room and allowed to post, manage threads and read messages.",
    );
    await waitFor(() => expect(router.history.location.pathname).toBe(`/r/4/t/${THREAD}`));
    expect(router.history.length).toBe(1);
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("a handoff with no eligible receiver", () => {
  function load() {
    mutations.loadThreadDetail(
      threadDetailFixture(THREAD, factsFixture(), workDetailFixture({ handoffReceivers: [] })),
    );
  }

  it("does not open an empty dialog from the thread work bar", async () => {
    load();

    const router = await mount(`/r/4/t/${THREAD}/handoff`, <WorkBar threadId={THREAD} />);
    const user = userEvent.setup();

    await user.click(screen.getByRole("button", { name: "Result, steps and history" }));
    expect(screen.queryByRole("button", { name: "Hand off to an agent" })).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(router.history.location.pathname).toBe(`/r/4/t/${THREAD}/handoff`);
  });

  it("explains a thread work bar handoff and leaves the URL", async () => {
    load();

    const router = await mount(
      `/r/4/t/${THREAD}/handoff`,
      <>
        <WorkBar threadId={THREAD} />
        <HandoffArrival threadId={THREAD} />
      </>,
    );

    await waitFor(() => expect(titles()).toContain(NO_RECEIVER_HANDOFF));
    await waitFor(() => expect(router.history.location.pathname).toBe(`/r/4/t/${THREAD}`));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(router.history.length).toBe(1);
  });

  it("explains a board post handoff and leaves the URL", async () => {
    load();

    const router = await mount(
      `/r/4/t/${THREAD}/handoff`,
      <>
        <PostWork threadId={THREAD} />
        <HandoffArrival threadId={THREAD} />
      </>,
    );

    await waitFor(() => expect(titles()).toContain(NO_RECEIVER_HANDOFF));
    expect(screen.queryByRole("button", { name: "Hand off to an agent" })).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
    await waitFor(() => expect(router.history.location.pathname).toBe(`/r/4/t/${THREAD}`));
    expect(router.history.length).toBe(1);
  });
});

describe("managed board post", () => {
  it("lets a board manager opt in and read evidence in the post's Work pane", async () => {
    const open: SwarmWork = { enabled: true, canManage: true, task: null, reports: [] };

    const review: SwarmWork = {
      ...open,
      task: {
        taskId: THREAD,
        phase: "review",
        attempt: 1,
        stakes: "normal",
        deadlineMs: Date.UTC(2026, 11, 3),
        lease: null,
        approvalId: 71,
        holdReason: null,
        started: true,
        name: "Managed post",
        parentTaskId: null,
        childTaskIds: [],
        blockedBy: [],
        blocks: [],
        unresolvedBlockerCount: 0,
        budget: null,
        bureaucracy: { talkCount: 0, outputCount: 0, talkLimit: 6, held: false },
      },
      reports: [
        {
          id: 64,
          attempt: 1,
          kind: "infeasible",
          body: "The brief could not be completed.",
          evidence: {
            obstacle: "The input is missing.",
            attempted: "Checked the brief.",
            alternatives: "Ask a board manager.",
          },
          submittedMs: Date.UTC(2026, 11, 2),
        },
      ],
    };

    const read = vi.spyOn(actions.swarm, "work").mockResolvedValue(open);

    const create = vi.spyOn(actions.swarm, "create").mockImplementation(async () => {
      read.mockResolvedValue(review);

      return review;
    });

    mutations.loadSidebar(sidebarFixture([sidebarRowFixture(BOARD, "Board", "board")]), 0);
    mutations.loadThreadDetail(boardDetail(boardThread(THREAD)));
    await mount(`/r/${BOARD}/t/${THREAD}`, <PostWork threadId={THREAD} />);

    const user = userEvent.setup();

    await user.click(await screen.findByRole("button", { name: "Managed execution" }));
    await user.click(screen.getByRole("button", { name: "Manage this post" }));
    expect(create).toHaveBeenCalledWith(THREAD, { stakes: "normal" });
    await user.click(await screen.findByRole("button", { name: "Infeasible · Attempt 1" }));
    expect(await screen.findByText("The input is missing.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Approve report" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reopen task" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Status: Planned" })).toBeNull();
  });
});
