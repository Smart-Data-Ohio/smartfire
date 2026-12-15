import { setFlagsFromString } from "node:v8";
import { runInNewContext } from "node:vm";
import { renderHook } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { messageFixture, pageFixture } from "../api/testing.ts";
import { mutations, store, useMessagesIn } from "./store.ts";

setFlagsFromString("--expose-gc");

// SAFETY: with `--expose-gc` set, every new context defines `gc` as a no-argument function.
const gc = runInNewContext("gc") as () => void;

afterEach(() => mutations.reset());

/** Collects garbage once the current job (which keeps every `WeakRef` target alive) is over. */
async function collected(ref: WeakRef<object>): Promise<boolean> {
  for (let attempt = 0; attempt < 5; attempt += 1) {
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    gc();

    if (ref.deref() === undefined) return true;
  }

  return false;
}

/** Room `roomId`'s window: `count` messages from `first`, the newest page. */
function loadRoom(roomId: number, first: number, count: number) {
  const messages = Array.from({ length: count }, (_, index) =>
    messageFixture(first + index, roomId),
  );

  mutations.applyPage(roomId, pageFixture(messages, null, null), "replace");
}

it("picks a timeline's messages and keeps the record while none of them changes", () => {
  loadRoom(1, 1, 3);
  const ids = store.getState().timelines[1]?.ids ?? [];
  const view = renderHook(() => useMessagesIn(ids));
  const first = view.result.current;

  expect(Object.keys(first).map(Number)).toEqual([1, 2, 3]);

  loadRoom(2, 100, 3);
  view.rerender();
  expect(view.result.current).toBe(first);

  view.unmount();
});

it("keeps no message map once the timelines that read it unmount and the store moves on", async () => {
  // Timelines open and close; their windows stay in the store.
  for (let room = 1; room <= 5; room += 1) {
    loadRoom(room, room * 100, 40);
    const ids = store.getState().timelines[room]?.ids ?? [];
    renderHook(() => useMessagesIn(ids)).unmount();
  }

  const read = new WeakRef(store.getState().messages);

  loadRoom(6, 600, 40);

  expect(await collected(read)).toBe(true);
});
