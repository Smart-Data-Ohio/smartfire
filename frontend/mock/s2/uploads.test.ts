import { describe, expect, it } from "vitest";
import type { DirectUpload } from "../../src/gen/DirectUpload.ts";
import type { MessageDTO } from "../../src/gen/MessageDTO.ts";
import type { MessageRead } from "../../src/gen/MessageRead.ts";
import type { ScheduledMessage } from "../../src/gen/ScheduledMessage.ts";
import type { ThreadCreated } from "../../src/gen/ThreadCreated.ts";
import type { MockServer } from "../server.ts";
import { SEED_IDS } from "../server.ts";
import { onboardingMockupPng, utf8 } from "./assets.ts";
import { md5Base64 } from "./digest.ts";
import { errorOf, expectStatus, harness, messageBody, send } from "./testing.ts";

const { rooms, threads, messages } = SEED_IDS;

const GIF = new Uint8Array([
  0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x20, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xff, 0xff, 0xff,
  0x00, 0x00, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x44,
  0x01, 0x00, 0x3b,
]);

function declare(server: MockServer, filename: string, contentType: string, bytes: Uint8Array) {
  return expectStatus<DirectUpload>(
    server,
    "POST",
    "/api/v1/uploads",
    { filename, byteSize: bytes.length, checksum: md5Base64(bytes), contentType },
    200,
  );
}

function put(server: MockServer, upload: DirectUpload, contentType: string, bytes: Uint8Array) {
  return server.handleBinary({
    method: "PUT",
    path: upload.uploadUrl,
    headers: { "Content-Type": contentType },
    bytes,
  });
}

describe("direct uploads", () => {
  it("allows sent uploads in public bot image slots", async () => {
    const { server } = harness();
    const upload = await declare(server, "sent.gif", "image/gif", GIF);

    expect((await put(server, upload, "image/gif", GIF)).status).toBe(204);
    await expectStatus<MessageDTO>(
      server,
      "POST",
      `/api/v1/rooms/${rooms.quiet}/messages`,
      messageBody("sent-bot-image", "", { attachmentSignedId: upload.signedId }),
      201,
    );
    await expectStatus(
      server,
      "POST",
      "/api/v1/admin/bots",
      {
        name: "Public bot",
        avatar: upload.signedId,
      },
      200,
    );
  });

  it("keeps uploaded workspace icon bytes out of shared caches", async () => {
    const { server } = harness();
    const bytes = GIF;
    const upload = await declare(server, "private.gif", "image/gif", bytes);

    expect((await put(server, upload, "image/gif", bytes)).status).toBe(204);
    await expectStatus(
      server,
      "POST",
      "/api/v1/admin/icons",
      {
        name: "private_upload",
        title: "Private upload",
        signedId: upload.signedId,
      },
      200,
    );

    for (const path of ["/icons/private_upload", "/icons/private_upload?still=1"]) {
      const response = await server.handleBinary({ method: "GET", path, bytes: null });

      expect(response.status).toBe(200);
      expect(response.headers["Cache-Control"]).toBe("private, no-store");
    }
  });

  it("declares, uploads and attaches an image, reading its size", async () => {
    const { server } = harness();
    const upload = await declare(server, "pixel art.gif", "image/gif", GIF);

    expect(upload.uploadUrl).toMatch(/^\/rails\/active_storage\/disk\/[0-9a-f]+$/);
    expect(upload.signedId).toMatch(/--[0-9a-f]+$/);
    expect((await put(server, upload, "image/gif", GIF)).status).toBe(204);

    const message = await expectStatus<MessageDTO>(
      server,
      "POST",
      `/api/v1/rooms/${rooms.quiet}/messages`,
      messageBody("upload-1", "", { attachmentSignedId: upload.signedId }),
      201,
    );

    expect(message.attachment).toEqual({
      id: expect.any(Number),
      filename: "pixel art.gif",
      contentType: "image/gif",
      byteSize: GIF.length,
      width: 32,
      height: 16,
      preview: "image",
      url: `/rails/active_storage/blobs/redirect/${upload.signedId}/pixel%20art.gif`,
      downloadUrl: `/rails/active_storage/blobs/redirect/${upload.signedId}/pixel%20art.gif?disposition=attachment`,
      spoiler: false,
      thumbnailUrl: expect.stringMatching(
        /^\/rails\/active_storage\/representations\/redirect\/.+\/pixel%20art\.gif$/,
      ),
    });

    const inline = await server.handleBinary({
      method: "GET",
      path: message.attachment?.url ?? "",
      bytes: null,
    });

    const download = await server.handleBinary({
      method: "GET",
      path: message.attachment?.downloadUrl ?? "",
      bytes: null,
    });

    const thumbnail = await server.handleBinary({
      method: "GET",
      path: message.attachment?.thumbnailUrl ?? "",
      bytes: null,
    });

    expect(inline).toMatchObject({ status: 200, contentType: "image/gif", bytes: GIF });
    expect(inline.headers["Content-Disposition"]).toMatch(/^inline;/);
    expect(download.headers["Content-Disposition"]).toMatch(
      /^attachment; filename="pixel art.gif"/,
    );
    expect(thumbnail.status).toBe(200);
  });

  it("refuses bytes that don't match what was declared", async () => {
    const { server } = harness();
    const upload = await declare(server, "a.gif", "image/gif", GIF);
    const wrongBytes = await put(server, upload, "image/gif", GIF.slice(1));
    const wrongType = await put(server, upload, "image/png", GIF);

    const tampered = GIF.slice();

    tampered[20] = 0x01;

    const wrongSum = await put(server, upload, "image/gif", tampered);

    const unknown = await server.handleBinary({
      method: "PUT",
      path: "/rails/active_storage/disk/nope",
      headers: { "Content-Type": "image/gif" },
      bytes: GIF,
    });

    expect([wrongBytes.status, wrongType.status, wrongSum.status, unknown.status]).toEqual([
      422, 422, 422, 404,
    ]);
  });

  it("expires the upload URL after five minutes", async () => {
    const { server, clock } = harness();
    const upload = await declare(server, "a.gif", "image/gif", GIF);

    clock.advance(5 * 60_000 + 1);
    expect((await put(server, upload, "image/gif", GIF)).status).toBe(404);
  });

  it("requires a finished upload and text unless there's a file", async () => {
    const { server } = harness();
    const upload = await declare(server, "a.gif", "image/gif", GIF);
    const path = `/api/v1/rooms/${rooms.quiet}/messages`;

    const unfinished = await send(
      server,
      "POST",
      path,
      messageBody("u-1", "", { attachmentSignedId: upload.signedId }),
    );

    const bogus = await send(
      server,
      "POST",
      path,
      messageBody("u-2", "hi", { attachmentSignedId: "nope" }),
    );

    const empty = await send(server, "POST", path, messageBody("u-3", ""));

    expect([unfinished.status, bogus.status, empty.status]).toEqual([422, 422, 422]);
    expect(errorOf(empty.json).tag).toBe("Validation");
    expect(
      (await send(server, "POST", "/api/v1/uploads", { filename: "", byteSize: 1, checksum: "x" }))
        .status,
    ).toBe(422);
  });

  it("attaches files to thread replies and new threads", async () => {
    const { server } = harness();
    const bytes = onboardingMockupPng();
    const first = await declare(server, "mockup.png", "image/png", bytes);
    const second = await declare(server, "notes.txt", "text/plain", utf8("notes"));

    await put(server, first, "image/png", bytes);
    await put(server, second, "text/plain", utf8("notes"));

    const reply = await expectStatus<MessageDTO>(
      server,
      "POST",
      `/api/v1/threads/${threads.generalActive}/messages`,
      messageBody("t-1", "", { attachmentSignedId: first.signedId }),
      201,
    );

    expect(reply.attachment).toMatchObject({ width: 1200, height: 750, preview: "image" });

    const created = await expectStatus<ThreadCreated>(
      server,
      "POST",
      `/api/v1/rooms/${rooms.general}/threads`,
      {
        parentMessageId: messages.generalSaved,
        name: "Notes",
        message: messageBody("t-2", "", { attachmentSignedId: second.signedId }),
      },
      201,
    );

    expect(created.message.attachment).toMatchObject({ filename: "notes.txt", preview: "file" });
  });

  it("holds and throttles upload PUTs", async () => {
    const { server, clock } = harness();
    const upload = await declare(server, "a.gif", "image/gif", GIF);
    let status = 0;

    server.holdUploads(true);

    const pending = put(server, upload, "image/gif", GIF).then((response) => {
      status = response.status;
    });

    await Promise.resolve();
    expect(server.pendingUploads()).toBe(1);
    expect(status).toBe(0);

    server.throttleUploads(2000);
    server.releaseUploads();
    await Promise.resolve();
    expect(status).toBe(0);

    clock.advance(2000);
    await pending;
    expect(status).toBe(204);
    expect(server.pendingUploads()).toBe(0);
  });

  it("serves seeded files and 404s unknown ones", async () => {
    const { server } = harness();

    const unknown = await server.handleBinary({
      method: "GET",
      path: "/rails/active_storage/blobs/redirect/nope/a.png",
      bytes: null,
    });

    const wrongMethod = await server.handleBinary({
      method: "DELETE",
      path: "/rails/active_storage/blobs/redirect/nope/a.png",
      bytes: null,
    });

    expect(unknown.status).toBe(404);
    expect(wrongMethod.status).toBe(405);
  });
});

describe("grouped uploads", () => {
  async function finished(server: MockServer, names: readonly string[]) {
    const uploads: DirectUpload[] = [];

    for (const name of names) {
      const bytes = utf8(name);
      const upload = await declare(server, name, "text/plain", bytes);

      await put(server, upload, "text/plain", bytes);
      uploads.push(upload);
    }

    return uploads.map((upload) => upload.signedId);
  }

  it("posts several files as one message, in order, with the first in the legacy slot", async () => {
    const { server } = harness();
    const ids = await finished(server, ["one.txt", "two.txt", "three.txt"]);

    const message = await expectStatus<MessageDTO>(
      server,
      "POST",
      `/api/v1/threads/${threads.generalActive}/messages`,
      messageBody("g-1", "Three files", { attachmentSignedId: null, attachmentSignedIds: ids }),
      201,
    );

    expect(message.attachments?.map((file) => file.filename)).toEqual([
      "one.txt",
      "two.txt",
      "three.txt",
    ]);
    expect(message.attachment?.filename).toBe("one.txt");
  });

  it("keeps the legacy shape for a single file", async () => {
    const { server } = harness();
    const [id = ""] = await finished(server, ["solo.txt"]);

    const message = await expectStatus<MessageDTO>(
      server,
      "POST",
      `/api/v1/rooms/${rooms.quiet}/messages`,
      messageBody("g-2", "", { attachmentSignedId: id }),
      201,
    );

    expect(message.attachment?.filename).toBe("solo.txt");
    expect("attachments" in message).toBe(false);
  });

  it("applies swaps and spoiler flags in order and refuses empty or already-attached uploads", async () => {
    const { server } = harness();

    const [first = "", second = "", replacement = ""] = await finished(server, [
      "old.txt",
      "kept.txt",
      "new.txt",
    ]);

    const sent = await expectStatus<MessageDTO>(
      server,
      "POST",
      `/api/v1/rooms/${rooms.quiet}/messages`,
      messageBody("edit-with-uploads", "", {
        attachmentSignedIds: [first, second],
        attachmentSpoilers: [false, true],
        driveFileIds: ["drive-file-one"],
      }),
      201,
    );

    const all = sent.attachments ?? [];
    const path = `/api/v1/messages/${sent.id}`;

    expect(all.map((file) => file.id)).toEqual([expect.any(Number), expect.any(Number)]);
    await expectStatus(
      server,
      "PATCH",
      path,
      {
        markdownSource: "",
        removeAttachmentIds: all.map((file) => file.id ?? 0),
        removeDriveFileIds: ["drive-file-one"],
      },
      422,
    );
    await expectStatus(
      server,
      "PATCH",
      path,
      {
        markdownSource: "",
        addAttachmentSignedIds: [second],
      },
      422,
    );

    const updated = await expectStatus<MessageDTO>(
      server,
      "PATCH",
      path,
      {
        markdownSource: "",
        removeAttachmentIds: [all[0]?.id ?? 0],
        addAttachmentSignedIds: [replacement],
        removeDriveFileIds: ["drive-file-one"],
        addDriveFileIds: ["drive-file-two"],
        attachmentSpoilers: [false, true],
      },
      200,
    );

    expect(updated.editedAt).toBeNull();
    expect(updated.attachments).toMatchObject([
      { id: all[1]?.id, filename: "kept.txt", spoiler: false },
      { filename: "new.txt", spoiler: true },
    ]);
    expect(updated.cards).toMatchObject([{ kind: "drive", data: { fileId: "drive-file-two" } }]);
  });

  it("refuses more than ten files, repeats, and mixing with the legacy slot", async () => {
    const { server } = harness();
    const ids = await finished(server, ["a.txt", "b.txt"]);
    const path = `/api/v1/rooms/${rooms.quiet}/messages`;
    const [first = "", second = ""] = ids;

    const tooMany = await send(
      server,
      "POST",
      path,
      messageBody("g-3", "", { attachmentSignedIds: Array.from({ length: 11 }, () => first) }),
    );

    const repeated = await send(
      server,
      "POST",
      path,
      messageBody("g-4", "", { attachmentSignedIds: [first, first] }),
    );

    const mixed = await send(
      server,
      "POST",
      path,
      messageBody("g-5", "", { attachmentSignedId: first, attachmentSignedIds: [second] }),
    );

    expect([tooMany.status, repeated.status, mixed.status]).toEqual([422, 422, 422]);
  });
});

describe("attachment spoilers", () => {
  it("keeps mixed flags through message edits", async () => {
    const { server } = harness();
    const first = await declare(server, "secret.gif", "image/gif", GIF);
    const second = await declare(server, "public.gif", "image/gif", GIF);
    await put(server, first, "image/gif", GIF);
    await put(server, second, "image/gif", GIF);

    const message = await expectStatus<MessageDTO>(
      server,
      "POST",
      `/api/v1/rooms/${rooms.general}/messages`,
      messageBody("spoiler-mixed", "", {
        attachmentSignedIds: [first.signedId, second.signedId],
        attachmentSpoilers: [true, false],
      }),
      201,
    );

    expect(message.attachments?.map((file) => file.spoiler)).toEqual([true, false]);

    const edited = await expectStatus<MessageDTO>(
      server,
      "PATCH",
      `/api/v1/messages/${message.id}`,
      { markdownSource: "Caption" },
      200,
    );

    expect(edited.attachments?.map((file) => file.spoiler)).toEqual([true, false]);

    const changed = await expectStatus<MessageDTO>(
      server,
      "PATCH",
      `/api/v1/messages/${message.id}`,
      { markdownSource: "Caption", attachmentSpoilers: [false, true] },
      200,
    );

    expect(changed.attachments?.map((file) => file.spoiler)).toEqual([false, true]);

    const invalid = await send(server, "PATCH", `/api/v1/messages/${message.id}`, {
      markdownSource: "Caption",
      attachmentSpoilers: [],
    });

    expect(invalid.status).toBe(422);
  });

  it("preserves scheduled flags through retained-file reordering, edits and sending", async () => {
    const { server } = harness();
    const first = await declare(server, "scheduled-secret.gif", "image/gif", GIF);
    const second = await declare(server, "scheduled-public.gif", "image/gif", GIF);
    const third = await declare(server, "scheduled-added.gif", "image/gif", GIF);
    await put(server, first, "image/gif", GIF);
    await put(server, second, "image/gif", GIF);
    await put(server, third, "image/gif", GIF);

    const item = await expectStatus<ScheduledMessage>(
      server,
      "POST",
      `/api/v1/rooms/${rooms.general}/scheduled_messages`,
      {
        markdownSource: "",
        sendAt: "2030-01-01T00:00:00Z",
        attachmentSignedIds: [first.signedId, second.signedId],
        attachmentSpoilers: [true, false],
      },
      201,
    );

    const reordered = await expectStatus<ScheduledMessage>(
      server,
      "PATCH",
      `/api/v1/scheduled_messages/${item.id}`,
      { attachmentSignedIds: [second.signedId, first.signedId, third.signedId] },
      200,
    );

    expect(reordered.attachments.map((file) => file.attachment.spoiler)).toEqual([
      false,
      true,
      false,
    ]);
    await expectStatus(
      server,
      "POST",
      `/api/v1/rooms/${rooms.general}/scheduled_messages`,
      {
        markdownSource: "",
        sendAt: "2030-01-01T00:00:00Z",
        attachmentSignedIds: [first.signedId],
        attachmentSpoilers: [false],
      },
      422,
    );

    const changed = await expectStatus<ScheduledMessage>(
      server,
      "PATCH",
      `/api/v1/scheduled_messages/${item.id}`,
      { attachmentSpoilers: [true, false, true] },
      200,
    );

    expect(changed.attachments.map((file) => file.attachment.spoiler)).toEqual([true, false, true]);

    const sent = await expectStatus<ScheduledMessage>(
      server,
      "POST",
      `/api/v1/scheduled_messages/${item.id}/send_now`,
      {},
      200,
    );

    expect(sent.attachments.map((file) => file.attachment.spoiler)).toEqual([true, false, true]);

    const posted = await expectStatus<MessageRead>(
      server,
      "GET",
      `/api/v1/messages/${sent.sentMessageId}`,
      {},
      200,
    );

    expect(posted.message.attachments?.map((file) => file.spoiler)).toEqual([true, false, true]);
  });
});
