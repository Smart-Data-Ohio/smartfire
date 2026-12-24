/** Calendar screens own their loaded data; these actions return the server's current facts. */
import { Effect } from "effect";
import { eventAttendance } from "../api/cards-endpoints.ts";
import * as api from "../api/event-endpoints.ts";
import type { AttendanceResponse } from "../gen/AttendanceResponse.ts";
import type { CancelEvent } from "../gen/CancelEvent.ts";
import type { CreateEvent } from "../gen/CreateEvent.ts";
import type { EventList } from "../gen/EventList.ts";
import type { SyncEvent } from "../gen/SyncEvent.ts";
import type { UpdateEvent } from "../gen/UpdateEvent.ts";
import * as cards from "./card-actions.ts";
import { Topics } from "./topics.ts";

/** `list` with a section's next page (`page`) at its end, without the rows it already has. */
export function withMoreEvents(
  list: EventList,
  section: api.EventSection,
  page: EventList,
): EventList {
  const held = new Set(list[section].map((event) => event.id));

  return {
    ...list,
    [section]: [...list[section], ...page[section].filter((event) => !held.has(event.id))],
    totals: page.totals,
    nextCursors: { ...list.nextCursors, [section]: page.nextCursors[section] },
  };
}

/** The room's events: of each section, the pages that hold its first `rows`, and one at least. */
export const list = Effect.fn("events.list")(function* (
  roomId: number,
  rows: Readonly<Record<api.EventSection, number>>,
) {
  let events = yield* api.events(roomId);

  for (const section of ["upcoming", "past", "cancelled"] as const) {
    let before = events.nextCursors[section];

    while (before !== null && events[section].length < rows[section]) {
      events = withMoreEvents(events, section, yield* api.moreEvents(roomId, section, before));
      before = events.nextCursors[section];
    }
  }

  return events;
});

export const more = api.moreEvents;

export const newForm = api.newEvent;

export const read = api.event;

export const editForm = api.editEvent;

export const create = (roomId: number, body: CreateEvent) => api.createEvent(roomId, body);

export const update = (roomId: number, eventId: number, body: UpdateEvent) =>
  api.updateEvent(roomId, eventId, body);

export const cancel = (roomId: number, eventId: number, body: CancelEvent) =>
  api.cancelEvent(roomId, eventId, body);

export const attendance = eventAttendance;

/** Reuse the card action's per-event queue and store update, then read the show page's facts. */
export const respond = Effect.fn("events.respond")(function* (
  roomId: number,
  eventId: number,
  response: AttendanceResponse,
  applyToFuture: boolean,
) {
  yield* cards.respond(roomId, eventId, response, applyToFuture);

  return yield* api.event(roomId, eventId);
});

/** Whether a resync of `topics` covers `roomId`'s topic, so its calendar may have missed news. */
export function resyncsRoom(topics: readonly string[], roomId: number): boolean {
  return topics.includes(`room:${roomId}`);
}

/**
 * Whether a sync event says an event in `roomId` changed elsewhere: the room's `events.changed`
 * (any event scheduled, edited, cancelled or removed, linked from a message or not), or a message
 * linking one was posted (a new event's announcement) or had its cards replaced (an edit, a
 * cancel, a reminder). The server sends none when someone answers.
 */
export function changesRoomEvents(event: SyncEvent, roomId: number): boolean {
  switch (event.type) {
    case "events.changed":
      return event.data.roomId === roomId;
    case "message.created":
    case "message.cards":
      return event.data.cards.some((card) => card.kind === "event" && card.data.roomId === roomId);
    default:
      return false;
  }
}

/** Keeps a room's topic subscribed while a calendar screen shows it: its card changes come there. */
export const holdRoom = (roomId: number) =>
  Topics.use((topics) => topics.acquire(`room:${roomId}`));

export const releaseRoom = (roomId: number) =>
  Topics.use((topics) => topics.release(`room:${roomId}`));
