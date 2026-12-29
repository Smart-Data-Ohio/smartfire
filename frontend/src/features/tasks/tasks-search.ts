/** The Tasks page's URL query, parsed in the route tree (the page itself loads lazily). */
import type { TaskSort } from "../../gen/TaskSort.ts";
import type { TaskQuery } from "../../store/tasks.ts";

export interface RawTasksSearch {
  readonly tab?: unknown;
  readonly sort?: unknown;
  readonly direction?: unknown;
}

/** Each part is left out until chosen; `taskQueryOf` has the defaults. */
export interface TasksSearch {
  readonly tab?: "archived" | undefined;
  readonly sort?: TaskSort | undefined;
  readonly direction?: "asc" | "desc" | undefined;
}

const SORTS: readonly TaskSort[] = ["manual", "latest", "channel", "agent"];

/** Reads `?tab=&sort=&direction=`; anything unknown is left out. */
export function parseTasksSearch(search: RawTasksSearch): TasksSearch {
  const direction = search.direction;

  return {
    tab: search.tab === "archived" ? "archived" : undefined,
    sort: SORTS.find((sort) => sort === search.sort),
    direction: direction === "asc" || direction === "desc" ? direction : undefined,
  };
}

/** The list a query names: the viewer's own order, and the archive newest first. */
export function taskQueryOf({ tab, sort: chosen, direction }: TasksSearch): TaskQuery {
  const archived = tab === "archived";
  const sort = chosen ?? (archived ? "latest" : "manual");

  return {
    archived,
    sort,
    direction: sort === "manual" ? "asc" : (direction ?? (sort === "latest" ? "desc" : "asc")),
  };
}
