import { describe, expect, it } from "vitest";
import { taskFixture, userFixture } from "../api/testing.ts";
import type { TaskList } from "../gen/TaskList.ts";
import { captureApprovalRead } from "./approvals.ts";
import { applyEvents } from "./reducers.ts";
import { initialState, type State } from "./state.ts";
import {
  landTaskItem,
  landTaskList,
  landTaskOrder,
  landTasksRead,
  landTaskUnread,
  setTaskListFailed,
  setTaskListLoading,
  showTaskMove,
  taskBadge,
  taskListOf,
  type TaskQuery,
} from "./tasks.ts";

const OPEN: TaskQuery = { archived: false, sort: "manual", direction: "asc" };

const ARCHIVE: TaskQuery = { archived: true, sort: "latest", direction: "desc" };

function page(change: Partial<TaskList> = {}): TaskList {
  return {
    items: [taskFixture(1), taskFixture(2), taskFixture(3)],
    approvals: [],
    counts: { open: 3, archived: 0, pendingApprovals: 0 },
    orderVersion: 4,
    users: [userFixture(9, "Ember")],
    ...change,
  };
}

/** `state` with a load of `query` started and answered with `list`. */
function loaded(state: State, query: TaskQuery, list: TaskList): State {
  const started = setTaskListLoading(state, query);
  const { generation } = taskListOf(started, query);

  return landTaskList(started, query, list, generation, captureApprovalRead(started));
}

const idsOf = (state: State, query: TaskQuery) =>
  taskListOf(state, query).items.map((item) => item.id);

describe("a task list", () => {
  it("lands with its people, order version and counts", () => {
    const state = loaded(initialState, OPEN, page());

    expect(idsOf(state, OPEN)).toEqual([1, 2, 3]);
    expect(taskListOf(state, OPEN)).toMatchObject({ status: "ready", orderVersion: 4 });
    expect(state.users[9]?.name).toBe("Ember");
    expect(taskListOf(state, ARCHIVE).status).toBe("idle");
  });

  it("takes only its newest load", () => {
    const first = setTaskListLoading(initialState, OPEN);
    const old = taskListOf(first, OPEN).generation;
    const state = loaded(first, OPEN, page({ items: [taskFixture(2)] }));
    const read = captureApprovalRead(state);

    expect(idsOf(landTaskList(state, OPEN, page(), old, read), OPEN)).toEqual([2]);
    expect(taskListOf(setTaskListFailed(state, OPEN, "Offline", old), OPEN).error).toBeNull();
  });

  it("keeps its items when a reload fails", () => {
    const reloading = setTaskListLoading(loaded(initialState, OPEN, page()), OPEN);

    const state = setTaskListFailed(
      reloading,
      OPEN,
      "Offline",
      taskListOf(reloading, OPEN).generation,
    );

    expect(taskListOf(state, OPEN)).toMatchObject({ status: "ready", error: "Offline" });
    expect(idsOf(state, OPEN)).toEqual([1, 2, 3]);
  });

  it("loses an item that was closed, and the archive one that was reopened", () => {
    const closed = taskFixture(2, { state: "closed", closureReason: "done", version: 2 });

    let state = loaded(initialState, OPEN, page());

    state = loaded(state, ARCHIVE, page({ items: [taskFixture(7, { state: "closed" })] }));
    state = landTaskItem(state, closed);
    expect(idsOf(state, OPEN)).toEqual([1, 3]);

    state = landTaskItem(state, taskFixture(7, { version: 3 }));
    expect(idsOf(state, ARCHIVE)).toEqual([]);
  });

  it("shows a move at once, whatever an older load says", () => {
    const reloading = setTaskListLoading(loaded(initialState, OPEN, page()), OPEN);
    const { generation } = taskListOf(reloading, OPEN);

    let state = showTaskMove(reloading, OPEN, 3, "before", 1);

    expect(idsOf(state, OPEN)).toEqual([3, 1, 2]);
    state = landTaskList(state, OPEN, page(), generation, captureApprovalRead(state));
    expect(idsOf(state, OPEN)).toEqual([3, 1, 2]);

    state = showTaskMove(state, OPEN, 3, "after", 2);
    expect(idsOf(state, OPEN)).toEqual([1, 2, 3]);
    expect(idsOf(showTaskMove(state, OPEN, 3, "after", 99), OPEN)).toEqual([1, 2, 3]);
    expect(taskListOf(landTaskOrder(state, OPEN, 6), OPEN).orderVersion).toBe(6);
  });
});

describe("the tasks badge", () => {
  it("adds what isn't seen to what waits on a decision", () => {
    expect(taskBadge(null)).toBe(0);
    expect(taskBadge({ unread: 2, open: 5, pendingApprovals: 3 })).toBe(5);
  });

  it("isn't set back by an older reply", () => {
    const state = landTaskUnread(initialState, { unread: 0, open: 1, pendingApprovals: 0 }, 8);

    expect(landTaskUnread(state, { unread: 1, open: 1, pendingApprovals: 0 }, 7)).toBe(state);
  });

  it("clears the marks of the items seen", () => {
    const state = landTasksRead(loaded(initialState, OPEN, page()), [1, 3]);

    expect(taskListOf(state, OPEN).items.map((item) => item.unread)).toEqual([false, true, false]);
  });
});

describe("tasks.changed", () => {
  it("has what is shown read again", () => {
    const state = applyEvents(
      loaded(initialState, OPEN, page()),
      [{ topic: "user", seq: 1, type: "tasks.changed", data: { ownerId: 1 } }],
      0,
    );

    expect(state.tasks.mark).toBe(1);
    expect(taskListOf(state, OPEN).mark).toBe(0);
  });
});
