import { describe, expect, it } from "@effect/vitest";
import { Effect, Exit, Option } from "effect";
import type { JsonObject } from "../api/json.ts";
import { messageFixture, pageFixture } from "../api/testing.ts";
import { applyEvents, applyPage } from "../store/reducers.ts";
import { initialState } from "../store/state.ts";
import { decodeServerFrame, type ServerFrame } from "./protocol.ts";

const welcome = { t: "welcome", epoch: "e1", seq: 4, resumed: false, replayThrough: 4 };

/** The frame `json` decodes to; fails the test when it's dropped or fails. */
const decoded = (json: JsonObject) =>
  Effect.map(decodeServerFrame(JSON.stringify(json)), (frame) =>
    Option.getOrThrowWith(frame, () => new Error("The frame was dropped")),
  );

const github = {
  kind: "github",
  data: {
    pullRequestId: 9,
    owner: "acme",
    repo: "app",
    number: 9,
    url: "https://github.com/acme/app/pull/9",
  },
};

const batchOf = (frame: ServerFrame) => {
  if (frame.t !== "batch") throw new Error(`Expected a batch, got ${frame.t}`);

  return frame.events;
};

describe("decodeServerFrame", () => {
  it.effect("drops a malformed event and keeps the valid ones after it", () =>
    Effect.gen(function* () {
      const frame = yield* decoded({
        t: "batch",
        events: [
          { seq: 1, topic: "user", type: "activity.item", data: {} },
          { seq: 2, topic: "room:12", type: "typing", data: { userId: 8, on: true } },
        ],
      });

      const events = batchOf(frame);

      expect(events.map((event) => event.type)).toEqual(["typing"]);

      const next = applyEvents(initialState, events, 1_000);

      expect(next.typing["room:12"]?.[8]).toBeDefined();
    }),
  );

  it.effect("drops the cards it cannot read and applies the events after them", () =>
    Effect.gen(function* () {
      const frame = yield* decoded({
        t: "batch",
        events: [
          {
            seq: 1,
            topic: "room:12",
            type: "message.cards",
            data: {
              messageId: 1,
              roomId: 12,
              threadId: null,
              cards: [
                github,
                { kind: "github" },
                { kind: "fizzy", data: {} },
                { kind: "quote", data: { preview: null } },
                { kind: "event", data: { eventId: "4" } },
                { kind: "hologram", data: {} },
              ],
              asOf: "2099-01-01T00:00:00Z",
            },
          },
          { seq: 2, topic: "room:12", type: "typing", data: { userId: 8, on: true } },
        ],
      });

      const events = batchOf(frame);

      expect(events.map((event) => event.type)).toEqual(["message.cards", "typing"]);

      const seeded = applyPage(initialState, 12, pageFixture([messageFixture(1, 12)]), "replace");
      const next = applyEvents(seeded, events, 1_000);

      expect(next.messages[1]?.cards).toEqual([github]);
      expect(next.typing["room:12"]?.[8]).toBeDefined();
    }),
  );

  for (const type of ["message.created", "message.updated", "message.cards"] as const) {
    it.effect(`keeps a ${type} event and drops only its cards without a kind`, () =>
      Effect.gen(function* () {
        const data =
          type === "message.cards"
            ? {
                messageId: 1,
                roomId: 12,
                threadId: null,
                cards: [{}, github],
                asOf: "2099-01-01T00:00:00Z",
              }
            : { ...messageFixture(1, 12), cards: [{}, github] };

        const frame = yield* decoded({
          t: "batch",
          events: [{ seq: 1, topic: "room:12", type, data }],
        });

        const [event, ...rest] = batchOf(frame);

        expect(rest).toEqual([]);
        expect(event?.type).toBe(type);
        expect(event !== undefined && "cards" in event.data ? event.data.cards : null).toEqual([
          github,
        ]);
      }),
    );
  }

  it.effect("drops an event whose nested payload is malformed", () =>
    Effect.gen(function* () {
      const frame = yield* decoded({
        t: "batch",
        events: [
          {
            seq: 1,
            topic: "user",
            type: "activity.item",
            data: {
              item: { id: 3 },
              unreadCount: 1,
              unreadRevision: 1,
              evaluatedAt: "2026-12-15T00:00:00Z",
            },
          },
        ],
      });

      expect(batchOf(frame)).toEqual([]);
    }),
  );

  it.effect("fails on a welcome that carries a batch's events", () =>
    Effect.gen(function* () {
      const exit = yield* Effect.exit(decodeServerFrame('{"t":"welcome","events":[]}'));

      expect(Exit.isFailure(exit)).toBe(true);
      expect(String(exit)).toContain("SyncSocketError");
    }),
  );

  it.effect("takes a welcome with an extra events field as a welcome", () =>
    Effect.gen(function* () {
      const frame = yield* decoded({ ...welcome, events: null });

      expect(frame).toMatchObject({ t: "welcome", epoch: "e1", seq: 4 });
    }),
  );

  it.effect("fails on a welcome whose seq lost precision", () =>
    Effect.gen(function* () {
      const text = JSON.stringify(welcome).replace('"seq":4', '"seq":9007199254740993');
      const exit = yield* Effect.exit(decodeServerFrame(text));

      expect(Exit.isFailure(exit)).toBe(true);
      expect(String(exit)).toContain("SyncSocketError");
    }),
  );
});
