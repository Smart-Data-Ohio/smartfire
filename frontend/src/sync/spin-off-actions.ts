/** Spin-off thread operations. */
import * as api from "../api/spin-off-endpoints.ts";
import type { CreateSpinOff } from "../gen/CreateSpinOff.ts";

export const create = (roomId: number, body: CreateSpinOff) => api.createSpinOff(roomId, body);

export const forThread = (threadId: number) => api.threadSpinOffs(threadId);

export const forMessage = (messageId: number) => api.messageSpinOffs(messageId);

export const rename = (messageId: number, title: string) => api.renameSpinOff(messageId, title);

export const shareToParent = (spinOffId: number, messageId: number) =>
  api.shareSpinOffToParent(spinOffId, messageId);
