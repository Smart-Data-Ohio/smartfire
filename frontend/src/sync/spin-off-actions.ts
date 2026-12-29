/** Spin-off thread operations, and the live `thread_spin_offs.updated` watch. */
import { Effect } from "effect";
import * as api from "../api/spin-off-endpoints.ts";
import type { CreateSpinOff } from "../gen/CreateSpinOff.ts";
import type { SyncEvent } from "../gen/SyncEvent.ts";
import { mutations } from "../store/store.ts";

export const create = (roomId: number, body: CreateSpinOff) => api.createSpinOff(roomId, body);

export const forThread = (threadId: number) => api.threadSpinOffs(threadId);

export const forMessage = (messageId: number) => api.messageSpinOffs(messageId);

export const rename = Effect.fn("spinOffs.rename")(function* (messageId: number, title: string) {
  const renamed = yield* api.renameSpinOff(messageId, title);

  mutations.setSpinOffTitle(messageId, renamed.title);

  return renamed;
});

export const shareToParent = (spinOffId: number, messageId: number) =>
  api.shareSpinOffToParent(spinOffId, messageId);

export function spinOffsUpdatedFor(events: readonly SyncEvent[], threadId: number): boolean {
  return events.some(
    (event) => event.type === "thread_spin_offs.updated" && event.data.threadId === threadId,
  );
}
