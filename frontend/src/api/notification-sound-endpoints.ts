/**
 * The viewer's own notification sounds: upload a few (each from a finished direct upload), pick
 * one to play instead of the new-message chime, or delete one. Every call answers the whole
 * library, as the server does.
 */
import { Effect } from "effect";
import type { CreateNotificationSound } from "../gen/CreateNotificationSound.ts";
import type { NotificationSoundLibrary } from "../gen/NotificationSoundLibrary.ts";
import { call, get, wire } from "./call.ts";

const libraryReply = wire<NotificationSoundLibrary>();

/** `GET /settings/notification_sounds`: the viewer's sounds and which one is chosen. */
export const notificationSounds = Effect.fn("api.notificationSounds")(function* () {
  return yield* call(get("/settings/notification_sounds"), libraryReply);
});

/** `POST /settings/notification_sounds`: a new sound from a finished direct upload. */
export const createNotificationSound = Effect.fn("api.createNotificationSound")(function* (
  body: CreateNotificationSound,
) {
  return yield* call({ method: "POST", path: "/settings/notification_sounds", body }, libraryReply);
});

/** `PATCH /settings/notification_sounds/:id`: how loud the sound plays, 0–100 percent. */
export const updateNotificationSound = Effect.fn("api.updateNotificationSound")(function* (
  soundId: number,
  volume: number,
) {
  return yield* call(
    { method: "PATCH", path: `/settings/notification_sounds/${soundId}`, body: { volume } },
    libraryReply,
  );
});

/** `DELETE /settings/notification_sounds/:id`: a chosen sound gives way to the chime. */
export const removeNotificationSound = Effect.fn("api.removeNotificationSound")(function* (
  soundId: number,
) {
  return yield* call(
    { method: "DELETE", path: `/settings/notification_sounds/${soundId}` },
    libraryReply,
  );
});

/** `PUT /settings/notification_sound`: the sound for new messages, or `null` for the chime. */
export const selectNotificationSound = Effect.fn("api.selectNotificationSound")(function* (
  soundId: number | null,
) {
  return yield* call(
    { method: "PUT", path: "/settings/notification_sound", body: { soundId } },
    libraryReply,
  );
});
