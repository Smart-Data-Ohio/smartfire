import { describe, expect, it } from "vitest";
import { field } from "../json.ts";
import { createMockServer, SEED_IDS } from "../server.ts";

function csrfHeaders(csrfToken: string) {
  return { "x-csrf-token": csrfToken };
}

describe("mock room doc endpoints", () => {
  it("supports default empty doc, saves, idempotent no-op, 409 conflict, and paginated history", async () => {
    const server = createMockServer();
    const roomId = SEED_IDS.rooms.general;
    const headers = csrfHeaders(server.csrfToken());

    const initial = await server.handle({
      method: "GET",
      path: `/api/v1/rooms/${roomId}/doc`,
    });

    expect(initial.status).toBe(200);
    expect(initial.json).toMatchObject({
      roomId,
      body: "",
      version: 0,
      canEdit: true,
      maxBytes: 65_536,
    });

    // Idempotent no-op onto v0 keeps version 0.
    const noop = await server.handle({
      method: "PUT",
      path: `/api/v1/rooms/${roomId}/doc`,
      headers,
      body: { body: "", baseVersion: 0 },
    });

    expect(noop.status).toBe(200);
    expect(noop.json).toMatchObject({ version: 0 });

    // Save v1 (normalizes CRLF).
    const v1 = await server.handle({
      method: "PUT",
      path: `/api/v1/rooms/${roomId}/doc`,
      headers,
      body: { body: "# Runbook\r\nStep 1", baseVersion: 0 },
    });

    expect(v1.status).toBe(200);
    expect(v1.json).toMatchObject({
      version: 1,
      body: "# Runbook\nStep 1",
    });

    // Stale baseVersion returns 409 DocConflict with latest doc.
    const conflict = await server.handle({
      method: "PUT",
      path: `/api/v1/rooms/${roomId}/doc`,
      headers,
      body: { body: "stale", baseVersion: 0 },
    });

    expect(conflict.status).toBe(409);
    const conflictError = field(conflict.json, "error");

    expect(field(conflictError, "_tag")).toBe("DocConflict");
    expect(field(conflictError, "doc")).toMatchObject({ version: 1, body: "# Runbook\nStep 1" });

    // Second edit + history paging.
    const v2 = await server.handle({
      method: "PUT",
      path: `/api/v1/rooms/${roomId}/doc`,
      headers,
      body: { body: "# Runbook v2", baseVersion: 1 },
    });

    expect(v2.status).toBe(200);
    expect(v2.json).toMatchObject({ version: 2 });

    const page1 = await server.handle({
      method: "GET",
      path: `/api/v1/rooms/${roomId}/doc/versions?limit=1`,
    });

    expect(page1.status).toBe(200);
    expect(page1.json).toMatchObject({
      hasMore: true,
      nextBeforeVersion: 2,
      versions: [{ version: 2, body: "# Runbook v2" }],
    });

    const page2 = await server.handle({
      method: "GET",
      path: `/api/v1/rooms/${roomId}/doc/versions?beforeVersion=2&limit=5`,
    });

    expect(page2.status).toBe(200);
    expect(page2.json).toMatchObject({
      hasMore: false,
      nextBeforeVersion: null,
      versions: [{ version: 1, body: "# Runbook\nStep 1" }],
    });

    server.dispose();
  });
});
