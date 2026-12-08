import { describe, expect, it } from "vitest";
import type { DirectCandidateList } from "../../src/gen/DirectCandidateList.ts";
import type { FileList } from "../../src/gen/FileList.ts";
import type { Me } from "../../src/gen/Me.ts";
import type { MemberList } from "../../src/gen/MemberList.ts";
import type { MessagePage } from "../../src/gen/MessagePage.ts";
import type { RoomDetail } from "../../src/gen/RoomDetail.ts";
import type { Sidebar } from "../../src/gen/Sidebar.ts";
import type { SidebarRow } from "../../src/gen/SidebarRow.ts";
import type { StarState } from "../../src/gen/StarState.ts";
import type { Switcher } from "../../src/gen/Switcher.ts";
import type { ThreadCreated } from "../../src/gen/ThreadCreated.ts";
import { SEED_IDS } from "../server.ts";
import { collect, expectStatus, get, harness, messageBody, send } from "./testing.ts";

const { rooms, users, threads, messages, viewer } = SEED_IDS;

describe("directs", () => {
  it("sorts full sidebar names and limits groups without changing the header", async () => {
    const { server } = harness();
    const events = collect(server);

    const created = await expectStatus<SidebarRow>(
      server,
      "POST",
      "/api/v1/directs",
      {
        userIds: [users.theo, users.sam, users.priya, users.maya, users.jonah],
      },
      201,
    );

    const label = "Jonah Lindqvist, Maya Okafor, Priya Raman +2";

    expect(created.sidebarDisplayName).toBe(label);
    expect(created.displayName).toBe(
      "Maya Okafor, Jonah Lindqvist, Priya Raman, Sam Whitfield, Theo Nakamura",
    );
    expect(events.find((event) => event.type === "sidebar.row.upserted")).toMatchObject({
      data: { sidebarDisplayName: label },
    });
    const sidebar = await get<Sidebar>(server, "/api/v1/sidebar");

    expect(sidebar.rows.find((row) => row.room.id === created.room.id)?.sidebarDisplayName).toBe(
      label,
    );
    const header = await get<RoomDetail>(server, `/api/v1/rooms/${created.room.id}`);

    expect(header.displayName).toBe(
      "Maya Okafor, Jonah Lindqvist, Priya Raman, Sam Whitfield, Theo Nakamura",
    );
  });

  it("closes a DM out of the sidebar, keeps it in the switcher, and reopens it", async () => {
    const { server } = harness();
    const events = collect(server);

    await expectStatus(server, "POST", `/api/v1/directs/${rooms.dmMaya}/close`, null, 204);

    // Closing reads it too, as the server does.
    expect(events.slice(-2)).toMatchObject([
      { type: "room.read", data: { roomId: rooms.dmMaya } },
      { type: "sidebar.row.removed", data: { roomId: rooms.dmMaya } },
    ]);

    const sidebar = await get<Sidebar>(server, "/api/v1/sidebar");

    expect(sidebar.rows.some((row) => row.room.id === rooms.dmMaya)).toBe(false);
    // Closing isn't leaving: the room still opens, and the switcher still finds it.
    await get<RoomDetail>(server, `/api/v1/rooms/${rooms.dmMaya}`);

    const switcher = await get<Switcher>(server, "/api/v1/switcher");

    expect(switcher.rooms.some((room) => room.roomId === rooms.dmMaya)).toBe(true);

    const row = await expectStatus<SidebarRow>(
      server,
      "DELETE",
      `/api/v1/directs/${rooms.dmMaya}/close`,
      null,
      200,
    );

    expect(row.membership.involvement).toBe("everything");
    expect(events.at(-1)).toMatchObject({ type: "sidebar.row.upserted" });
  });

  it("refuses to close your notes", async () => {
    const { server } = harness();

    const notes = await expectStatus<SidebarRow>(
      server,
      "POST",
      "/api/v1/directs",
      { userIds: [] },
      201,
    );

    const refused = await send(server, "POST", `/api/v1/directs/${notes.room.id}/close`);

    expect(refused.status).toBe(422);
    expect(refused.json).toMatchObject({
      error: { fields: { roomId: ["Your notes can't be closed"] } },
    });
  });

  it("keeps a closed DM's notification level through reopening and through New message", async () => {
    const { server } = harness();

    await expectStatus(
      server,
      "PUT",
      `/api/v1/rooms/${rooms.groupDm}/involvement`,
      { involvement: "mentions" },
      200,
    );
    await expectStatus(server, "POST", `/api/v1/directs/${rooms.groupDm}/close`, null, 204);

    const reopened = await expectStatus<SidebarRow>(
      server,
      "DELETE",
      `/api/v1/directs/${rooms.groupDm}/close`,
      null,
      200,
    );

    expect(reopened.membership.involvement).toBe("mentions");

    await expectStatus(server, "POST", `/api/v1/directs/${rooms.groupDm}/close`, null, 204);

    const detail = await get<RoomDetail>(server, `/api/v1/rooms/${rooms.groupDm}`);

    const found = await expectStatus<SidebarRow>(
      server,
      "POST",
      "/api/v1/directs",
      { userIds: detail.directMemberIds },
      200,
    );

    expect(found.room.id).toBe(rooms.groupDm);
    expect(found.membership.involvement).toBe("mentions");

    const sidebar = await get<Sidebar>(server, "/api/v1/sidebar");

    expect(sidebar.rows.some((row) => row.room.id === rooms.groupDm)).toBe(true);
  });

  it("lists candidates, you then starred first", async () => {
    const { server } = harness();
    const list = await get<DirectCandidateList>(server, "/api/v1/directs/candidates");

    expect(list.candidates.slice(0, 4).map((row) => row.userId)).toEqual([
      viewer,
      users.maya,
      users.priya,
      users.theo,
    ]);
    expect(list.candidates.slice(1, 4).every((row) => row.starred)).toBe(true);
    expect(list.candidates.find((row) => row.userId === users.ember)?.agent).toBe(true);
    expect(list.candidates.map((row) => row.userId)).not.toContain(users.dana);
  });

  it("reuses the room with the same people", async () => {
    const { server } = harness();
    const events = collect(server);

    const existing = await expectStatus<SidebarRow>(
      server,
      "POST",
      "/api/v1/directs",
      { userIds: [users.maya] },
      200,
    );

    expect(existing.room.id).toBe(rooms.dmMaya);
    expect(events).toEqual([]);
  });

  it("creates a new room and publishes its sidebar row", async () => {
    const { server } = harness();
    const events = collect(server);

    const created = await expectStatus<SidebarRow>(
      server,
      "POST",
      "/api/v1/directs",
      { userIds: [users.sam, users.dana, viewer] },
      201,
    );

    expect(created.room.kind).toBe("direct");
    expect(created.directMemberIds).toEqual([users.sam]);
    expect(created.sidebarDisplayName).toBe("Sam Whitfield");
    expect(events.map((event) => event.type)).toEqual(["sidebar.row.upserted"]);

    const self = await expectStatus<SidebarRow>(
      server,
      "POST",
      "/api/v1/directs",
      { userIds: [] },
      201,
    );

    expect(self.directMemberIds).toEqual([viewer]);

    const crowd = await send(server, "POST", "/api/v1/directs", {
      userIds: [2, 3, 4, 5, 6, 7, 8, 9, 99],
    });

    expect(crowd.status).toBe(201);

    // Unknown and inactive ids are dropped, so this is the same room again.
    const same = await send(server, "POST", "/api/v1/directs", {
      userIds: [2, 3, 4, 5, 6, 7, 8, 9, 11, users.dana],
    });

    expect(same.status).toBe(200);
  });

  it("offers your note-to-self first until you have a row for it", async () => {
    const { server } = harness();
    const before = await get<Sidebar>(server, "/api/v1/sidebar");

    expect(before.directPlaceholderUserIds[0]).toBe(viewer);
    expect(before.users.map((user) => user.id)).toContain(viewer);

    const self = await expectStatus<SidebarRow>(
      server,
      "POST",
      "/api/v1/directs",
      { userIds: [] },
      201,
    );

    const after = await get<Sidebar>(server, "/api/v1/sidebar");

    expect(self.noteToSelf).toBe(true);
    expect(before.noteToSelfRoomId).toBeUndefined();
    expect(after.noteToSelfRoomId).toBe(self.room.id);
    expect(after.directPlaceholderUserIds).not.toContain(viewer);
    expect(after.rows.find((row) => row.room.id === self.room.id)?.directMemberIds).toEqual([
      viewer,
    ]);

    // Only yourself is the same room.
    const again = await send(server, "POST", "/api/v1/directs", { userIds: [viewer] });

    expect(again.status).toBe(200);
  });

  it("grows a group with a system note, and refuses a one-to-one room", async () => {
    const { server } = harness();
    const events = collect(server, [`room:${rooms.groupDm}`]);

    const detail = await expectStatus<RoomDetail>(
      server,
      "POST",
      `/api/v1/directs/${rooms.groupDm}/members`,
      { userIds: [users.sam, users.grace] },
      200,
    );

    expect(detail.memberCount).toBe(5);
    expect(events.map((event) => event.type)).toEqual([
      "message.created",
      "sidebar.row.upserted",
      "sidebar.row.upserted",
    ]);

    const page = await get<MessagePage>(server, `/api/v1/rooms/${rooms.groupDm}/messages`);

    expect(page.messages.at(-1)).toMatchObject({
      systemNote: true,
      markdownSource: null,
      bodyHtml: "added Sam Whitfield and Grace Adeyemi to the group",
    });

    const oneToOne = await send(server, "POST", `/api/v1/directs/${rooms.dmMaya}/members`, {
      userIds: [users.sam],
    });

    const nobody = await send(server, "POST", `/api/v1/directs/${rooms.groupDm}/members`, {
      userIds: [users.sam],
    });

    const full = await send(server, "POST", `/api/v1/directs/${rooms.groupDm}/members`, {
      userIds: [users.maya, users.lucia, users.theo, users.ember, 2],
    });

    expect(oneToOne.status).toBe(422);
    // Nobody new is the model's no-op: the room as it is.
    expect(nobody.status).toBe(200);
    expect(full.status).toBe(200);
  });

  it("treats adding only inactive people as a no-op", async () => {
    // The seed has 9 active people, so a group can't be pushed past 10 here.
    const { server } = harness();

    const group = await expectStatus<SidebarRow>(
      server,
      "POST",
      "/api/v1/directs",
      { userIds: [2, 3, 4, 5, 6, 7, 8, 9] },
      201,
    );

    const events = collect(server);

    const unchanged = await expectStatus<RoomDetail>(
      server,
      "POST",
      `/api/v1/directs/${group.room.id}/members`,
      { userIds: [users.dana] },
      200,
    );

    expect(unchanged.memberCount).toBe(9);
    expect(events).toEqual([]);
  });

  it("renames a group and clears the name", async () => {
    const { server } = harness();
    const path = `/api/v1/directs/${rooms.groupDm}`;

    const renamed = await expectStatus<RoomDetail>(
      server,
      "PATCH",
      path,
      { name: " Launch crew " },
      200,
    );

    expect(renamed.displayName).toBe("Launch crew");

    const cleared = await expectStatus<RoomDetail>(server, "PATCH", path, { name: null }, 200);

    expect(cleared.room.name).toBeNull();
    expect((await send(server, "PATCH", path, { name: "x".repeat(101) })).status).toBe(422);
  });

  it("keeps a closed group closed when it's renamed", async () => {
    const { server } = harness();
    const events = collect(server);

    await expectStatus(server, "POST", `/api/v1/directs/${rooms.groupDm}/close`, null, 204);

    const closedAt = events.length;

    await expectStatus(server, "PATCH", `/api/v1/directs/${rooms.groupDm}`, { name: "Crew" }, 200);

    // The rename's system note doesn't bring it back, nor does any row event.
    const sidebar = await get<Sidebar>(server, "/api/v1/sidebar");

    expect(sidebar.rows.some((row) => row.room.id === rooms.groupDm)).toBe(false);
    expect(
      events
        .slice(closedAt)
        .some(
          (event) =>
            event.type === "sidebar.row.upserted" &&
            "room" in event.data &&
            event.data.room.id === rooms.groupDm,
        ),
    ).toBe(false);

    // A real message from the viewer does.
    await expectStatus(
      server,
      "POST",
      `/api/v1/rooms/${rooms.groupDm}/messages`,
      messageBody("reopen", "hi"),
      201,
    );

    const reopened = await get<Sidebar>(server, "/api/v1/sidebar");

    expect(reopened.rows.some((row) => row.room.id === rooms.groupDm)).toBe(true);
  });

  it("refuses to rename a one-to-one room", async () => {
    const { server } = harness();

    expect(
      (await send(server, "PATCH", `/api/v1/directs/${rooms.dmMaya}`, { name: "Us" })).status,
    ).toBe(422);
  });
});

describe("members and stars", () => {
  it("lists a room's active members with presence and stars", async () => {
    const { server } = harness();
    const list = await get<MemberList>(server, `/api/v1/rooms/${rooms.design}/members`);

    expect(list.members.map((member) => member.userId)).toEqual([
      users.grace,
      users.lucia,
      users.maya,
      viewer,
      users.theo,
    ]);
    expect(list.members.find((member) => member.userId === users.maya)?.starred).toBe(true);
    expect(list.members.find((member) => member.userId === viewer)?.starred).toBe(false);
    expect(list.users).toHaveLength(5);
  });

  it("stars and unstars people, but not yourself", async () => {
    const { server } = harness();
    const path = `/api/v1/users/${users.sam}/star`;

    expect(await expectStatus<StarState>(server, "PUT", path, null, 200)).toEqual({
      userId: users.sam,
      starred: true,
    });
    expect(await expectStatus<StarState>(server, "DELETE", path, null, 200)).toEqual({
      userId: users.sam,
      starred: false,
    });
    expect((await send(server, "PUT", `/api/v1/users/${viewer}/star`)).status).toBe(422);
    expect((await send(server, "PUT", `/api/v1/users/${users.ember}/star`)).status).toBe(422);
  });
});

describe("files", () => {
  it("lists room and thread attachments, newest first, by type and name", async () => {
    const { server } = harness();
    const all = await get<FileList>(server, `/api/v1/rooms/${rooms.general}/files`);

    expect(all.files.map((file) => file.attachment.filename)).toEqual([
      "signups-by-week.svg",
      "signup-funnel.svg",
      "Q3-board-update.pdf",
    ]);
    expect(all.files[1]).toMatchObject({
      messageId: messages.generalThreadFunnel,
      threadId: threads.generalActive,
    });
    expect(all.nextPage).toBeNull();

    const documents = await get<FileList>(
      server,
      `/api/v1/rooms/${rooms.general}/files?type=documents`,
    );

    const named = await get<FileList>(
      server,
      `/api/v1/rooms/${rooms.general}/files?filename=FUNNEL`,
    );

    const code = await get<FileList>(
      server,
      `/api/v1/rooms/${rooms.engineering}/files?type=documents`,
    );

    expect(documents.files.map((file) => file.attachment.filename)).toEqual([
      "Q3-board-update.pdf",
    ]);
    expect(named.files.map((file) => file.attachment.filename)).toEqual(["signup-funnel.svg"]);
    expect(code.files.map((file) => file.attachment.filename)).toEqual(["rate_limiter.rs"]);
  });

  it("lists every file from a thread's grouped first reply", async () => {
    const { server } = harness();
    const ids: string[] = [];

    for (const filename of ["one.txt", "two.txt", "three.txt"]) {
      const upload = await expectStatus<{ signedId: string; uploadUrl: string }>(
        server,
        "POST",
        "/api/v1/uploads",
        {
          filename,
          byteSize: 1,
          checksum: "DMF1ucDxtqgxw5niaXcmYQ==",
          contentType: "text/plain",
        },
        200,
      );

      await server.handleBinary({
        method: "PUT",
        path: upload.uploadUrl,
        headers: { "Content-Type": "text/plain" },
        bytes: new TextEncoder().encode("a"),
      });
      ids.push(upload.signedId);
    }

    await expectStatus(
      server,
      "POST",
      `/api/v1/rooms/${rooms.general}/threads`,
      {
        parentMessageId: messages.generalChart,
        name: "Grouped files",
        message: messageBody("grouped-first-reply", "", { attachmentSignedIds: ids }),
      },
      201,
    );

    const files = await get<FileList>(
      server,
      `/api/v1/rooms/${rooms.general}/files?type=documents`,
    );

    expect(files.files.slice(0, 3).map((file) => file.attachment.filename)).toEqual([
      "one.txt",
      "two.txt",
      "three.txt",
    ]);
  });

  it("pages 30 at a time", async () => {
    const { server } = harness();

    for (let index = 0; index < 31; index++) {
      const upload = await expectStatus<{ signedId: string; uploadUrl: string }>(
        server,
        "POST",
        "/api/v1/uploads",
        {
          filename: `note-${index}.txt`,
          byteSize: 1,
          checksum: "DMF1ucDxtqgxw5niaXcmYQ==",
          contentType: "text/plain",
        },
        200,
      );

      await server.handleBinary({
        method: "PUT",
        path: upload.uploadUrl,
        headers: { "Content-Type": "text/plain" },
        bytes: new TextEncoder().encode("a"),
      });
      await expectStatus(
        server,
        "POST",
        `/api/v1/rooms/${rooms.quiet}/messages`,
        messageBody(`file-${index}`, "", { attachmentSignedId: upload.signedId }),
        201,
      );
    }

    const first = await get<FileList>(server, `/api/v1/rooms/${rooms.quiet}/files`);
    const second = await get<FileList>(server, `/api/v1/rooms/${rooms.quiet}/files?page=2`);

    expect(first.files).toHaveLength(30);
    expect(first.nextPage).toBe(2);
    expect(second.files.map((file) => file.attachment.filename)).toEqual(["note-0.txt"]);
    expect(second.nextPage).toBeNull();
  });
});

describe("switcher", () => {
  it("lists rooms, people and recent threads", async () => {
    const { server } = harness();
    const switcher = await get<Switcher>(server, "/api/v1/switcher");
    const group = switcher.rooms.find((room) => room.roomId === rooms.groupDm);
    const maya = switcher.people.find((person) => person.userId === users.maya);

    expect(group).toMatchObject({ kind: "group", name: "Jonah Lindqvist and Priya Raman" });
    expect(switcher.rooms.find((room) => room.roomId === rooms.random)).toMatchObject({
      kind: "channel",
      muted: true,
      unread: true,
    });
    expect(switcher.rooms.find((room) => room.roomId === rooms.lounge)?.kind).toBe("voice");
    expect(maya?.directRoomId).toBe(rooms.dmMaya);
    expect(switcher.people.find((person) => person.userId === users.sam)?.directRoomId).toBeNull();
    expect(switcher.people.map((person) => person.userId)).not.toContain(users.ember);
    expect(switcher.threads[0]).toMatchObject({ roomName: expect.any(String) });
    expect(switcher.rooms.find((room) => room.roomId === 900)).toMatchObject({
      kind: "board",
      name: "Roadmap",
    });
    expect(switcher.threads.map((thread) => thread.threadId).sort((a, b) => a - b)).toEqual([
      1, 4, 5, 6, 901, 9001, 9002, 9004, 9005, 9006, 9008, 9009, 9010, 9011, 9012,
    ]);
  });

  it("names a direct room's thread by its other members, a note to self's by the viewer", async () => {
    const { server } = harness();

    const notes = await expectStatus<SidebarRow>(
      server,
      "POST",
      "/api/v1/directs",
      { userIds: [] },
      201,
    );

    const roomNames = new Map<number, string | null>();

    for (const roomId of [rooms.dmMaya, rooms.groupDm, notes.room.id]) {
      const parent = server.post(roomId, viewer, "Worth a thread");

      const created = await expectStatus<ThreadCreated>(
        server,
        "POST",
        `/api/v1/rooms/${roomId}/threads`,
        { parentMessageId: parent.id, name: null, message: messageBody(`dm-${roomId}`, "Yes") },
        201,
      );

      const switcher = await get<Switcher>(server, "/api/v1/switcher");
      const listed = switcher.threads.find((row) => row.threadId === created.detail.thread.id);

      roomNames.set(roomId, listed?.roomName ?? null);
    }

    expect(roomNames.get(rooms.dmMaya)).toBe("Maya Okafor");
    expect(roomNames.get(rooms.groupDm)).toBe("Jonah Lindqvist and Priya Raman");
    expect(roomNames.get(notes.room.id)).toBe((await get<Me>(server, "/api/v1/me")).user.name);
  });
});
