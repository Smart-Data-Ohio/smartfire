import { describe, expect, it } from "vitest";
import type { CreateRoom } from "../../src/gen/CreateRoom.ts";
import type { RoomForm } from "../../src/gen/RoomForm.ts";
import type { RoomMutation } from "../../src/gen/RoomMutation.ts";
import { notFound } from "../http.ts";
import { field } from "../json.ts";
import { dispatch, type S2Context } from "../s2/context.ts";
import { collect, expectStatus, get, harness, send } from "../s2/testing.ts";
import { buildWorld } from "../s3/seed.ts";
import { AGENT_IDS } from "../s4/agents.ts";
import { SEED_IDS } from "../server.ts";
import { createRoomManagement } from "./rooms.ts";

const { rooms, users, viewer } = SEED_IDS;

const agents = AGENT_IDS;

describe("room management mock", () => {
  it("replays each room creation without allocating ids, granting members or publishing again", async () => {
    const { server } = harness();
    const events = collect(server);

    for (const type of ["open", "closed", "voice", "stage", "board"] as const) {
      const body: CreateRoom =
        type === "open"
          ? { type, clientRoomId: `replay-${type}`, name: " Once ", iconName: " :FIRE: " }
          : {
              type,
              clientRoomId: `replay-${type}`,
              name: " Once ",
              iconName: " :FIRE: ",
              userIds: [users.maya, users.dana],
            };

      const first = await expectStatus<RoomMutation>(server, "POST", "/api/v1/rooms", body, 201);
      const count = events.length;
      const retry = { ...body, clientRoomId: ` ${body.clientRoomId} `, iconName: "fire" };

      if ("userIds" in retry)
        retry.userIds = [users.dana, users.maya, users.maya, ...(type === "stage" ? [viewer] : [])];

      const replay = await expectStatus<RoomMutation>(server, "POST", "/api/v1/rooms", retry, 200);

      expect(replay).toEqual(first);
      expect(events).toHaveLength(count);

      const next = await expectStatus<RoomMutation>(
        server,
        "POST",
        "/api/v1/rooms",
        { ...body, clientRoomId: `next-${type}` },
        201,
      );

      expect(next.room.id).toBe(first.room.id + 1);

      if (next.detail !== null && first.detail !== null)
        expect(next.detail.membership.id).toBe(first.detail.membership.id + 1);
    }
  });

  it("refuses changed creation parameters without allocating ids, granting members or publishing", async () => {
    const { server } = harness();
    const events = collect(server);

    for (const type of ["open", "closed", "voice", "stage", "board"] as const) {
      const common = { clientRoomId: `conflict-${type}`, name: "Once", iconName: "fire" };

      const body =
        type === "open" ? { ...common, type } : { ...common, type, userIds: [viewer, users.maya] };

      const first = await expectStatus<RoomMutation>(server, "POST", "/api/v1/rooms", body, 201);

      const count = events.length;

      const changedType =
        type === "open"
          ? { ...common, type: "closed", userIds: [viewer, users.maya] }
          : { ...common, type: "open" };

      const retries = [
        { ...body, name: "Different" },
        { ...body, iconName: "smile" },
        { ...body, iconName: "invalid_retry_icon" },
        changedType,
        ...(type === "open"
          ? [
              { ...body, userIds: [users.sam] },
              { ...body, addEveryone: true },
            ]
          : [{ ...body, userIds: [viewer, users.sam] }]),
      ];

      for (const retry of retries) {
        const response = await send(server, "POST", "/api/v1/rooms", retry);

        expect(response.status).toBe(409);
        expect(field(field(response.json, "error"), "_tag")).toBe("Conflict");
        expect(field(field(response.json, "error"), "message")).toBe(
          "clientRoomId was already used with different room parameters",
        );
        expect(events).toHaveLength(count);
      }

      expect(await expectStatus<RoomMutation>(server, "POST", "/api/v1/rooms", body, 200)).toEqual(
        first,
      );

      const next = await expectStatus<RoomMutation>(
        server,
        "POST",
        "/api/v1/rooms",
        { ...body, clientRoomId: `next-conflict-${type}` },
        201,
      );

      expect(next.room.id).toBe(first.room.id + 1);

      if (next.detail !== null && first.detail !== null)
        expect(next.detail.membership.id).toBe(first.detail.membership.id + 1);
    }
  });

  it("rejects missing and blank creation keys in the structured validation shape", async () => {
    const { server } = harness();
    const events = collect(server);

    for (const body of [
      { type: "open", name: "Never" },
      { type: "open", name: "Never", clientRoomId: "" },
      { type: "open", name: "Never", clientRoomId: " \t\n " },
    ]) {
      const response = await send(server, "POST", "/api/v1/rooms", body);

      expect(response.status).toBe(422);
      expect(field(field(response.json, "error"), "_tag")).toBe("Validation");
      expect(field(response.json, "error")).toMatchObject({
        fields: { clientRoomId: ["can't be blank"] },
      });
    }

    expect(events).toEqual([]);
  });

  it("supplies defaults for every type and readable form capabilities", async () => {
    const { server } = harness();

    for (const type of ["open", "closed", "direct", "voice", "stage", "board"] as const) {
      const form = await get<RoomForm>(server, `/api/v1/rooms/new?type=${type}`);

      expect(form.type).toBe(type);
      expect(form.roomId).toBeNull();

      expect(form.userIds).toEqual(type === "direct" ? [] : [viewer]);
      expect(form.canSubmit).toBe(true);
      expect(form.canDelete).toBe(false);
      expect(form.candidateIds).not.toContain(users.dana);
    }

    const edit = await get<RoomForm>(server, `/api/v1/rooms/${rooms.dmMaya}/edit`);

    expect(edit).toMatchObject({
      type: "direct",
      canSubmit: false,
      canLeave: true,
      canDelete: true,
    });
    expect(edit.displayMemberIds).toEqual([users.maya]);
  });

  it("creates every non-direct kind, preserving explicit membership and stage creator host", async () => {
    const { server } = harness();
    const events = collect(server);

    for (const type of ["open", "closed", "voice", "stage", "board"] as const) {
      const body =
        type === "open"
          ? { type, clientRoomId: `room-${type}`, name: null, iconName: " :FIRE: " }
          : {
              type,
              clientRoomId: `room-${type}`,
              name: null,
              iconName: " :FIRE: ",
              userIds: [users.maya, users.dana],
            };

      const created = await expectStatus<RoomMutation>(server, "POST", "/api/v1/rooms", body, 201);

      expect(created.room).toMatchObject({ kind: type, name: null, iconName: "fire" });

      if (type === "open" || type === "stage") {
        expect(created.detail).not.toBeNull();
      } else {
        expect(created.detail).toBeNull();
        expect(created.row).toBeNull();
        expect(
          (await server.handle({ method: "GET", path: `/api/v1/rooms/${created.room.id}` })).status,
        ).toBe(404);
      }

      if (type === "stage") expect(created.detail?.membership.stageRole).toBe("host");
    }

    expect(
      events.every(
        (event) => event.type === "sidebar.row.upserted" || event.type === "sidebar.row.removed",
      ),
    ).toBe(true);
    expect(
      events.every((event) => "refreshRoom" in event.data && event.data.refreshRoom === true),
    ).toBe(true);
  });

  it("distinguishes preserve/clear patches, converts only open/closed, and returns self-removal success", async () => {
    const { server } = harness();
    const path = `/api/v1/rooms/${rooms.quiet}`;

    const renamed = await expectStatus<RoomMutation>(
      server,
      "PATCH",
      path,
      { type: "open", name: "Renamed", iconName: "fire" },
      200,
    );

    const retained = await expectStatus<RoomMutation>(server, "PATCH", path, { type: "open" }, 200);

    expect(retained.room.name).toBe(renamed.room.name);
    expect(retained.room.iconName).toBe("fire");
    expect(retained.detail?.memberCount).toBe(2);

    const cleared = await expectStatus<RoomMutation>(
      server,
      "PATCH",
      path,
      { type: "open", name: null, iconName: null },
      200,
    );

    expect(cleared.room.name).toBeNull();
    expect(cleared.room.iconName).toBeNull();
    const conversion = await send(server, "PATCH", path, { type: "board", userIds: [viewer] });

    expect(conversion.status).toBe(422);
    expect(field(field(conversion.json, "error"), "_tag")).toBe("Validation");
    expect(field(field(conversion.json, "error"), "message")).toBe(
      "Type cannot convert this room to that type",
    );
    expect(field(field(conversion.json, "error"), "fields")).toEqual({
      type: ["cannot convert this room to that type"],
    });

    const spacedIcon = await expectStatus<RoomMutation>(
      server,
      "PATCH",
      path,
      { type: "open", iconName: ": FIRE :" },
      200,
    );

    expect(spacedIcon.room.iconName).toBe("fire");

    const converted = await expectStatus<RoomMutation>(
      server,
      "PATCH",
      path,
      { type: "closed", userIds: [viewer, users.sam] },
      200,
    );

    const openAgain = await expectStatus<RoomMutation>(
      server,
      "PATCH",
      path,
      { type: "open" },
      200,
    );

    expect(converted.detail?.memberCount).toBe(2);
    expect(openAgain.detail?.memberCount).toBe(2);

    const removed = await expectStatus<RoomMutation>(
      server,
      "PATCH",
      path,
      { type: "closed", userIds: [users.maya] },
      200,
    );

    expect(removed.room.kind).toBe("closed");
    expect(removed.detail).toBeNull();
    expect((await server.handle({ method: "GET", path })).status).toBe(404);
  });

  it("keeps the members of a metadata-only patch, and needs them to make a channel private", async () => {
    const { server } = harness();
    const path = `/api/v1/rooms/${rooms.launchPlanning}`;
    const before = await get<RoomForm>(server, `${path}/edit`);

    const retitled = await expectStatus<RoomMutation>(
      server,
      "PATCH",
      path,
      { type: "closed", topic: "Launch week" },
      200,
    );

    expect(retitled.room.topic).toBe("Launch week");
    expect((await get<RoomForm>(server, `${path}/edit`)).memberIds).toEqual(before.memberIds);

    const unnamed = await send(server, "PATCH", `/api/v1/rooms/${rooms.quiet}`, { type: "closed" });

    expect(unnamed.status).toBe(422);
    expect(field(field(unnamed.json, "error"), "fields")).toEqual({ userIds: ["is required"] });
  });

  it("initializes new stage members as listeners and preserves mentions defaults", async () => {
    const { server } = harness();

    const created = await expectStatus<RoomMutation>(
      server,
      "POST",
      "/api/v1/rooms",
      {
        type: "stage",
        clientRoomId: "new-stage",
        name: "Stage",
        iconName: null,
        userIds: [viewer, users.priya],
      },
      201,
    );

    const edit = await get<RoomForm>(server, `/api/v1/rooms/${created.room.id}/edit`);

    expect(created.detail?.membership.involvement).toBe("mentions");
    expect(edit.defaultInvolvement).toBe("mentions");
    expect(edit.stageRoles).toEqual([
      { userId: viewer, role: "host" },
      { userId: users.priya, role: "listener" },
    ]);
  });

  it("refuses invalid icon and last stage host before changing fields or publications", async () => {
    const { server } = harness();
    const path = `/api/v1/rooms/${rooms.townHall}`;
    const before = await get<RoomForm>(server, `${path}/edit`);
    const events = collect(server);

    const invalid = await send(server, "PATCH", path, {
      type: "stage",
      name: "Changed",
      iconName: "missing_icon",
      userIds: [viewer],
    });

    expect(invalid.status).toBe(422);
    expect(field(field(invalid.json, "error"), "fields")).toEqual({
      iconName: ["is not a known icon"],
    });
    expect(field(field(invalid.json, "error"), "message")).toBe("Icon name is not a known icon");
    expect(
      (await send(server, "PATCH", path, { type: "stage", name: "Changed", userIds: [users.maya] }))
        .status,
    ).toBe(422);

    expect(await get<RoomForm>(server, `${path}/edit`)).toEqual(before);
    expect(events).toEqual([]);
    const unknown = await send(server, "PATCH", path, { type: "stage", userIds: [999999] });

    expect(unknown.status).toBe(422);
    expect(field(field(unknown.json, "error"), "fields")).toEqual({
      userIds: ["Promote another host before removing Riel St. Amand"],
    });
    expect(field(field(unknown.json, "error"), "message")).toBe(
      "Promote another host before removing Riel St. Amand",
    );
    expect(await get<RoomForm>(server, `${path}/edit`)).toEqual(before);
    expect(events).toEqual([]);

    const empty = await expectStatus<RoomMutation>(
      server,
      "PATCH",
      path,
      { type: "stage", userIds: [] },
      200,
    );

    expect(empty.detail).toBeNull();
    expect(empty.row).toBeNull();
  });

  it("keeps ordinary members read-only and respects pair/group direct deletion policy", async () => {
    const { clock } = harness();
    const world = buildWorld(clock.now(), 1);
    const user = world.users.get(viewer);

    if (user === undefined) throw new Error("Missing seeded viewer");
    world.users.set(viewer, { ...user, role: "member" });

    const unsupported = () => {
      throw new Error("Unused context seam");
    };

    const ctx: S2Context = {
      world: () => world,
      now: () => clock.now(),
      scheduler: clock,
      publish: () => {},
      uuid: () => "",
      hex: () => "",
      mentionables: () => [],
      roomOr404: (id) => {
        const room = world.rooms.get(id);

        if (room === undefined) throw notFound();

        return room;
      },
      usersFor: (ids) => [...world.users.values()].filter((user) => [...ids].includes(user.id)),
      displayName: (record) => record.room.name ?? "",
      sidebarRow: unsupported,
      roomDetail: unsupported,
      isNoteToSelf: () => false,
      postToRoom: unsupported,
    };

    const management = createRoomManagement(
      ctx,
      { roomCreationRestricted: () => false, hasIcon: () => false },
      {
        roomRoles: () => new Map(),
        reviseRoom: () => {},
        removeRoom: () => {},
      },
    );

    const request = async (method: string, path: string, body?: Parameters<typeof dispatch>[4]) => {
      const run = dispatch(management.routes, method, path, new URLSearchParams(), body);

      if (run === null) throw new Error("Missing management route");

      return await run();
    };

    const edit = (await request("GET", `/rooms/${rooms.quiet}/edit`)).json;

    expect(field(edit, "canSubmit")).toBe(false);
    await expect(
      request("PATCH", `/rooms/${rooms.quiet}`, { type: "open", name: "Changed" }),
    ).rejects.toMatchObject({ status: 403 });
    await expect(request("DELETE", `/rooms/${rooms.groupDm}`)).rejects.toMatchObject({
      status: 403,
    });
    expect((await request("DELETE", `/rooms/${rooms.dmMaya}`)).status).toBe(200);
    await expect(request("PATCH", `/rooms/${rooms.groupDm}`, null)).rejects.toMatchObject({
      status: 404,
    });
  });

  it("leaves any room, deleting only a solo direct, and enforces CSRF", async () => {
    const { server } = harness();

    expect(
      (
        await server.handle({
          method: "POST",
          path: "/api/v1/rooms",
          body: { type: "open", name: null, iconName: null },
        })
      ).status,
    ).toBe(422);
    const left = await send(server, "DELETE", `/api/v1/rooms/${rooms.groupDm}/membership`);

    expect(left.json).toEqual({ roomId: rooms.groupDm, deleted: false });
    expect(
      (await server.handle({ method: "GET", path: `/api/v1/rooms/${rooms.groupDm}/edit` })).status,
    ).toBe(404);

    const solo = await expectStatus<{ room: { id: number } }>(
      server,
      "POST",
      "/api/v1/directs",
      { userIds: [] },
      201,
    );

    expect((await send(server, "DELETE", `/api/v1/rooms/${solo.room.id}/membership`)).json).toEqual(
      { roomId: solo.room.id, deleted: true },
    );
  });

  it("offers leaving every room the viewer is in", async () => {
    const { server } = harness();

    for (const roomId of [rooms.quiet, rooms.launchPlanning, rooms.lounge, rooms.townHall]) {
      expect((await get<RoomForm>(server, `/api/v1/rooms/${roomId}/edit`)).canLeave).toBe(true);
    }
  });

  it("leaves a channel without deleting it; an open one can be joined again", async () => {
    const { server } = harness();
    const events = collect(server, ["user"]);

    for (const roomId of [rooms.quiet, rooms.launchPlanning, rooms.lounge, rooms.townHall]) {
      const left = await send(server, "DELETE", `/api/v1/rooms/${roomId}/membership`);

      expect(left.json).toEqual({ roomId, deleted: false });
      expect(events).toContainEqual(
        expect.objectContaining({
          type: "sidebar.row.removed",
          data: { roomId, refreshRoom: true },
        }),
      );
      // Gone for the viewer, there for everyone else.
      expect((await send(server, "GET", `/api/v1/rooms/${roomId}`)).status).toBe(404);
    }

    const sidebar = await get<{ rows: { room: { id: number } }[] }>(server, "/api/v1/sidebar");

    expect(sidebar.rows.map((row) => row.room.id)).not.toContain(rooms.quiet);

    const browse = await get<{ channels: { roomId: number; joined: boolean }[] }>(
      server,
      "/api/v1/rooms/browse?joinable=1",
    );

    expect(browse.channels).toContainEqual(expect.objectContaining({ roomId: rooms.quiet }));
    expect(browse.channels.find((channel) => channel.roomId === rooms.quiet)?.joined).toBe(false);
    expect((await send(server, "POST", `/api/v1/rooms/${rooms.quiet}/join`)).status).toBe(200);
  });

  it("publishes workspace.layout.updated once when rejoining a placed open channel", async () => {
    const { server } = harness();
    const events = collect(server);

    const category = await expectStatus<{ id: number }>(
      server,
      "POST",
      "/api/v1/workspace_categories",
      { name: "Shared channels" },
      201,
    );

    await expectStatus(
      server,
      "PUT",
      `/api/v1/rooms/${rooms.quiet}/workspace_category`,
      { workspaceCategoryId: category.id, position: 0 },
      200,
    );
    expect((await send(server, "DELETE", `/api/v1/rooms/${rooms.quiet}/membership`)).status).toBe(
      200,
    );

    const beforeJoin = events.length;

    expect((await send(server, "POST", `/api/v1/rooms/${rooms.quiet}/join`)).status).toBe(200);

    const joinEvents = events.slice(beforeJoin);

    expect(joinEvents.map((event) => event.type)).toEqual([
      "sidebar.row.upserted",
      "workspace.layout.updated",
    ]);

    const afterJoin = events.length;

    expect((await send(server, "POST", `/api/v1/rooms/${rooms.quiet}/join`)).status).toBe(200);
    expect(events.slice(afterJoin)).toEqual([]);
  });

  it("stores a voice user limit on PATCH, clears it with null, and refuses other values", async () => {
    const { server } = harness();
    const path = `/api/v1/rooms/${rooms.quiet}`;

    const set = await expectStatus<RoomMutation>(
      server,
      "PATCH",
      path,
      { type: "open", voiceUserLimit: 99 },
      200,
    );

    expect(set.room.voiceUserLimit).toBe(99);

    const edit = await get<{ voiceUserLimit: number | null }>(
      server,
      `/api/v1/rooms/${rooms.quiet}/edit`,
    );

    expect(edit.voiceUserLimit).toBe(99);

    const cleared = await expectStatus<RoomMutation>(
      server,
      "PATCH",
      path,
      { type: "open", voiceUserLimit: null },
      200,
    );

    expect(cleared.room.voiceUserLimit).toBeNull();

    const refused = await send(server, "PATCH", path, { type: "open", voiceUserLimit: 12345 });

    expect(refused.status).toBe(422);
    expect(field(field(refused.json, "error"), "_tag")).toBe("Validation");
  });
  it("stores a voice bitrate on PATCH, clears it with null, and refuses other values", async () => {
    const { server } = harness();
    const path = `/api/v1/rooms/${rooms.quiet}`;

    const set = await expectStatus<RoomMutation>(
      server,
      "PATCH",
      path,
      { type: "open", voiceBitrate: 384_000 },
      200,
    );

    expect(set.room.voiceBitrate).toBe(384_000);

    const edit = await get<{ voiceBitrate: number | null }>(
      server,
      `/api/v1/rooms/${rooms.quiet}/edit`,
    );

    expect(edit.voiceBitrate).toBe(384_000);

    const cleared = await expectStatus<RoomMutation>(
      server,
      "PATCH",
      path,
      { type: "open", voiceBitrate: null },
      200,
    );

    expect(cleared.room.voiceBitrate).toBeNull();

    const refused = await send(server, "PATCH", path, { type: "open", voiceBitrate: 12345 });

    expect(refused.status).toBe(422);
    expect(field(field(refused.json, "error"), "_tag")).toBe("Validation");
  });

  it("starts new public channels with only the creator, optional active userIds, or addEveryone", async () => {
    const { server } = harness();

    const solo = await expectStatus<RoomMutation>(
      server,
      "POST",
      "/api/v1/rooms",
      { type: "open", clientRoomId: "open-solo", name: "test", iconName: null },
      201,
    );

    expect(solo.detail?.memberCount).toBe(1);
    expect((await get<RoomForm>(server, `/api/v1/rooms/${solo.room.id}/edit`)).userIds).toEqual([
      viewer,
    ]);

    const picked = await expectStatus<RoomMutation>(
      server,
      "POST",
      "/api/v1/rooms",
      {
        type: "open",
        clientRoomId: "open-picked",
        name: "picked",
        iconName: null,
        userIds: [users.maya, users.dana, 999999],
      },
      201,
    );

    expect(picked.detail?.memberCount).toBe(2);
    expect((await get<RoomForm>(server, `/api/v1/rooms/${picked.room.id}/edit`)).userIds).toEqual([
      users.maya,
      viewer,
    ]);

    const everyone = await expectStatus<RoomMutation>(
      server,
      "POST",
      "/api/v1/rooms",
      {
        type: "open",
        clientRoomId: "open-everyone",
        name: "all-hands",
        iconName: null,
        addEveryone: true,
      },
      201,
    );

    expect(everyone.detail?.memberCount).toBeGreaterThan(2);
  });

  it("excludes personal agents from open-channel candidates, explicit userIds, and addEveryone", async () => {
    const { server } = harness();
    const form = await get<RoomForm>(server, "/api/v1/rooms/new?type=open");

    expect(form.candidateIds).not.toContain(agents.scout);
    expect(form.candidateIds).not.toContain(agents.quill);
    expect(form.candidateIds).toContain(agents.ember);
    expect(form.candidateIds).toContain(agents.atlas);
    expect(form.candidateIds).toContain(users.maya);

    const explicit = await expectStatus<RoomMutation>(
      server,
      "POST",
      "/api/v1/rooms",
      {
        type: "open",
        clientRoomId: "open-no-personal-explicit",
        name: "explicit-open",
        iconName: null,
        userIds: [users.maya, agents.scout, agents.quill, agents.atlas],
      },
      201,
    );

    const explicitEdit = await get<RoomForm>(server, `/api/v1/rooms/${explicit.room.id}/edit`);

    expect(explicitEdit.memberIds).not.toContain(agents.scout);
    expect(explicitEdit.memberIds).not.toContain(agents.quill);
    expect(explicitEdit.memberIds).toContain(viewer);
    expect(explicitEdit.memberIds).toContain(users.maya);
    expect(explicitEdit.memberIds).toContain(agents.atlas);

    const everyone = await expectStatus<RoomMutation>(
      server,
      "POST",
      "/api/v1/rooms",
      {
        type: "open",
        clientRoomId: "open-no-personal-everyone",
        name: "everyone-open",
        iconName: null,
        addEveryone: true,
      },
      201,
    );

    const everyoneEdit = await get<RoomForm>(server, `/api/v1/rooms/${everyone.room.id}/edit`);

    expect(everyoneEdit.memberIds).not.toContain(agents.scout);
    expect(everyoneEdit.memberIds).not.toContain(agents.quill);
    expect(everyoneEdit.memberIds).toContain(viewer);
    expect(everyoneEdit.memberIds).toContain(users.maya);
    expect(everyoneEdit.memberIds).toContain(agents.atlas);
    expect(everyoneEdit.memberIds.length).toBe(form.candidateIds.length);
  });

  it("compares open-channel creation replays against the original request instead of live roster", async () => {
    const { server } = harness();
    const form = await get<RoomForm>(server, "/api/v1/rooms/new?type=open");

    const soloBody: CreateRoom = {
      type: "open",
      clientRoomId: "mock-replay-after-roster-change",
      name: "solo-replay",
      iconName: null,
    };

    const solo = await expectStatus<RoomMutation>(server, "POST", "/api/v1/rooms", soloBody, 201);

    // Simulate another member joining the room after creation (mutating live roster via closed->open roundtrip).
    await expectStatus<RoomMutation>(
      server,
      "PATCH",
      `/api/v1/rooms/${solo.room.id}`,
      { type: "closed", userIds: [viewer, users.maya] },
      200,
    );
    await expectStatus<RoomMutation>(
      server,
      "PATCH",
      `/api/v1/rooms/${solo.room.id}`,
      { type: "open" },
      200,
    );

    const replaySolo = await expectStatus<RoomMutation>(
      server,
      "POST",
      "/api/v1/rooms",
      soloBody,
      200,
    );

    expect(replaySolo.room.id).toBe(solo.room.id);

    // Switching addEveryone: true <-> matching explicit userIds must return 409 Conflict.
    await expectStatus<RoomMutation>(
      server,
      "POST",
      "/api/v1/rooms",
      {
        type: "open",
        clientRoomId: "mock-flip-from-everyone",
        name: "flip-a",
        iconName: null,
        addEveryone: true,
      },
      201,
    );

    const flippedToExplicit = await send(server, "POST", "/api/v1/rooms", {
      type: "open",
      clientRoomId: "mock-flip-from-everyone",
      name: "flip-a",
      iconName: null,
      addEveryone: false,
      userIds: form.candidateIds,
    });

    expect(flippedToExplicit.status).toBe(409);

    await expectStatus<RoomMutation>(
      server,
      "POST",
      "/api/v1/rooms",
      {
        type: "open",
        clientRoomId: "mock-flip-to-everyone",
        name: "flip-b",
        iconName: null,
        addEveryone: false,
        userIds: form.candidateIds,
      },
      201,
    );

    const flippedToEveryone = await send(server, "POST", "/api/v1/rooms", {
      type: "open",
      clientRoomId: "mock-flip-to-everyone",
      name: "flip-b",
      iconName: null,
      addEveryone: true,
    });

    expect(flippedToEveryone.status).toBe(409);
  });
});
