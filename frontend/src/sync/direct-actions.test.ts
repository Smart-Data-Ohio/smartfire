import { afterEach, describe, expect, it } from "@effect/vitest";
import { Effect } from "effect";
import { sidebarDirectLabel } from "../../mock/direct-label.ts";
import type { ApiRequest } from "../api/client.ts";
import {
  FakeApi,
  meFixture,
  roomDetailFixture,
  sidebarFixture,
  sidebarRowFixture,
  userFixture,
} from "../api/testing.ts";
import { beginRoomRequest } from "../store/join-state.ts";
import { mutations, sidebarRowClock, store } from "../store/store.ts";
import * as directs from "./direct-actions.ts";

function seed(): void {
  mutations.reset();
  mutations.setMe(meFixture);
  mutations.loadSidebar(
    sidebarFixture([
      sidebarRowFixture(1, "general"),
      sidebarRowFixture(20, "Grace and Ada", "direct", [3, 4]),
    ]),
    sidebarRowClock(),
  );
}

describe("direct actions", () => {
  afterEach(() => mutations.reset());

  it.effect("land a new DM's sidebar row at once, in name order", () =>
    Effect.gen(function* () {
      seed();

      const fake = yield* FakeApi;

      yield* fake.reply("POST /directs", {
        ...sidebarRowFixture(30, "Ana", "direct", [5]),
        sidebarDisplayName: sidebarDirectLabel(null, ["Ana Lima"]),
      });

      const row = yield* directs.create([5]);
      const requests = yield* fake.requests;

      expect(row.room.id).toBe(30);
      expect(requests.at(-1)?.body).toEqual({ userIds: [5] });
      expect(store.getState().sidebar.rows[30]).toMatchObject({
        displayName: "Ana",
        sidebarDisplayName: "Ana Lima",
      });
      expect(store.getState().sidebar.order).toEqual([30, 1, 20]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("mirror a rename onto the header and the sidebar row", () =>
    Effect.gen(function* () {
      seed();

      const fake = yield* FakeApi;
      let body: ApiRequest["body"];

      yield* fake.route("PATCH /directs/20", (request) => {
        body = request.body;

        return Effect.succeed({
          ...roomDetailFixture(20),
          displayName: "Launch crew",
          sidebarDisplayName: "Launch crew",
          directMemberIds: [3, 4],
        });
      });

      yield* directs.rename(20, "  Launch crew ");

      expect(body).toEqual({ name: "Launch crew" });
      expect(store.getState().rooms[20]?.detail?.displayName).toBe("Launch crew");
      expect(store.getState().sidebar.rows[20]?.sidebarDisplayName).toBe("Launch crew");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("send a blank name as null", () =>
    Effect.gen(function* () {
      seed();

      const fake = yield* FakeApi;

      yield* fake.reply("PATCH /directs/20", {
        ...roomDetailFixture(20),
        displayName: "Ada, Grace",
        sidebarDisplayName: "Ada Lovelace, Grace Hopper",
      });
      yield* directs.rename(20, "   ");

      const requests = yield* fake.requests;

      expect(requests.find((request) => request.method === "PATCH")?.body).toEqual({ name: null });
      expect(store.getState().sidebar.rows[20]?.sidebarDisplayName).toBe(
        "Ada Lovelace, Grace Hopper",
      );
      expect(store.getState().sidebar.rows[20]?.displayName).toBe("Ada, Grace");
      expect(requests.map((request) => request.path)).not.toContain("/sidebar");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keep the candidates' profiles in the store", () =>
    Effect.gen(function* () {
      seed();

      const fake = yield* FakeApi;

      yield* fake.reply("GET /directs/candidates", {
        candidates: [{ userId: 5, agent: false, starred: true }],
        users: [userFixture(5, "Ana Lima")],
      });

      const list = yield* directs.candidates();

      expect(list).toEqual([{ userId: 5, agent: false, starred: true }]);
      expect(store.getState().users[5]?.name).toBe("Ana Lima");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("update the member list after adding people", () =>
    Effect.gen(function* () {
      seed();

      const fake = yield* FakeApi;

      yield* fake.reply("POST /directs/20/members", {
        ...roomDetailFixture(20),
        displayName: "Grace, Ada and Ana",
        sidebarDisplayName: "Ada Lovelace, Ana Lima, Grace Hopper",
        directMemberIds: [3, 4, 5],
        users: [userFixture(5, "Ana Lima")],
      });

      yield* directs.addMembers(20, [5]);

      expect(store.getState().sidebar.rows[20]?.directMemberIds).toEqual([3, 4, 5]);
      expect(store.getState().sidebar.rows[20]?.sidebarDisplayName).toBe(
        "Ada Lovelace, Ana Lima, Grace Hopper",
      );
      expect(store.getState().users[5]?.name).toBe("Ana Lima");
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("close a DM: its row leaves the sidebar, and the room stays readable", () =>
    Effect.gen(function* () {
      seed();
      mutations.setRoomDetail(roomDetailFixture(20), beginRoomRequest());

      const fake = yield* FakeApi;

      yield* fake.reply("POST /directs/20/close", null);
      yield* directs.close(20);

      const requests = yield* fake.requests;

      expect(requests.at(-1)).toMatchObject({ method: "POST", path: "/directs/20/close" });
      expect(store.getState().sidebar.rows[20]).toBeUndefined();
      expect(store.getState().sidebar.order).toEqual([1]);
      // Closing isn't leaving: the open conversation keeps its detail.
      expect(store.getState().rooms[20]?.detail?.room.id).toBe(20);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("close a DM Home would go back to: Home stops offering it", () =>
    Effect.gen(function* () {
      seed();
      mutations.setMe({ ...meFixture, lastRoomId: 20 });

      const fake = yield* FakeApi;

      yield* fake.reply("POST /directs/20/close", null);
      yield* directs.close(20);

      expect(store.getState().me?.lastRoomId).toBeNull();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("close a DM though it was read, here and by sync, while the close was on its way", () =>
    Effect.gen(function* () {
      seed();

      const fake = yield* FakeApi;

      yield* fake.route("POST /directs/20/close", () =>
        Effect.sync(() => {
          // The conversation is open: reading it marks it read here, and sync says so too.
          mutations.markRoomRead(20);
          mutations.applyEvents(
            [{ seq: 1, topic: "user:1", type: "room.read", data: { roomId: 20 } }],
            Date.now(),
          );

          return null;
        }),
      );
      yield* directs.close(20);

      expect(store.getState().sidebar.rows[20]).toBeUndefined();
      expect(store.getState().sidebar.order).toEqual([1]);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keep a DM a newer message reopened while the close was on its way", () =>
    Effect.gen(function* () {
      seed();

      const fake = yield* FakeApi;
      const reopened = sidebarRowFixture(20, "Grace and Ada", "direct", [3, 4]);

      yield* fake.route("POST /directs/20/close", () =>
        Effect.sync(() => {
          mutations.applyEvents(
            [
              { seq: 1, topic: "user:1", type: "sidebar.row.removed", data: { roomId: 20 } },
              { seq: 2, topic: "user:1", type: "sidebar.row.upserted", data: reopened },
            ],
            Date.now(),
          );

          return null;
        }),
      );
      const closed = yield* directs.close(20);

      expect(closed).toBe(false);
      expect(store.getState().sidebar.rows[20]?.room.id).toBe(20);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect(
    "keep a DM when a message-bearing room.unread lands before the delayed close reply",
    () =>
      Effect.gen(function* () {
        seed();
        mutations.setMe({ ...meFixture, lastRoomId: 20 });

        const fake = yield* FakeApi;

        yield* fake.route("POST /directs/20/close", () =>
          Effect.sync(() => {
            mutations.applyEvents(
              [
                {
                  seq: 1,
                  topic: "user:1",
                  type: "room.unread",
                  data: { roomId: 20, messageId: 900, mentioned: false },
                },
              ],
              Date.now(),
            );

            return null;
          }),
        );

        const closed = yield* directs.close(20);

        expect(closed).toBe(false);
        expect(store.getState().sidebar.rows[20]?.room.id).toBe(20);
        expect(store.getState().me?.lastRoomId).toBe(20);
      }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("keep a DM's row when closing it fails", () =>
    Effect.gen(function* () {
      seed();

      const failed = yield* Effect.flip(directs.close(20));

      expect(failed.message).toContain("No route");
      expect(store.getState().sidebar.rows[20]).toBeDefined();
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );

  it.effect("reopen a closed DM: its row lands back in the sidebar", () =>
    Effect.gen(function* () {
      seed();

      const fake = yield* FakeApi;
      const row = sidebarRowFixture(20, "Grace and Ada", "direct", [3, 4]);

      yield* fake.reply("POST /directs/20/close", null);
      yield* directs.close(20);
      expect(store.getState().sidebar.rows[20]).toBeUndefined();

      yield* fake.reply("DELETE /directs/20/close", row);

      const reopened = yield* directs.reopen(20);

      expect(reopened.room.id).toBe(20);
      expect((yield* fake.requests).at(-1)).toMatchObject({
        method: "DELETE",
        path: "/directs/20/close",
      });
      expect(store.getState().sidebar.rows[20]?.sidebarDisplayName).toBe("Grace and Ada");
      expect(store.getState().sidebar.order).toContain(20);
    }).pipe(Effect.provide(FakeApi.layerClient)),
  );
});
