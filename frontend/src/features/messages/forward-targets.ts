import type { ForwardDestination } from "../../gen/ForwardDestination.ts";
import type { ForwardTarget } from "../../gen/ForwardTarget.ts";
import type { ForwardThread } from "../../gen/ForwardThread.ts";

/** A forward goes to 1 to 5 places (`message_forwards#create`). */
export const MAX_FORWARDS = 5;

/** A stable key for a destination: `12` for a room, `12:7` for a thread in it. */
export function targetKey(target: ForwardTarget): string {
  return target.threadId === null ? `${target.roomId}` : `${target.roomId}:${target.threadId}`;
}

/** A ticked place: a room, or a thread as the picker listed it. */
export interface ForwardChoice {
  readonly roomId: number;
  readonly thread: ForwardThread | null;
}

export const choiceTarget = ({ roomId, thread }: ForwardChoice): ForwardTarget => ({
  roomId,
  threadId: thread?.id ?? null,
});

/**
 * `destinations` with every ticked thread under its room. A search finds threads past the ones
 * listed without it, and those stay in reach to untick once the search is cleared.
 */
export function withChosenThreads(
  destinations: readonly ForwardDestination[],
  chosen: readonly ForwardChoice[],
): readonly ForwardDestination[] {
  return destinations.map((destination) => {
    const listed = new Set(destination.threads.map((thread) => thread.id));

    const missing = chosen.flatMap(({ roomId, thread }) =>
      roomId === destination.roomId && thread !== null && !listed.has(thread.id) ? [thread] : [],
    );

    return missing.length === 0
      ? destination
      : { ...destination, threads: [...destination.threads, ...missing] };
  });
}

/**
 * The destinations matching `query` (case-insensitive, on the room's or a thread's name). A room
 * that matches keeps all its threads; otherwise only its matching threads show, under it.
 */
export function filterDestinations(
  destinations: readonly ForwardDestination[],
  query: string,
): ForwardDestination[] {
  const needle = query.trim().toLowerCase();

  if (needle === "") {
    return [...destinations];
  }

  return destinations.flatMap((destination) => {
    if (destination.name.toLowerCase().includes(needle)) {
      return [destination];
    }

    const threads = destination.threads.filter((thread) =>
      thread.name.toLowerCase().includes(needle),
    );

    return threads.length === 0 ? [] : [{ ...destination, threads }];
  });
}

/**
 * `destinations` with the room's threads after `before` (`page`, the server's answer about that
 * room) at the end of its own; unchanged when the room's list no longer ends there.
 */
export function withMoreThreads(
  destinations: readonly ForwardDestination[],
  roomId: number,
  before: string,
  page: readonly ForwardDestination[],
): readonly ForwardDestination[] {
  const more = page.find((destination) => destination.roomId === roomId);

  return destinations.map((destination) => {
    if (destination.roomId !== roomId || destination.nextCursor !== before) {
      return destination;
    }

    const held = new Set(destination.threads.map((thread) => thread.id));
    const added = (more?.threads ?? []).filter((thread) => !held.has(thread.id));

    return {
      ...destination,
      threads: [...destination.threads, ...added],
      nextCursor: more?.nextCursor ?? null,
    };
  });
}
