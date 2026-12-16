import { expect, it } from "vitest";
import type { DirectUpload } from "../../src/gen/DirectUpload.ts";
import type { NotificationSoundLibrary } from "../../src/gen/NotificationSoundLibrary.ts";
import type { Settings } from "../../src/gen/Settings.ts";
import { tinyWav } from "../s5/soundboard.ts";
import { type MockServer, SEED_IDS } from "../server.ts";
import { md5Base64 } from "./digest.ts";
import { collect, expectStatus, get, harness, messageBody, NOW, send } from "./testing.ts";

const SETTINGS = "/api/v1/settings";

const SOUNDS = `${SETTINGS}/notification_sounds`;

const SELECT = `${SETTINGS}/notification_sound`;

const NOTIFICATIONS = `${SETTINGS}/notifications`;

async function upload(server: MockServer, contentType = "audio/wav", bytes = tinyWav(330)) {
  const file = await expectStatus<DirectUpload>(
    server,
    "POST",
    "/api/v1/uploads",
    { filename: "bell.wav", byteSize: bytes.length, checksum: md5Base64(bytes), contentType },
    200,
  );

  const put = await server.handleBinary({
    method: "PUT",
    path: file.uploadUrl,
    bytes,
    headers: { "Content-Type": contentType },
  });

  expect(put.status).toBe(204);

  return file.signedId;
}

it("publishes the selected sound, its volume and the return to the chime", async () => {
  const { server } = harness();
  const events = collect(server);

  const initial = await get<Settings>(server, SETTINGS);
  expect(await get(server, SOUNDS)).toEqual({
    sounds: [],
    selectedId: null,
    capacity: 20,
    revision: initial.revision,
    evaluatedAt: initial.evaluatedAt,
  });
  const signedId = await upload(server);

  const added = await expectStatus<NotificationSoundLibrary>(
    server,
    "POST",
    SOUNDS,
    { signedId, name: " Bell " },
    201,
  );

  const sound = added.sounds[0];

  expect(sound).toMatchObject({ name: "Bell", volume: 100 });
  const path = `${SOUNDS}/${sound?.id}`;
  const choice = { soundId: sound?.id ?? -1 };
  await expectStatus(server, "PATCH", path, { volume: 35 }, 200);
  expect(events).toEqual([]);
  const chosen = await expectStatus<NotificationSoundLibrary>(server, "PUT", SELECT, choice, 200);

  expect(chosen.selectedId).toBe(sound?.id);
  await expectStatus(server, "PUT", SELECT, {}, 422);
  expect(await get(server, SOUNDS)).toEqual(chosen);

  const changed = await expectStatus<NotificationSoundLibrary>(
    server,
    "PATCH",
    path,
    { volume: 0 },
    200,
  );

  expect(changed.sounds[0]?.volume).toBe(0);
  await expectStatus(server, "PUT", SELECT, { soundId: null }, 200);
  await expectStatus(server, "PUT", SELECT, choice, 200);
  const removed = await expectStatus<NotificationSoundLibrary>(server, "DELETE", path, null, 200);

  const final = await get<Settings>(server, SETTINGS);
  expect(removed).toEqual({
    sounds: [],
    selectedId: null,
    capacity: 20,
    revision: final.revision,
    evaluatedAt: final.evaluatedAt,
  });
  expect(await get(server, SOUNDS)).toEqual(removed);
  expect(events.map((event) => event.type)).toEqual(Array(5).fill("settings.updated"));

  const snapshots = events.flatMap((event) =>
    event.type === "settings.updated" ? [event.data] : [],
  );

  expect(
    snapshots.map((entry) => [
      entry.revision,
      entry.notifications.messageSoundUrl,
      entry.notifications.messageSoundVolume,
    ]),
  ).toEqual([
    [1, sound?.audioUrl, 35],
    [2, sound?.audioUrl, 0],
    [3, null, 100],
    [4, sound?.audioUrl, 0],
    [5, null, 100],
  ]);
  expect(await get(server, SETTINGS)).toEqual(snapshots.at(-1));
});

it("keeps the chime volume and rejects invalid percentages without broadcasting", async () => {
  const { server } = harness();
  const events = collect(server);

  for (const messageChimeVolume of [-1, 101, 0.5, "10"]) {
    await expectStatus(server, "PATCH", NOTIFICATIONS, { messageChimeVolume }, 422);
  }

  expect(events).toEqual([]);
  await expectStatus(server, "PATCH", NOTIFICATIONS, { messageChimeVolume: 0 }, 200);
  const saved = await get<Settings>(server, SETTINGS);

  expect(saved.notifications.messageChimeVolume).toBe(0);
  expect(events).toMatchObject([{ type: "settings.updated", data: saved }]);

  const unchanged = await expectStatus<Settings>(
    server,
    "PATCH",
    NOTIFICATIONS,
    { messageChimeVolume: null },
    200,
  );

  expect(unchanged.notifications.messageChimeVolume).toBe(0);
  const invalid = await send(server, "PATCH", NOTIFICATIONS, { messageChimeVolume: 101 });
  expect(invalid.json).toMatchObject({
    error: { fields: { messageChimeVolume: ["must be between 0 and 100"] } },
  });
});

it("validates the upload, name, library limit, volume and owned ids", async () => {
  const { server } = harness();
  const signedId = await upload(server);
  const post = (id: string, name = "Bell") => send(server, "POST", SOUNDS, { signedId: id, name });

  expect((await post("invalid")).status).toBe(422);
  expect((await post(await upload(server, "audio/wav", Uint8Array.of(1, 2, 3)))).status).toBe(422);
  expect(
    (await post(await upload(server, "audio/wav", new Uint8Array(512 * 1024 + 1)))).status,
  ).toBe(422);
  expect((await post(signedId, "   ")).status).toBe(422);
  expect((await post(signedId, "a".repeat(33))).status).toBe(422);
  expect((await post(signedId, "a".repeat(32))).status).toBe(201);
  expect((await post(signedId)).status).toBe(422);
  const library = await get<NotificationSoundLibrary>(server, SOUNDS);

  for (const volume of [-1, 101, 0.5, "10"]) {
    await expectStatus(server, "PATCH", `${SOUNDS}/${library.sounds[0]?.id}`, { volume }, 422);
  }

  await expectStatus(server, "PUT", SELECT, { soundId: "1" }, 422);
  await expectStatus(server, "PUT", SELECT, { soundId: 99 }, 404);
  await expectStatus(server, "PATCH", `${SOUNDS}/99`, { volume: 20 }, 404);
  await expectStatus(server, "DELETE", `${SOUNDS}/99`, null, 404);

  for (let index = 1; index < 20; index += 1) {
    expect((await post(await upload(server))).status).toBe(201);
  }

  expect((await post(await upload(server))).status).toBe(422);
  expect((await get<NotificationSoundLibrary>(server, SOUNDS)).sounds).toHaveLength(20);
});

it("recognizes audio from stored bytes even when the upload declared another type", async () => {
  const { server } = harness();

  for (const [bytes, type] of [
    [tinyWav(330), "audio/wav"],
    [Uint8Array.of(0x49, 0x44, 0x33), "audio/mpeg"],
    [Uint8Array.of(0xff, 0xfb), "audio/mpeg"],
    [Uint8Array.of(0x4f, 0x67, 0x67, 0x53), "audio/ogg"],
    [Uint8Array.of(0x1a, 0x45, 0xdf, 0xa3), "audio/webm"],
  ] as const) {
    const signedId = await upload(server, "application/octet-stream", bytes);

    const library = await expectStatus<NotificationSoundLibrary>(
      server,
      "POST",
      SOUNDS,
      { signedId, name: type },
      201,
    );

    const audio = await server.handleBinary({
      method: "GET",
      path: library.sounds.at(-1)?.audioUrl ?? "",
      headers: {},
      bytes: new Uint8Array(),
    });

    expect(audio.contentType).toBe(type);
  }
});

it.each(["active", "deleted"])(
  "rejects sound uploads (%s) on messages and scheduled messages",
  async (state) => {
    const { server } = harness();
    const signedId = await upload(server);
    const input = { signedId, name: "Bell" };

    const library = await expectStatus<NotificationSoundLibrary>(
      server,
      "POST",
      SOUNDS,
      input,
      201,
    );

    if (state === "deleted") {
      await expectStatus(server, "DELETE", `${SOUNDS}/${library.sounds[0]?.id}`, null, 200);
    }

    const room = `/api/v1/rooms/${SEED_IDS.rooms.quiet}`;
    await expectStatus(
      server,
      "POST",
      `${room}/messages`,
      messageBody("private-sound", "", { attachmentSignedId: signedId }),
      422,
    );
    await expectStatus(
      server,
      "POST",
      `${room}/scheduled_messages`,
      {
        markdownSource: "",
        sendAt: new Date(NOW + 3600000).toISOString(),
        attachmentSignedIds: [signedId],
      },
      422,
    );
  },
);

it("retains a private upload claim after the sound is deleted", async () => {
  const { server } = harness();
  const input = { signedId: await upload(server), name: "Bell" };
  const created = await expectStatus<NotificationSoundLibrary>(server, "POST", SOUNDS, input, 201);
  await expectStatus(server, "POST", SOUNDS, input, 422);
  await expectStatus(server, "DELETE", `${SOUNDS}/${created.sounds[0]?.id}`, null, 200);
  await expectStatus(server, "POST", SOUNDS, input, 422);
  await expectStatus(
    server,
    "POST",
    "/api/v1/admin/soundboard/sounds",
    { ...input, volume: 1, emoji: null },
    422,
  );
});
