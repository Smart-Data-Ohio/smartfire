import { describe, expect, it } from "@effect/vitest";
import { Effect } from "effect";
import { FakeApi, messageFixture } from "../api/testing.ts";
import type { ChannelEvent } from "../gen/ChannelEvent.ts";
import type { EventCard } from "../gen/EventCard.ts";
import type { EventList } from "../gen/EventList.ts";
import type { MessageCard } from "../gen/MessageCard.ts";
import type { SyncEvent } from "../gen/SyncEvent.ts";
import { changesRoomEvents, list, resyncsRoom, withMoreEvents } from "./event-actions.ts";

const ROOM = 4;

const eventCard = (roomId: number): MessageCard => {
  const data: EventCard = {
    eventId: 8001,
    roomId,
    title: "Team check-in",
    organizerId: 7,
    startsAt: "2026-10-08T15:00:00.000Z",
    endsAt: null,
    timeZone: "UTC",
    recurring: false,
    cancelled: true,
    venueRoomId: null,
    venueName: null,
    meetLink: null,
  };

  return { kind: "event", data };
};

const cardsChanged = (cards: MessageCard[]): SyncEvent => ({
  type: "message.cards",
  seq: 2,
  topic: `room:${ROOM}`,
  data: { messageId: 11, roomId: ROOM, threadId: null, cards, asOf: "2026-10-07T12:00:00.000Z" },
});

describe("changesRoomEvents", () => {
  it("hears an edit or cancel (its cards replaced) and a new event's announcement", () => {
    expect(changesRoomEvents(cardsChanged([eventCard(ROOM)]), ROOM)).toBe(true);

    const announced: SyncEvent = {
      type: "message.created",
      seq: 3,
      topic: `room:${ROOM}`,
      data: messageFixture(12, ROOM, { cards: [eventCard(ROOM)] }),
    };

    expect(changesRoomEvents(announced, ROOM)).toBe(true);
  });

  it("hears the room's events changing, linked from a message or not", () => {
    const changed = (roomId: number): SyncEvent => ({
      type: "events.changed",
      seq: 5,
      topic: `room:${roomId}`,
      data: { roomId },
    });

    expect(changesRoomEvents(changed(ROOM), ROOM)).toBe(true);
    expect(changesRoomEvents(changed(ROOM + 1), ROOM)).toBe(false);
  });

  it("ignores other rooms' events, other cards and other news", () => {
    expect(changesRoomEvents(cardsChanged([eventCard(ROOM + 1)]), ROOM)).toBe(false);
    expect(changesRoomEvents(cardsChanged([]), ROOM)).toBe(false);

    const typing: SyncEvent = {
      type: "typing",
      seq: 4,
      topic: `room:${ROOM}`,
      data: { userId: 7, on: true },
    };

    expect(changesRoomEvents(typing, ROOM)).toBe(false);
  });
});

describe("resyncsRoom", () => {
  it("hears a resync of the room's topic, not another room's or only the sidebar's", () => {
    expect(resyncsRoom(["user", "room:12"], 12)).toBe(true);
    expect(resyncsRoom(["room:12"], 12)).toBe(true);
    expect(resyncsRoom(["user", "room:13", "thread:12"], 12)).toBe(false);
    expect(resyncsRoom(["user"], 12)).toBe(false);
  });
});

describe("event pages", () => {
  // SAFETY: every case reads only the ids.
  const event = (id: number) => ({ id }) as ChannelEvent;

  const events = (change: Partial<EventList>): EventList => ({
    roomId: ROOM,
    roomName: "general",
    roomKind: "open",
    mayCreate: true,
    upcoming: [],
    past: [],
    cancelled: [],
    totals: { upcoming: 0, past: 3, cancelled: 0 },
    nextCursors: { upcoming: null, past: null, cancelled: null },
    ...change,
  });

  const first = events({
    past: [event(3)],
    nextCursors: { upcoming: null, past: "p1", cancelled: null },
  });

  it("puts a section's next page at its end, each event once", () => {
    const page = events({
      past: [event(3), event(2)],
      totals: { upcoming: 1, past: 4, cancelled: 0 },
    });

    const both = withMoreEvents(first, "past", page);

    expect(both.past.map(({ id }) => id)).toEqual([3, 2]);
    expect(both.totals.past).toBe(4);
    expect(both.nextCursors.past).toBeNull();
  });

  it.effect("reads as many pages of a section as hold the rows shown", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      yield* fake.route(`GET /rooms/${ROOM}/events`, (request) =>
        Effect.succeed(
          request.query?.before === "p1"
            ? events({
                past: [event(2)],
                nextCursors: { upcoming: null, past: "p2", cancelled: null },
              })
            : first,
        ),
      );

      const shown = yield* list(ROOM, { upcoming: 0, past: 2, cancelled: 0 });

      expect(shown.past.map(({ id }) => id)).toEqual([3, 2]);
      expect(shown.nextCursors.past).toBe("p2");
      expect((yield* fake.requests).slice(1).map((request) => request.query)).toEqual([
        { section: "past", before: "p1" },
      ]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});
