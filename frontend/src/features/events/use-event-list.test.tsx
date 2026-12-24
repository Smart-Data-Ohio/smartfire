import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ChannelEvent } from "../../gen/ChannelEvent.ts";
import type { EventList } from "../../gen/EventList.ts";
import { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { useEventList } from "./use-event-list.ts";

const ROOM = 1;

const event = (id: number): ChannelEvent => ({
  id,
  roomId: ROOM,
  title: `Event ${id}`,
  startsAt: "2026-10-06T14:00:00.000000Z",
  endsAt: null,
  timeZone: "America/New_York",
  zoneLabel: "10:00 AM EDT",
  organizerName: "Riel",
  venue: null,
  counts: { going: 0, maybe: 0, declined: 0 },
  recurrenceLabel: null,
  remainingOccurrences: null,
  cancelled: false,
  series: false,
});

const upcoming = (ids: readonly number[], nextCursor: string | null): EventList => ({
  roomId: ROOM,
  roomName: "general",
  roomKind: "open",
  mayCreate: true,
  upcoming: ids.map(event),
  past: [],
  cancelled: [],
  totals: { upcoming: 3, past: 0, cancelled: 0 },
  nextCursors: { upcoming: nextCursor, past: null, cancelled: null },
});

const mount = async () => {
  const { result } = renderHook(() => useEventList(ROOM));

  await waitFor(() => expect(result.current.state.status).toBe("ready"));

  const ids = () =>
    result.current.state.status === "ready"
      ? result.current.state.value.upcoming.map(({ id }) => id)
      : null;

  return { result, ids };
};

afterEach(() => vi.restoreAllMocks());

describe("useEventList", () => {
  it("adds a section's next page, and reads again as many rows as are shown", async () => {
    const list = vi.spyOn(actions.events, "list").mockResolvedValue(upcoming([1, 2], "c1"));

    vi.spyOn(actions.events, "more").mockResolvedValue(upcoming([2, 3], null));

    const { result, ids } = await mount();

    act(() => result.current.loadMore("upcoming"));
    expect(result.current.moreOf("upcoming")?.state).toBe("loading");
    await waitFor(() => expect(ids()).toEqual([1, 2, 3]));
    expect(result.current.moreOf("upcoming")).toBeNull();

    list.mockResolvedValue(upcoming([1, 3, 4], null));
    act(() => result.current.refresh());
    expect(list).toHaveBeenLastCalledWith(ROOM, { upcoming: 3, past: 0, cancelled: 0 });
    await waitFor(() => expect(ids()).toEqual([1, 3, 4]));
  });

  it("asks for the next page again when the list was read again before it came", async () => {
    const late = Promise.withResolvers<EventList>();

    const list = vi.spyOn(actions.events, "list").mockResolvedValue(upcoming([1, 2], "c1"));

    vi.spyOn(actions.events, "more")
      .mockReturnValueOnce(late.promise)
      .mockResolvedValueOnce(upcoming([3], null));

    const { result, ids } = await mount();

    act(() => result.current.loadMore("upcoming"));
    list.mockResolvedValue(upcoming([1, 9], "c1"));
    act(() => result.current.refresh());
    await waitFor(() => expect(ids()).toEqual([1, 9]));
    await act(async () => late.resolve(upcoming([3], null)));

    expect(ids()).toEqual([1, 9]);
    expect(result.current.moreOf("upcoming")?.state).toBe("idle");

    act(() => result.current.loadMore("upcoming"));
    await waitFor(() => expect(ids()).toEqual([1, 9, 3]));
  });

  it("says nothing of a page that failed after the list was read again", async () => {
    const late = Promise.withResolvers<EventList>();

    const list = vi.spyOn(actions.events, "list").mockResolvedValue(upcoming([1, 2], "c1"));

    vi.spyOn(actions.events, "more").mockReturnValueOnce(late.promise);

    const { result, ids } = await mount();

    act(() => result.current.loadMore("upcoming"));
    list.mockResolvedValue(upcoming([1, 9], "c1"));
    act(() => result.current.refresh());
    await waitFor(() => expect(ids()).toEqual([1, 9]));
    await act(async () => late.reject(new ActionError("NetworkError", "Offline", {})));

    expect(result.current.moreOf("upcoming")?.state).toBe("idle");
  });

  it("keeps asking for a page of the list read again when the earlier one fails", async () => {
    const [late, current] = [
      Promise.withResolvers<EventList>(),
      Promise.withResolvers<EventList>(),
    ];

    const list = vi.spyOn(actions.events, "list").mockResolvedValue(upcoming([1, 2], "c1"));

    vi.spyOn(actions.events, "more")
      .mockReturnValueOnce(late.promise)
      .mockReturnValueOnce(current.promise);

    const { result, ids } = await mount();

    act(() => result.current.loadMore("upcoming"));
    list.mockResolvedValue(upcoming([1, 9], "c1"));
    act(() => result.current.refresh());
    await waitFor(() => expect(ids()).toEqual([1, 9]));
    expect(result.current.moreOf("upcoming")?.state).toBe("idle");

    act(() => result.current.loadMore("upcoming"));
    await act(async () => late.reject(new ActionError("NetworkError", "Offline", {})));
    expect(result.current.moreOf("upcoming")?.state).toBe("loading");

    await act(async () => current.resolve(upcoming([3], null)));
    expect(ids()).toEqual([1, 9, 3]);
  });

  it("keeps the rows when the next page fails, and tries again", async () => {
    vi.spyOn(actions.events, "list").mockResolvedValue(upcoming([1, 2], "c1"));
    vi.spyOn(actions.events, "more")
      .mockRejectedValueOnce(new ActionError("NetworkError", "Offline", {}))
      .mockResolvedValueOnce(upcoming([3], null));

    const { result, ids } = await mount();

    act(() => result.current.loadMore("upcoming"));
    await waitFor(() => expect(result.current.moreOf("upcoming")?.state).toBe("failed"));
    expect(ids()).toEqual([1, 2]);

    act(() => result.current.loadMore("upcoming"));
    await waitFor(() => expect(ids()).toEqual([1, 2, 3]));
  });
});
