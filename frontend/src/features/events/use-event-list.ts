import { useEffect, useRef, useState } from "react";
import type { EventList } from "../../gen/EventList.ts";
import { actions, type EventSection, withMoreEvents } from "../../sync/runtime.ts";
import { type Loaded, useLoad } from "./use-load.ts";

/** The next page of a section, for the list as `read`: on its way, or failed. */
interface NextEvents {
  readonly read: EventList;
  readonly section: EventSection;
  readonly before: string;
  readonly state: "loading" | "failed";
}

/**
 * A room's events, a page of each section at a time. `loadMore` adds a section's next page to what
 * was read; reading again (`reload`, `refresh`) reads as many rows as are shown.
 */
export function useEventList(roomId: number) {
  const { state, reload, refresh } = useLoad(`${roomId}`, (): Promise<EventList> =>
    actions.events.list(roomId, {
      upcoming: list?.upcoming.length ?? 0,
      past: list?.past.length ?? 0,
      cancelled: list?.cancelled.length ?? 0,
    }),
  );

  const read: EventList | null = state.status === "ready" ? state.value : null;
  // What was read, with the pages added to it since.
  const [longer, setLonger] = useState<{ read: EventList; list: EventList } | null>(null);
  const [next, setNext] = useState<NextEvents | null>(null);
  const list: EventList | null = longer !== null && longer.read === read ? longer.list : read;
  const latest = useRef(read);

  useEffect(() => {
    latest.current = read;
  }, [read]);

  const shown: Loaded<EventList> =
    state.status === "ready" && list !== null ? { status: "ready", value: list } : state;

  /** Where a section's next page stands; `null` when there is none. */
  const moreOf = (section: EventSection) => {
    const cursor = list?.nextCursors[section] ?? null;

    return cursor === null
      ? null
      : {
          cursor,
          state:
            next?.read === read && next?.section === section && next.before === cursor
              ? next.state
              : ("idle" as const),
        };
  };

  const loadMore = (section: EventSection) => {
    const more = moreOf(section);

    if (read === null || more === null || more.state === "loading") {
      return;
    }

    const before = more.cursor;

    const settle = (settled: NextEvents | null) =>
      setNext((held) =>
        held?.read === read && held.section === section && held.before === before ? settled : held,
      );

    setNext({ read, section, before, state: "loading" });
    actions.events.more(roomId, section, before).then(
      (page) => {
        settle(null);

        // Read again meanwhile: the page belongs to a list no longer shown, and is asked for again
        // if it's still the next one.
        if (latest.current !== read) {
          return;
        }

        setLonger((held) => {
          const current = held !== null && held.read === read ? held.list : read;

          return current.nextCursors[section] === before
            ? { read, list: withMoreEvents(current, section, page) }
            : held;
        });
      },
      () => settle({ read, section, before, state: "failed" }),
    );
  };

  return { state: shown, reload, refresh, moreOf, loadMore };
}
