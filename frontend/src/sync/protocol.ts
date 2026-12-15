/**
 * The `/api/v1/sync` wire protocol: decoding server frames (each batch event on its own, so one
 * the client doesn't know is dropped without losing the rest) and encoding client frames.
 */
import { Effect, Option, Predicate, Stream } from "effect";
import {
  arrayOf,
  type Guard,
  isBoolean,
  isInt,
  isString,
  type JsonArray,
  literal,
  parseJson,
  struct,
  union,
} from "../api/json.ts";
import type { ClientFrame } from "../gen/ClientFrame.ts";
import type { ServerFrame as GeneratedServerFrame } from "../gen/ServerFrame.ts";
import type { SyncEvent } from "../gen/SyncEvent.ts";
import { SyncSocketError } from "./socket-error.ts";

/**
 * A server frame as this client takes it off the wire: the generated `ServerFrame`, except that
 * `welcome`'s `viewerId` may be missing (a server from before it, mid rolling deploy).
 */
export type ServerFrame =
  | Exclude<GeneratedServerFrame, { t: "welcome" }>
  | (Omit<Extract<GeneratedServerFrame, { t: "welcome" }>, "viewerId"> & {
      viewerId?: number;
    });

/** Every event type this client applies; a newer server's others are dropped one by one. */
const eventTypes = {
  "activity.item": true,
  "activity.read": true,
  "activity.removed": true,
  "agent.status": true,
  "agent.steps": true,
  "approval.updated": true,
  "blocks.updated": true,
  "board.automations.changed": true,
  "events.changed": true,
  "huddle.afk.moved": true,
  "huddle.notice": true,
  "huddle.presence": true,
  "huddle.ring": true,
  "huddle.role": true,
  "huddle.soundboard": true,
  "message.cards": true,
  "message.created": true,
  "message.notified": true,
  "message.pinned": true,
  "message.reactions": true,
  "message.removed": true,
  "message.updated": true,
  "poll.ballot": true,
  "poll.updated": true,
  presence: true,
  "room.files.changed": true,
  "room.read": true,
  "room.unread": true,
  "saved.changed": true,
  "scheduled.changed": true,
  "scheduled.removed": true,
  "settings.updated": true,
  "sidebar.category.removed": true,
  "sidebar.category.upserted": true,
  "sidebar.row.removed": true,
  "sidebar.row.upserted": true,
  "stage.stream.stopped": true,
  "stage.updated": true,
  "thread.created": true,
  "thread.github.updated": true,
  "thread.indicator": true,
  "thread.read": true,
  "thread.removed": true,
  "thread.unread": true,
  "thread.updated": true,
  typing: true,
  "user.updated": true,
  "workspace.layout.updated": true,
  "workspace.styles.updated": true,
  "workspace.updated": true,
} as const satisfies { readonly [Type in SyncEvent["type"]]: true };

const isEventType = (type: unknown): type is SyncEvent["type"] =>
  isString(type) && Object.hasOwn(eventTypes, type);

/**
 * One batch event of a type this client knows, with its payload. The payload itself is the
 * server's own serialization of the type `src/gen` names for it, and is taken as such.
 */
export const isSyncEvent = (value: unknown): value is SyncEvent =>
  Predicate.isObject(value) &&
  isInt(value.seq) &&
  isString(value.topic) &&
  isEventType(value.type) &&
  Predicate.isObject(value.data);

/** Every server frame, with a batch's events left unchecked until they're taken one by one. */
const isEnvelope = union(
  struct({
    t: literal(["batch"]),
    events: (events: unknown): events is JsonArray => Array.isArray(events),
  }),
  struct({ t: literal(["welcome", "resync", "bye", "ping"]) }),
);

const isWelcome = struct(
  {
    t: literal(["welcome"]),
    epoch: isString,
    seq: isInt,
    resumed: isBoolean,
    replayThrough: isInt,
  },
  // Optional for rolling deploys: a server from before it was added sends none, and the client
  // then takes the welcome without the check rather than failing or reloading in a loop.
  { viewerId: isInt },
);

const isOtherFrame: Guard<Exclude<ServerFrame, { t: "welcome" | "batch" }>> = union(
  struct({ t: literal(["resync"]), topics: arrayOf(isString), reason: isString }),
  struct({ t: literal(["bye"]), reconnect: isBoolean, reason: isString }),
  struct({ t: literal(["ping"]) }),
);

const dropped = (what: string, text: string) => Effect.logWarning(`sync: dropped ${what}`, text);

/**
 * One text frame from the server, checked and typed as the generated `ServerFrame` (the wire
 * value, as the store keeps it). A frame that isn't one is logged and dropped (`None`), and so is
 * each batch event of a type this client doesn't know yet: the server may deploy first. A
 * `welcome` that isn't one fails instead: nothing on that connection can be trusted without it,
 * so the engine closes the socket and reconnects.
 */
export const decodeServerFrame = Effect.fnUntraced(function* (text: string) {
  const envelope = Option.filter(parseJson(text), isEnvelope);

  if (Option.isNone(envelope)) {
    yield* dropped("an undecodable frame", text);

    return Option.none<ServerFrame>();
  }

  const frame = envelope.value;

  if (!("events" in frame)) {
    if (isWelcome(frame)) return Option.some<ServerFrame>(frame);

    if (frame.t === "welcome") {
      return yield* new SyncSocketError({ reason: `undecodable welcome: ${text}` });
    }

    if (isOtherFrame(frame)) return Option.some<ServerFrame>(frame);

    yield* dropped("a frame", text);

    return Option.none<ServerFrame>();
  }

  const events: SyncEvent[] = [];

  for (const raw of frame.events) {
    if (isSyncEvent(raw)) {
      events.push(raw);
    } else {
      yield* dropped("an event", JSON.stringify(raw));
    }
  }

  return Option.some<ServerFrame>({ t: "batch", events });
});

/** Decodes a stream of text frames, dropping what doesn't decode; fails on a broken `welcome`. */
export function decodeFrames<E>(
  texts: Stream.Stream<string, E>,
): Stream.Stream<ServerFrame, E | SyncSocketError> {
  return texts.pipe(
    Stream.mapEffect(decodeServerFrame),
    Stream.filter(Option.isSome),
    Stream.map((frame) => frame.value),
  );
}

/** A client frame as sent on the socket. */
export function encodeClientFrame(frame: ClientFrame): string {
  return JSON.stringify(frame);
}
