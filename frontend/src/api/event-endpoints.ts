/** Channel calendar reads and writes. Times in form bodies use the event's scheduled zone. */
import { Effect } from "effect";
import type { CancelEvent } from "../gen/CancelEvent.ts";
import type { CreateEvent } from "../gen/CreateEvent.ts";
import type { EventDetail } from "../gen/EventDetail.ts";
import type { EventForm } from "../gen/EventForm.ts";
import type { EventList } from "../gen/EventList.ts";
import type { EventTotals } from "../gen/EventTotals.ts";
import type { UpdateEvent } from "../gen/UpdateEvent.ts";
import { call, get, wire } from "./call.ts";

/** One of the event list's sections. */
export type EventSection = keyof EventTotals;

/** `GET /rooms/:id/events`: the first page of every section. */
export const events = Effect.fn("api.events")(function* (roomId: number) {
  return yield* call(get(`/rooms/${roomId}/events`), wire<EventList>());
});

/** The page of one section after `before`; the reply's other sections are empty. */
export const moreEvents = Effect.fn("api.moreEvents")(function* (
  roomId: number,
  section: EventSection,
  before: string,
) {
  return yield* call(get(`/rooms/${roomId}/events`, { section, before }), wire<EventList>());
});

/**
 * What a prefilled new form starts with (the `/event` command's link fills these in). The server
 * shows `startsAt` in `timeZone`; a `null` field stays blank.
 */
export interface EventPrefill {
  readonly title: string | null;
  readonly startsAt: string | null;
  readonly timeZone: string;
}

export const newEvent = Effect.fn("api.newEvent")(function* (
  roomId: number,
  prefill: EventPrefill | null = null,
) {
  const query: Record<string, string> = {};

  if (prefill !== null) {
    query.timeZone = prefill.timeZone;

    if (prefill.title !== null) {
      query.title = prefill.title;
    }

    if (prefill.startsAt !== null) {
      query.startsAt = prefill.startsAt;
    }
  }

  return yield* call(get(`/rooms/${roomId}/events/new`, query), wire<EventForm>());
});

export const event = Effect.fn("api.event")(function* (roomId: number, eventId: number) {
  return yield* call(get(`/rooms/${roomId}/events/${eventId}`), wire<EventDetail>());
});

export const editEvent = Effect.fn("api.editEvent")(function* (roomId: number, eventId: number) {
  return yield* call(get(`/rooms/${roomId}/events/${eventId}/edit`), wire<EventForm>());
});

export const createEvent = Effect.fn("api.createEvent")(function* (
  roomId: number,
  body: CreateEvent,
) {
  return yield* call(
    { method: "POST", path: `/rooms/${roomId}/events`, body },
    wire<EventDetail>(),
  );
});

export const updateEvent = Effect.fn("api.updateEvent")(function* (
  roomId: number,
  eventId: number,
  body: UpdateEvent,
) {
  return yield* call(
    { method: "PATCH", path: `/rooms/${roomId}/events/${eventId}`, body },
    wire<EventDetail>(),
  );
});

export const cancelEvent = Effect.fn("api.cancelEvent")(function* (
  roomId: number,
  eventId: number,
  body: CancelEvent,
) {
  return yield* call(
    { method: "PATCH", path: `/rooms/${roomId}/events/${eventId}/cancel`, body },
    wire<EventDetail>(),
  );
});
