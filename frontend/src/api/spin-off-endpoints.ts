/**
 * Spin-off thread endpoints: create, list for thread or message, rename, and share back to parent.
 */
import { Effect } from "effect";
import type { CreateSpinOff } from "../gen/CreateSpinOff.ts";
import type { SpinOffCreated } from "../gen/SpinOffCreated.ts";
import type { SpinOffItem } from "../gen/SpinOffItem.ts";
import type { SpinOffList } from "../gen/SpinOffList.ts";
import type { SpinOffShared } from "../gen/SpinOffShared.ts";
import { call, get, wire } from "./call.ts";

/** `POST /rooms/:roomId/spin_offs` */
export const createSpinOff = Effect.fn("api.createSpinOff")(function* (
  roomId: number,
  body: CreateSpinOff,
) {
  return yield* call(
    { method: "POST", path: `/rooms/${roomId}/spin_offs`, body },
    wire<SpinOffCreated>(),
  );
});

/** `GET /threads/:threadId/spin_offs` */
export const threadSpinOffs = Effect.fn("api.threadSpinOffs")(function* (threadId: number) {
  return yield* call(get(`/threads/${threadId}/spin_offs`), wire<SpinOffList>());
});

/** `GET /messages/:messageId/spin_offs` */
export const messageSpinOffs = Effect.fn("api.messageSpinOffs")(function* (messageId: number) {
  return yield* call(get(`/messages/${messageId}/spin_offs`), wire<SpinOffList>());
});

/** `PATCH /messages/:messageId/spin_off` */
export const renameSpinOff = Effect.fn("api.renameSpinOff")(function* (
  messageId: number,
  title: string,
) {
  return yield* call(
    { method: "PATCH", path: `/messages/${messageId}/spin_off`, body: { title } },
    wire<SpinOffItem>(),
  );
});

/** `POST /spin_offs/:id/share_to_parent` */
export const shareSpinOffToParent = Effect.fn("api.shareSpinOffToParent")(function* (
  spinOffId: number,
  messageId: number,
) {
  return yield* call(
    { method: "POST", path: `/spin_offs/${spinOffId}/share_to_parent`, body: { messageId } },
    wire<SpinOffShared>(),
  );
});
