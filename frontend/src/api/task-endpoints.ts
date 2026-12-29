/**
 * The Tasks endpoints: the list with the pending approvals, the badge, marking read, one item's
 * actions and its place. Each types the reply as its generated DTO (see endpoints.ts).
 */
import { Effect } from "effect";
import type { ActOnTask } from "../gen/ActOnTask.ts";
import type { MoveTask } from "../gen/MoveTask.ts";
import type { TaskActionResult } from "../gen/TaskActionResult.ts";
import type { TaskList } from "../gen/TaskList.ts";
import type { TaskOrder } from "../gen/TaskOrder.ts";
import type { TaskUnread } from "../gen/TaskUnread.ts";
import type { TaskQuery } from "../store/tasks.ts";
import { call, get, wire } from "./call.ts";

/** `GET /tasks?archived=&sort=&direction=`. */
export const taskList = Effect.fn("api.taskList")(function* (query: TaskQuery) {
  const { archived, sort, direction } = query;

  return yield* call(
    get("/tasks", { archived: String(archived), sort, direction }),
    wire<TaskList>(),
  );
});

/** `GET /tasks/unread`: the badge's counts. */
export const taskUnread = Effect.fn("api.taskUnread")(function* () {
  return yield* call(get("/tasks/unread"), wire<TaskUnread>());
});

/** `POST /tasks/read {ids}`: at most 200. The reply is the counts afterwards. */
export const readTasks = Effect.fn("api.readTasks")(function* (ids: readonly number[]) {
  return yield* call(
    { method: "POST", path: "/tasks/read", body: { ids: [...ids] } },
    wire<TaskUnread>(),
  );
});

/** `POST /tasks/:id/actions`: a repeated `idempotencyKey` gets the first reply again. */
export const actOnTask = Effect.fn("api.actOnTask")(function* (
  taskId: number,
  request: ActOnTask,
  idempotencyKey: string,
) {
  return yield* call(
    { method: "POST", path: `/tasks/${taskId}/actions`, body: { ...request }, idempotencyKey },
    wire<TaskActionResult>(),
  );
});

/** `POST /tasks/:id/move`: next to another item, or last. */
export const moveTask = Effect.fn("api.moveTask")(function* (taskId: number, request: MoveTask) {
  return yield* call(
    { method: "POST", path: `/tasks/${taskId}/move`, body: { ...request } },
    wire<TaskOrder>(),
  );
});
