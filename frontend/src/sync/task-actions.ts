/**
 * Tasks as Effect programs. Loads land in the store (a failure as the list's error) and never
 * fail. An action, a move and marking read land the server's reply; a refused action or move
 * reads the list again, since the refusal usually means it changed.
 */
import { Clock, Effect, Exit, Predicate } from "effect";
import * as api from "../api/task-endpoints.ts";
import type { ActOnTask } from "../gen/ActOnTask.ts";
import { uuid7 } from "../lib/uuid7.ts";
import { captureApprovalRead } from "../store/approvals.ts";
import { beginSnapshotRequest } from "../store/request-order.ts";
import { mutations, store } from "../store/store.ts";
import { type TaskQuery, taskListOf } from "../store/tasks.ts";
import { keyedSerial } from "./serial.ts";

/** The most ids one read may carry. */
const READ_LIMIT = 200;

/** Moves wait for each other: each names the order version the last one made. */
const moves = keyedSerial<"order">();

export const load = Effect.fn("tasks.load")(function* (query: TaskQuery) {
  // A socket echo can arrive before the next queued move has reached the server.
  if (!query.archived && query.sort === "manual" && moves.hasPending("order")) {
    return;
  }

  mutations.setTaskListLoading(query);

  const state = store.getState();
  const { generation } = taskListOf(state, query);
  const read = captureApprovalRead(state);

  yield* api.taskList(query).pipe(
    Effect.tap((page) => Effect.sync(() => mutations.landTaskList(query, page, generation, read))),
    Effect.catch((error) =>
      Effect.sync(() => mutations.setTaskListFailed(query, error.message, generation)),
    ),
  );
});

/** Refreshes the badge; a failure keeps the count shown. */
export const loadUnread = Effect.fn("tasks.loadUnread")(function* () {
  const request = beginSnapshotRequest();

  yield* api.taskUnread().pipe(
    Effect.tap((unread) => Effect.sync(() => mutations.landTaskUnread(unread, request))),
    Effect.catch((error) => Effect.logWarning("tasks: count refresh failed", error.message)),
  );
});

export const markRead = Effect.fn("tasks.markRead")(function* (ids: readonly number[]) {
  for (let at = 0; at < ids.length; at += READ_LIMIT) {
    const some = ids.slice(at, at + READ_LIMIT);
    const request = beginSnapshotRequest();
    const unread = yield* api.readTasks(some);

    mutations.landTasksRead(some);
    mutations.landTaskUnread(unread, request);
  }
});

/** Actions on one item go one at a time. */
const serial = keyedSerial<number>();

/**
 * Per item, an action whose outcome never came back, and its key. Sent again as it was, it
 * carries the same key, so an answer the server did post isn't posted twice.
 */
const unsettled = new Map<number, { readonly payload: string; readonly key: string }>();

function outcomeUnknown(error: { readonly _tag: string }): boolean {
  return Predicate.isTagged(error, "NetworkError") || Predicate.isTagged(error, "ServerError");
}

/** Answers, closes or reopens an item. Fails with the server's error, nothing posted. */
export const act = Effect.fn("tasks.act")(function* (taskId: number, request: ActOnTask) {
  return yield* serial.run(
    taskId,
    Effect.gen(function* () {
      const payload = JSON.stringify(request);
      const held = unsettled.get(taskId);
      const key = held?.payload === payload ? held.key : uuid7(yield* Clock.currentTimeMillis);

      unsettled.set(taskId, { payload, key });

      const result = yield* api.actOnTask(taskId, request, key).pipe(
        Effect.tapError((error) =>
          Effect.sync(() => {
            if (!outcomeUnknown(error)) {
              unsettled.delete(taskId);
            }

            mutations.markTasksChanged();
          }),
        ),
      );

      unsettled.delete(taskId);
      mutations.landTaskItem(result.item);
      mutations.markTasksChanged();

      return result;
    }),
  );
});

/** Puts an item before or after another in the viewer's own order, at once. */
export const move = Effect.fn("tasks.move")(function* (
  query: TaskQuery,
  taskId: number,
  place: "before" | "after",
  otherId: number,
) {
  yield* moves
    .run(
      "order",
      Effect.gen(function* () {
        const { orderVersion } = taskListOf(store.getState(), query);

        const order = yield* api.moveTask(
          taskId,
          place === "before"
            ? { orderVersion, beforeId: otherId }
            : { orderVersion, afterId: otherId },
        );

        mutations.landTaskOrder(query, order.orderVersion);
      }),
      () => mutations.showTaskMove(query, taskId, place, otherId),
    )
    .pipe(
      Effect.onExit((exit) =>
        Effect.sync(() => {
          if (Exit.isFailure(exit) || !moves.hasPending("order")) {
            mutations.markTasksChanged();
          }
        }),
      ),
    );
});
