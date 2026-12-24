/** The Threads pane's tabs and which threads each one lists. */
import type { RoomThreadList, Thread, ThreadFilter, ThreadMembership } from "../../store/model.ts";
import { byActivity } from "../../store/threads.ts";

/** Each is one of the server's filters. */
export type ThreadTab = Exclude<ThreadFilter, "locked">;

export const THREAD_TABS: readonly { readonly value: ThreadTab; readonly label: string }[] = [
  { value: "active", label: "Active" },
  { value: "following", label: "Following" },
  { value: "closed", label: "Closed" },
  { value: "all", label: "All" },
];

export function isThreadTab(value: string): value is ThreadTab {
  return THREAD_TABS.some((tab) => tab.value === value);
}

export interface ThreadListInput {
  readonly roomId: number;
  readonly list: RoomThreadList | undefined;
  readonly threads: Readonly<Record<number, Thread>>;
  readonly memberships: Readonly<Record<number, ThreadMembership | null>>;
}

export interface ThreadListView {
  readonly status: "loading" | "ready" | "error";
  readonly threads: readonly Thread[];
  /** The next page, when the server has one. */
  readonly more: { readonly cursor: string; readonly state: RoomThreadList["more"] } | null;
}

/** The room's threads the viewer follows, of the ones here: `listed`, and any followed since. */
function followed({ roomId, threads, memberships }: ThreadListInput, listed: readonly number[]) {
  const follows = (id: number) => memberships[id]?.involvement === "everything";

  const known = Object.values(threads).flatMap(({ id, roomId: room }) =>
    room === roomId && follows(id) ? [id] : [],
  );

  return [...new Set([...listed.filter(follows), ...known])].sort(byActivity(threads));
}

/**
 * The threads a tab shows, most recently active first (the store keeps that order). A list
 * loaded for another filter doesn't count: the tab reads as loading until its own lands.
 */
export function visibleThreads(tab: ThreadTab, input: ThreadListInput): ThreadListView {
  const { list, threads } = input;

  if (list === undefined || list.filter !== tab) {
    return { status: "loading", threads: [], more: null };
  }

  const ids = tab === "following" ? followed(input, list.ids) : list.ids;
  const rows = ids.flatMap((id) => threads[id] ?? []);

  // No next page is asked for during a reload, which may change where it starts. After a failed
  // one the list has to be read again first.
  const reload = { idle: null, loading: "loading", ready: null, error: "failed" } as const;
  const state = reload[list.status] ?? list.more;
  const more = list.nextCursor === null ? null : { cursor: list.nextCursor, state };

  if (list.status === "error") {
    return { status: "error", threads: rows, more };
  }

  // A reload keeps the rows it had; only an empty list waits on the skeleton.
  return {
    status: list.status === "ready" || rows.length > 0 ? "ready" : "loading",
    threads: rows,
    more,
  };
}

/** What an empty tab says. */
export const EMPTY_TAB_TEXT = {
  active: "No active threads. Start one from any message with Reply in thread.",
  following: "You aren't following any threads. Follow one to hear about every reply.",
  closed: "No closed threads.",
  all: "No threads in this channel yet.",
} as const satisfies Record<ThreadTab, string>;
