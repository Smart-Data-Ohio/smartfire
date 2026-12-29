import { useCallback, useEffect, useMemo } from "react";
import type { AgentApproval } from "../../gen/AgentApproval.ts";
import { useListReload } from "../../store/list-reload.ts";
import { useStore } from "../../store/store.ts";
import { taskBadge, type TaskListState, taskListOf, type TaskQuery } from "../../store/tasks.ts";
import { actions } from "../../sync/runtime.ts";
import type { PagedState } from "../destinations/paged-list.tsx";

/** How long seen items gather before one request marks them read. */
const READ_BATCH_MS = 400;

const nothing = () => undefined;

export interface TaskListView extends PagedState {
  readonly list: TaskListState;
  /** The requests the list came with, as they are now. */
  readonly approvals: readonly AgentApproval[];
}

/** One tab in one order, loaded each time it's shown and again for each change heard of. */
export function useTaskList({ archived, sort, direction }: TaskQuery): TaskListView {
  const query = useMemo(() => ({ archived, sort, direction }), [archived, sort, direction]);
  const list = useStore((state) => taskListOf(state, query));
  const mark = useStore((state) => state.tasks.mark);
  const items = useStore((state) => state.approvals.items);
  const load = useCallback(() => void actions.tasks.load(query), [query]);

  useListReload(
    { idle: list.status === "idle", staleMark: list.mark === mark ? null : mark },
    load,
    true,
  );

  return useMemo(
    () => ({
      list,
      approvals: list.approvalIds.flatMap((id) => items[id] ?? []),
      status: list.status,
      error: list.error,
      loadingMore: false,
      hasMore: false,
      loadMore: nothing,
      reload: load,
      retry: load,
    }),
    [list, items, load],
  );
}

/** What waits in Tasks: items not seen and requests to decide. Read again for each change. */
export function useTaskBadge(): number {
  const count = useStore((state) => taskBadge(state.tasks.unread));
  const mark = useStore((state) => state.tasks.mark);

  useEffect(() => void actions.tasks.loadUnread(), [mark]);

  return count;
}

/** Collects the items seen and marks them read together, once the page is in front. */
export function useMarkSeen(): (taskId: number) => void {
  const seen = useMemo(() => {
    const waiting = new Set<number>();
    let timer: number | undefined;

    const flush = () => {
      timer = undefined;

      if (document.hidden || waiting.size === 0) {
        return;
      }

      const ids = [...waiting];

      waiting.clear();
      // An item that stays unread is marked the next time it's shown.
      actions.tasks.markRead(ids).catch(nothing);
    };

    return {
      add: (taskId: number) => {
        waiting.add(taskId);
        timer ??= window.setTimeout(flush, READ_BATCH_MS);
      },
      flush,
      stop: () => window.clearTimeout(timer),
    };
  }, []);

  useEffect(() => {
    document.addEventListener("visibilitychange", seen.flush);

    return () => {
      document.removeEventListener("visibilitychange", seen.flush);
      seen.stop();
      seen.flush();
    };
  }, [seen]);

  return seen.add;
}
