import { act, cleanup, render } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { useToday } from "./use-today.ts";

let renders = 0;

let seen: number | null = null;

function Probe() {
  renders += 1;
  seen = useToday();

  return null;
}

beforeEach(() => {
  renders = 0;
  seen = null;
  vi.useFakeTimers();
  vi.setSystemTime(new Date(2026, 11, 14, 23, 58));
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

it("holds the start of the day until midnight, then moves to the next", () => {
  render(<Probe />);
  expect(seen).toBe(new Date(2026, 11, 14).getTime());
  const before = renders;

  act(() => vi.advanceTimersByTime(60_000));
  expect(renders).toBe(before);

  act(() => vi.advanceTimersByTime(60_001));
  expect(seen).toBe(new Date(2026, 11, 15).getTime());
  expect(renders).toBe(before + 1);
});

it("catches up on focus when the midnight timer was held back", () => {
  render(<Probe />);
  const before = renders;

  act(() => {
    window.dispatchEvent(new Event("focus"));
  });
  expect(renders).toBe(before);

  vi.setSystemTime(new Date(2026, 11, 16, 9, 0));
  act(() => {
    window.dispatchEvent(new Event("focus"));
  });
  expect(seen).toBe(new Date(2026, 11, 16).getTime());
});
