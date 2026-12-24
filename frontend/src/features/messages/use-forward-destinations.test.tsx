import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { ForwardDestination } from "../../gen/ForwardDestination.ts";
import { ActionError } from "../../sync/run.ts";
import { actions } from "../../sync/runtime.ts";
import { useForwardDestinations } from "./use-forward-destinations.ts";

const room = (
  roomId: number,
  name: string,
  threads: readonly (readonly [number, string])[] = [],
  nextCursor: string | null = null,
): ForwardDestination => ({
  roomId,
  name,
  direct: false,
  threads: threads.map(([id, title]) => ({ id, name: title, status: "active" })),
  nextCursor,
});

const mount = (query = "") =>
  renderHook((props: { query: string }) => useForwardDestinations(props.query), {
    initialProps: { query },
  });

afterEach(() => vi.restoreAllMocks());

describe("useForwardDestinations", () => {
  it("only filters what's here when that is every thread", async () => {
    const ask = vi.spyOn(actions.messages, "forwardDestinations").mockResolvedValue({
      destinations: [room(1, "general", [[7, "Launch"]]), room(2, "design")],
    });

    const { result, rerender } = mount();

    await waitFor(() => expect(result.current.shown).toHaveLength(2));
    rerender({ query: "launch" });

    expect(result.current.shown.map(({ roomId }) => roomId)).toEqual([1]);
    expect(result.current.loading).toBe(false);
    expect(ask).toHaveBeenCalledTimes(1);
  });

  it("asks the server for a search when a room has more threads than are here", async () => {
    const ask = vi
      .spyOn(actions.messages, "forwardDestinations")
      .mockResolvedValueOnce({
        destinations: [room(1, "general", [[7, "Launch"]], "c1"), room(2, "Old launches")],
      })
      .mockResolvedValueOnce({
        destinations: [
          room(1, "general", [
            [7, "Launch"],
            [3, "First launch"],
          ]),
          room(2, "Old launches"),
        ],
      });

    const { result, rerender } = mount();

    await waitFor(() => expect(result.current.shown).toHaveLength(2));
    rerender({ query: "Launch" });

    // What's here shows while the server looks.
    expect(result.current.shown[0]?.threads.map(({ id }) => id)).toEqual([7]);
    expect(result.current.loading).toBe(true);
    await waitFor(() =>
      expect(result.current.shown[0]?.threads.map(({ id }) => id)).toEqual([7, 3]),
    );
    expect(result.current.loading).toBe(false);
    expect(ask.mock.calls).toEqual([[{}], [{ query: "launch" }]]);
  });

  it("loads a room's next threads", async () => {
    const first = room(1, "general", [[7, "Launch"]], "c1");

    const ask = vi
      .spyOn(actions.messages, "forwardDestinations")
      .mockResolvedValueOnce({ destinations: [first, room(2, "design")] })
      .mockResolvedValueOnce({ destinations: [room(1, "general", [[3, "Older"]])] });

    const { result } = mount();

    await waitFor(() => expect(result.current.loadThreads).not.toBeNull());
    act(() => result.current.loadThreads?.(first));
    expect(result.current.loadingThreads.has(1)).toBe(true);
    await waitFor(() =>
      expect(result.current.shown[0]?.threads.map(({ id }) => id)).toEqual([7, 3]),
    );
    expect(result.current.shown[0]?.nextCursor).toBeNull();
    expect(result.current.shown[1]?.roomId).toBe(2);
    expect(ask).toHaveBeenLastCalledWith({ query: "", roomId: 1, before: "c1" });
  });

  it("keeps a search's failure when an earlier search answers after it", async () => {
    const earlier = Promise.withResolvers<{ destinations: ForwardDestination[] }>();

    const ask = vi
      .spyOn(actions.messages, "forwardDestinations")
      .mockResolvedValueOnce({ destinations: [room(1, "general", [[7, "Launch"]], "c1")] })
      .mockReturnValueOnce(earlier.promise)
      .mockRejectedValueOnce(new ActionError("NetworkError", "Offline", {}));

    const { result, rerender } = mount();

    await waitFor(() => expect(result.current.shown).toHaveLength(1));
    rerender({ query: "lau" });
    await waitFor(() => expect(ask).toHaveBeenCalledTimes(2));
    rerender({ query: "launch" });
    await waitFor(() => expect(result.current.error).toBe("Offline"));
    await act(async () => earlier.resolve({ destinations: [] }));

    expect(result.current.error).toBe("Offline");
    expect(result.current.loading).toBe(false);
  });

  it("looks again when a failed search is typed again", async () => {
    const again = Promise.withResolvers<{ destinations: ForwardDestination[] }>();

    vi.spyOn(actions.messages, "forwardDestinations")
      .mockResolvedValueOnce({ destinations: [room(1, "general", [[7, "Launch"]], "c1")] })
      .mockRejectedValueOnce(new ActionError("NetworkError", "Offline", {}))
      .mockReturnValueOnce(again.promise);

    const { result, rerender } = mount();

    await waitFor(() => expect(result.current.shown).toHaveLength(1));
    rerender({ query: "launch" });
    await waitFor(() => expect(result.current.error).toBe("Offline"));
    rerender({ query: "" });
    rerender({ query: "launch" });
    await waitFor(() => expect(result.current.error).toBeNull());
    expect(result.current.loading).toBe(true);

    await act(async () => again.resolve({ destinations: [room(1, "general", [[3, "Launch 1"]])] }));
    expect(result.current.shown[0]?.threads.map(({ id }) => id)).toEqual([3]);
  });

  it("asks the server for any word", async () => {
    vi.spyOn(actions.messages, "forwardDestinations")
      .mockResolvedValueOnce({ destinations: [room(1, "general", [[7, "Launch"]], "c1")] })
      .mockResolvedValueOnce({ destinations: [room(1, "general", [[3, "The constructor"]])] });

    const { result, rerender } = mount();

    await waitFor(() => expect(result.current.shown).toHaveLength(1));
    rerender({ query: "constructor" });
    await waitFor(() => expect(result.current.shown[0]?.threads.map(({ id }) => id)).toEqual([3]));
  });

  it("says why the conversations didn't load, and tries again", async () => {
    vi.spyOn(actions.messages, "forwardDestinations")
      .mockRejectedValueOnce(new ActionError("NetworkError", "Offline", {}))
      .mockResolvedValueOnce({ destinations: [room(1, "general")] });

    const { result } = mount();

    await waitFor(() => expect(result.current.error).toBe("Offline"));
    act(() => result.current.retry());
    await waitFor(() => expect(result.current.shown).toHaveLength(1));
    expect(result.current.error).toBeNull();
  });
});
