/**
 * The viewer's Tasks in the store: a list per tab and order as the server last sent it, and the
 * badge's counts. The approval requests shown with them live in `state.approvals`, so a decision
 * made anywhere reads the same here; a list holds only their ids.
 *
 * `tasks.changed` says only that something changed. It bumps `mark`, and whatever is shown reads
 * the server again.
 */
import type { TaskCounts } from "../gen/TaskCounts.ts";
import type { TaskItem } from "../gen/TaskItem.ts";
import type { TaskList } from "../gen/TaskList.ts";
import type { TaskSort } from "../gen/TaskSort.ts";
import type { TaskUnread } from "../gen/TaskUnread.ts";
import { type ApprovalRead, applyApproval } from "./approvals.ts";
import type { LoadStatus } from "./model.ts";
import { mergeUserList } from "./ordering.ts";
import type { State } from "./state.ts";

/** Which list: a tab and its order. */
export interface TaskQuery {
  readonly archived: boolean;
  readonly sort: TaskSort;
  readonly direction: "asc" | "desc";
}

export interface TaskListState {
  readonly status: LoadStatus;
  /** The last load's failure; a list already shown keeps its items. */
  readonly error: string | null;
  /** Bumped by every load and local move: only the newest load lands. */
  readonly generation: number;
  /** The slice's `mark` when the last load started. */
  readonly mark: number;
  readonly items: readonly TaskItem[];
  readonly approvalIds: readonly number[];
  readonly counts: TaskCounts | null;
  readonly orderVersion: number;
}

export interface TasksSlice {
  /** Counts the changes heard of. */
  readonly mark: number;
  readonly unread: TaskUnread | null;
  /** The send order of the request `unread` came from: an older reply doesn't replace it. */
  readonly unreadRequest: number;
  readonly lists: Readonly<Record<string, TaskListState>>;
}

const emptyList: TaskListState = {
  status: "idle",
  error: null,
  generation: 0,
  mark: 0,
  items: [],
  approvalIds: [],
  counts: null,
  orderVersion: 0,
};

export const emptyTasks: TasksSlice = { mark: 0, unread: null, unreadRequest: 0, lists: {} };

export function taskListKey({ archived, sort, direction }: TaskQuery): string {
  return `${archived ? "closed" : "open"}:${sort}:${direction}`;
}

export function taskListOf(state: State, query: TaskQuery): TaskListState {
  return state.tasks.lists[taskListKey(query)] ?? emptyList;
}

/** What the sidebar's badge counts: items not seen yet and requests to decide. */
export function taskBadge(unread: TaskUnread | null): number {
  return unread === null ? 0 : unread.unread + unread.pendingApprovals;
}

function withTasks(state: State, change: Partial<TasksSlice>): State {
  return { ...state, tasks: { ...state.tasks, ...change } };
}

function updateList(
  state: State,
  query: TaskQuery,
  change: (list: TaskListState) => TaskListState,
): State {
  const list = change(taskListOf(state, query));

  return withTasks(state, { lists: { ...state.tasks.lists, [taskListKey(query)]: list } });
}

function eachList(state: State, change: (list: TaskListState, open: boolean) => TaskListState) {
  const lists = Object.fromEntries(
    Object.entries(state.tasks.lists).map(([key, list]) => [
      key,
      change(list, key.startsWith("open:")),
    ]),
  );

  return withTasks(state, { lists });
}

/** Something changed: what is shown reads the server again. */
export function markTasksChanged(state: State): State {
  return withTasks(state, { mark: state.tasks.mark + 1 });
}

export function setTaskListLoading(state: State, query: TaskQuery): State {
  return updateList(state, query, (list) => ({
    ...list,
    status: list.status === "ready" ? "ready" : "loading",
    generation: list.generation + 1,
    mark: state.tasks.mark,
  }));
}

export function setTaskListFailed(
  state: State,
  query: TaskQuery,
  error: string,
  generation: number,
): State {
  return updateList(state, query, (list) =>
    list.generation === generation
      ? { ...list, status: list.status === "ready" ? "ready" : "error", error }
      : list,
  );
}

export function landTaskList(
  state: State,
  query: TaskQuery,
  page: TaskList,
  generation: number,
  read: ApprovalRead,
): State {
  let next: State = { ...state, users: mergeUserList(state.users, page.users) };

  for (const approval of page.approvals) {
    next = applyApproval(next, approval, undefined, read);
  }

  return updateList(next, query, (list) =>
    list.generation === generation
      ? {
          ...list,
          status: "ready",
          error: null,
          items: page.items,
          approvalIds: page.approvals.map((approval) => approval.id),
          counts: page.counts,
          orderVersion: page.orderVersion,
        }
      : list,
  );
}

export function landTaskUnread(state: State, unread: TaskUnread, request: number): State {
  return request < state.tasks.unreadRequest
    ? state
    : withTasks(state, { unread, unreadRequest: request });
}

/** The items were seen: their dots go. */
export function landTasksRead(state: State, ids: readonly number[]): State {
  const seen = new Set(ids);

  return eachList(state, (list) => ({
    ...list,
    items: list.items.map((item) =>
      item.unread && seen.has(item.id) ? { ...item, unread: false } : item,
    ),
  }));
}

/** An action's reply: the item leaves the lists of the state it left. */
export function landTaskItem(state: State, landed: TaskItem): State {
  return eachList(state, (list, open) => ({
    ...list,
    items: list.items.flatMap((item) =>
      item.id !== landed.id ? [item] : (landed.state === "open") === open ? [landed] : [],
    ),
  }));
}

/** `items` with one of them before or after another; as they are when either isn't there. */
export function moved(
  items: readonly TaskItem[],
  taskId: number,
  place: "before" | "after",
  otherId: number,
): readonly TaskItem[] {
  const item = items.find((each) => each.id === taskId);
  const rest = items.filter((each) => each.id !== taskId);
  const at = rest.findIndex((each) => each.id === otherId);

  if (item === undefined || at === -1) {
    return items;
  }

  return rest.toSpliced(place === "before" ? at : at + 1, 0, item);
}

/** Shows a move at once. A load already on its way has the old order, so it won't land. */
export function showTaskMove(
  state: State,
  query: TaskQuery,
  taskId: number,
  place: "before" | "after",
  otherId: number,
): State {
  return updateList(state, query, (list) => ({
    ...list,
    generation: list.generation + 1,
    items: moved(list.items, taskId, place, otherId),
  }));
}

export function landTaskOrder(state: State, query: TaskQuery, orderVersion: number): State {
  return updateList(state, query, (list) => ({ ...list, orderVersion }));
}
