import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { settings } from "../../sync/settings.ts";
import { pageExit } from "./auth-navigation.ts";
import { useConnectGoogle } from "./connect-google.ts";

const LOCATION = "https://accounts.google.com/o/oauth2/v2/auth?state=fixture";

let assign = vi.spyOn(pageExit, "assign");

beforeEach(() => {
  assign = vi.spyOn(pageExit, "assign").mockImplementation(() => undefined);
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("connecting Google", () => {
  it("holds the click guard for the whole navigation to Google, however long it takes", async () => {
    vi.useFakeTimers();

    const connect = vi
      .spyOn(settings, "connectGoogle")
      .mockResolvedValue({ kind: "navigate", location: LOCATION });

    const { result } = renderHook(() => useConnectGoogle());

    await act(async () => result.current(false));
    expect(assign).toHaveBeenCalledWith(LOCATION);

    await act(async () => {
      vi.advanceTimersByTime(60_000);
    });
    await act(async () => result.current(true));
    expect(connect).toHaveBeenCalledTimes(1);

    // Back from Google (bfcache) the member may try again.
    await act(async () => {
      window.dispatchEvent(new Event("pageshow"));
    });
    await act(async () => result.current(true));
    expect(connect).toHaveBeenCalledTimes(2);
  });

  it("releases the guard when the request fails", async () => {
    const connect = vi
      .spyOn(settings, "connectGoogle")
      .mockRejectedValueOnce(new Error("offline"))
      .mockResolvedValue({ kind: "navigate", location: LOCATION });

    const { result } = renderHook(() => useConnectGoogle());

    await act(async () => result.current(false));
    await act(async () => result.current(false));
    expect(connect).toHaveBeenCalledTimes(2);
    expect(assign).toHaveBeenCalledTimes(1);
  });
});
