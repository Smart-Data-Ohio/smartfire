import { afterEach, describe, expect, it } from "@effect/vitest";
import { Effect, Predicate } from "effect";
import { NotFound, Validation } from "../api/errors.ts";
import {
  FakeApi,
  meFixture,
  roomDetailFixture,
  sidebarFixture,
  sidebarRowFixture,
  userFixture,
} from "../api/testing.ts";
import type { RoomForm } from "../gen/RoomForm.ts";
import { beginRoomRequest } from "../store/join-state.ts";
import { mutations, sidebarRowClock, store } from "../store/store.ts";
import * as rooms from "./room-actions.ts";
import { invalidateRoom } from "./room-refresh.ts";

const form: RoomForm = {
  type: "closed",
  roomId: null,
  name: "New room",
  iconName: null,
  displayName: "New room",
  userIds: [7],
  memberIds: [],
  candidateIds: [7, 8],
  displayMemberIds: [],
  users: [userFixture(8, "Grace Hopper")],
  allowedTypes: ["closed", "direct"],
  conversionTypes: [],
  canSubmit: true,
  canDelete: false,
  canLeave: false,
  groupCapable: false,
  defaultInvolvement: "everything",
  stageRoles: [],
  topic: null,
  voiceBitrate: null,
  voiceUserLimit: null,
  postingMode: "normal",
};

const seed = () => {
  mutations.reset();
  mutations.loadSidebar(sidebarFixture([sidebarRowFixture(20, "Room")]), sidebarRowClock());
  mutations.setRoomDetail(roomDetailFixture(20), beginRoomRequest());
};

describe("room management actions", () => {
  afterEach(() => mutations.reset());

  it.effect("loads form facts and profiles using the selected type query", () =>
    Effect.gen(function* () {
      const fake = yield* FakeApi;

      yield* fake.reply("GET /rooms/new", form);
      yield* fake.reply("GET /rooms/20/edit", { ...form, roomId: 20 });

      expect(yield* rooms.newForm("closed")).toEqual(form);
      expect((yield* rooms.editForm(20)).roomId).toBe(20);
      expect((yield* fake.requests)[0]?.query).toEqual({ type: "closed" });
      expect(store.getState().users[8]?.name).toBe("Grace Hopper");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("lands create/update replies and sends patch nulls without adding omitted fields", () =>
    Effect.gen(function* () {
      seed();
      const fake = yield* FakeApi;
      const detail = { ...roomDetailFixture(30), memberCount: 6, memberPreviewIds: [7, 8] };
      const row = sidebarRowFixture(30, "New closed", "closed");

      const result = {
        room: row.room,
        detail: { ...detail, room: row.room, displayName: row.displayName },
        row,
      };

      yield* fake.reply("POST /rooms", result);
      yield* fake.reply("PATCH /rooms/30", result);
      yield* rooms.create({
        type: "closed",
        clientRoomId: "closed-1",
        name: "New closed",
        iconName: null,
        userIds: [7, 8],
      });
      yield* rooms.update(30, { type: "closed", iconName: null, userIds: [7, 8] });

      expect(store.getState().sidebar.rows[30]?.room.kind).toBe("closed");
      expect(store.getState().rooms[30]?.detail?.memberCount).toBe(6);
      expect((yield* fake.requests).at(-1)?.body).toEqual({
        type: "closed",
        iconName: null,
        userIds: [7, 8],
      });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("accepts self-removal success and preserves readable hidden membership", () =>
    Effect.gen(function* () {
      seed();
      const fake = yield* FakeApi;
      const detail = roomDetailFixture(20);

      yield* fake.reply("PATCH /rooms/20", { room: detail.room, detail, row: null });
      yield* rooms.update(20, { type: "open" });
      expect(store.getState().sidebar.rows[20]).toBeUndefined();
      expect(store.getState().rooms[20]?.detail).toEqual(detail);

      yield* fake.reply("PATCH /rooms/20", { room: detail.room, detail: null, row: null });
      const result = yield* rooms.update(20, { type: "closed", userIds: [8] });

      expect(result.detail).toBeNull();
      expect(store.getState().rooms[20]?.detail).toBeNull();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("invalidates locally confirmed delete/leave without relying on a socket", () =>
    Effect.gen(function* () {
      seed();
      const fake = yield* FakeApi;

      yield* fake.reply("DELETE /rooms/20", { roomId: 20, deleted: true });
      yield* rooms.remove(20);
      expect(store.getState().rooms[20]?.detail).toBeNull();
      expect(store.getState().sidebar.rows[20]).toBeUndefined();

      seed();
      yield* fake.reply("DELETE /rooms/20/membership", { roomId: 20, deleted: false });
      expect((yield* rooms.leaveDirect(20)).deleted).toBe(false);
      expect(store.getState().rooms[20]?.detail).toBeNull();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("leaves a channel: its row and detail go, and Home stops going back to it", () =>
    Effect.gen(function* () {
      seed();
      mutations.setMe({ ...meFixture, lastRoomId: 20 });
      const fake = yield* FakeApi;

      yield* fake.route("DELETE /rooms/20/membership", () =>
        Effect.sync(() => {
          // Reading the channel while the leave is on its way doesn't keep its row.
          mutations.markRoomRead(20);

          return { roomId: 20, deleted: false };
        }),
      );

      expect(yield* rooms.leave(20)).toEqual({ roomId: 20, deleted: false });
      expect((yield* fake.requests).at(-1)).toMatchObject({
        method: "DELETE",
        path: "/rooms/20/membership",
      });
      expect(store.getState().sidebar.rows[20]).toBeUndefined();
      expect(store.getState().rooms[20]?.detail).toBeNull();
      expect(store.getState().me?.lastRoomId).toBeNull();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keeps another room as the one Home goes back to after a delete", () =>
    Effect.gen(function* () {
      seed();
      mutations.setMe({ ...meFixture, lastRoomId: 12 });
      const fake = yield* FakeApi;

      yield* fake.reply("DELETE /rooms/20", { roomId: 20, deleted: true });
      yield* rooms.remove(20);
      expect(store.getState().me?.lastRoomId).toBe(12);

      seed();
      mutations.setMe({ ...meFixture, lastRoomId: 20 });
      yield* rooms.remove(20);
      expect(store.getState().me?.lastRoomId).toBeNull();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "doesn't bring back a room the viewer was removed from while a save was on its way",
    () =>
      Effect.gen(function* () {
        seed();
        const fake = yield* FakeApi;
        const detail = roomDetailFixture(20);
        const row = sidebarRowFixture(20, "Renamed");

        // Another admin removes the viewer while the save is pending: sync drops the row and the
        // room (as the engine does), then the older reply arrives.
        yield* fake.route("PATCH /rooms/20", () =>
          Effect.sync(() => {
            mutations.applyEvents(
              [
                {
                  seq: 1,
                  topic: "user:7",
                  type: "sidebar.row.removed",
                  data: { roomId: 20, refreshRoom: true },
                },
              ],
              0,
            );
            invalidateRoom(20);
            mutations.setRoomUnavailable(20, beginRoomRequest(), sidebarRowClock());

            return { room: row.room, detail: { ...detail, room: row.room }, row };
          }),
        );
        yield* fake.route("GET /rooms/20", () =>
          Effect.fail(new NotFound({ message: "Not found" })),
        );

        const result = yield* rooms.update(20, { type: "open", name: "Renamed" });

        expect(result.row?.displayName).toBe("Renamed");
        expect(store.getState().sidebar.rows[20]).toBeUndefined();
        expect(store.getState().rooms[20]?.detail).toBeNull();
        expect(
          (yield* fake.requests).map((request) => `${request.method} ${request.path}`),
        ).toEqual(["PATCH /rooms/20", "GET /rooms/20"]);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("reads a room again instead of landing a reply older than a sync change", () =>
    Effect.gen(function* () {
      seed();
      const fake = yield* FakeApi;

      const stale = {
        ...sidebarRowFixture(20, "Ada", "direct", [8]),
        sidebarDisplayName: "Ada Byron",
      };

      const newer = { ...stale, sidebarDisplayName: "Ada Lovelace" };

      yield* fake.route("PATCH /rooms/20", () =>
        Effect.sync(() => {
          mutations.applyEvents(
            [{ seq: 1, topic: "user:7", type: "sidebar.row.upserted", data: newer }],
            0,
          );
          invalidateRoom(20);

          return {
            room: stale.room,
            detail: {
              ...roomDetailFixture(20),
              displayName: "Ada",
              sidebarDisplayName: "Ada Byron",
            },
            row: stale,
          };
        }),
      );
      yield* fake.reply("GET /rooms/20", {
        ...roomDetailFixture(20),
        displayName: "Ada",
        sidebarDisplayName: "Ada Byron",
      });

      yield* rooms.update(20, { type: "open", name: "Mine" });

      expect(store.getState().sidebar.rows[20]).toMatchObject({
        displayName: "Ada",
        sidebarDisplayName: "Ada Lovelace",
      });
      expect(store.getState().rooms[20]?.detail).toMatchObject({
        displayName: "Ada",
        sidebarDisplayName: "Ada Lovelace",
      });
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("retains loaded state and structured validation fields after refusal", () =>
    Effect.gen(function* () {
      seed();
      const fake = yield* FakeApi;
      const before = store.getState();

      yield* fake.route("PATCH /rooms/20", () =>
        Effect.fail(
          new Validation({
            message: "Invalid icon",
            fields: { iconName: ["is not a known icon"] },
          }),
        ),
      );

      const failure = yield* rooms
        .update(20, { type: "open", iconName: "unknown" })
        .pipe(Effect.flip);

      expect(Predicate.isTagged(failure, "Validation") ? failure.fields : null).toEqual({
        iconName: ["is not a known icon"],
      });
      expect(store.getState()).toBe(before);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});
