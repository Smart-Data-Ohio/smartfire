import { afterEach, expect, it } from "vitest";
import {
  ACTIVITY_STASH_MS,
  noteLastInput,
  stashActivity,
  takeStashedActivity,
} from "./auto-reload-activity.ts";

const KEY = "smartfire:auto-reload-activity";

afterEach(() => {
  sessionStorage.clear();
  noteLastInput(null);
});

it("carries when the tab was last used across an automatic reload, once", () => {
  noteLastInput(1_000);
  stashActivity(50_000);

  expect(takeStashedActivity(50_000 + ACTIVITY_STASH_MS)).toEqual({ lastInputAt: 1_000 });
  expect(takeStashedActivity(50_000 + ACTIVITY_STASH_MS)).toBeNull();
  expect(sessionStorage.getItem(KEY)).toBeNull();
});

it("carries that a tab was never used", () => {
  stashActivity(50_000);

  expect(takeStashedActivity(50_001)).toEqual({ lastInputAt: null });
});

it("drops a stash that a later load finds, such as a reload by hand", () => {
  noteLastInput(1_000);
  stashActivity(50_000);

  expect(takeStashedActivity(50_001 + ACTIVITY_STASH_MS)).toBeNull();
  expect(sessionStorage.getItem(KEY)).toBeNull();
  expect(ACTIVITY_STASH_MS).toBe(300_000);
});

it("still counts when the next page took minutes to connect, as during a deploy", () => {
  noteLastInput(1_000);
  stashActivity(50_000);

  expect(takeStashedActivity(50_000 + 240_000)).toEqual({ lastInputAt: 1_000 });
});

it.each([
  "",
  "{",
  "null",
  "[]",
  '{"lastInputAt":1}',
  '{"savedAt":"50000","lastInputAt":1}',
  '{"savedAt":50000}',
  '{"savedAt":50000,"lastInputAt":"1"}',
  '{"savedAt":60000,"lastInputAt":1}',
])("ignores %s, which no reload of this build wrote", (raw) => {
  sessionStorage.setItem(KEY, raw);

  expect(takeStashedActivity(50_001)).toBeNull();
  expect(sessionStorage.getItem(KEY)).toBeNull();
});
