import { describe, expect, it } from "vitest";
import { AGENT_IDS } from "../s4/agents.ts";
import { createMockServer } from "../server.ts";

const ROOT = `/api/v1/storage/${AGENT_IDS.ember}`;

const PREVIEW = `/api/v1/storage_preview/${AGENT_IDS.ember}`;

const bytes = (text: string) => new TextEncoder().encode(text);

describe("mock agent storage", () => {
  it("lists the sample files, by folder too, and previews one of each kind", async () => {
    const server = createMockServer();
    const all = await server.handle({ method: "GET", path: ROOT });

    expect(all.status).toBe(200);
    expect(all.json).toMatchObject({ agent: { name: "Ember" }, prefix: "", canWrite: true });

    const reports = await server.handle({ method: "GET", path: `${ROOT}?prefix=reports` });

    expect(reports.json).toMatchObject({
      files: [
        { path: "reports/archive.bin" },
        { path: "reports/signups.csv" },
        { path: "reports/weekly-signups.md" },
      ],
    });

    for (const [path, kind] of [
      ["charts/weekly-signups.png", "image"],
      ["reports/weekly-signups.md", "markdown"],
      ["dashboard.html", "html"],
      ["reports/signups.csv", "table"],
      ["settings.json", "code"],
      ["reports/archive.bin", "binary"],
    ]) {
      const preview = await server.handle({ method: "GET", path: `${PREVIEW}/${path}` });

      expect(preview.json, path).toMatchObject({ file: { path }, preview: { kind } });
    }
  });

  it("shows only images in place, and downloads everything else", async () => {
    const server = createMockServer();

    const disposition = async (path: string) => {
      const reply = await server.handleBinary({
        method: "GET",
        path: `${ROOT}/${path}`,
        bytes: null,
      });

      expect(reply.status).toBe(200);

      return reply.headers["Content-Disposition"]?.split(";")[0];
    };

    expect(await disposition("charts/weekly-signups.png")).toBe("inline");
    expect(await disposition("charts/weekly-signups.png?download=1")).toBe("attachment");
    expect(await disposition("dashboard.html")).toBe("attachment");
  });

  it("uploads within the limits and deletes a file or a folder", async () => {
    const server = createMockServer();
    const headers = { "x-csrf-token": server.csrfToken() };

    const put = async (path: string, body: Uint8Array) =>
      (await server.handleBinary({ method: "PUT", path: `${ROOT}/${path}`, headers, bytes: body }))
        .status;

    expect(
      (
        await server.handleBinary({
          method: "PUT",
          path: `${ROOT}/a.txt`,
          bytes: bytes("no token"),
        })
      ).status,
    ).toBe(422);

    expect(await put("notes/a%20b.txt", bytes("hello"))).toBe(200);
    expect(await put("notes", bytes("a file over a folder"))).toBe(409);
    expect(await put("notes/a%20b.txt/c", bytes("a folder over a file"))).toBe(409);
    expect(await put("notes/../x", bytes("up"))).toBe(422);
    expect(await put("big.bin", new Uint8Array(10 * 1024 * 1024 + 1))).toBe(413);

    const removed = await server.handleBinary({
      method: "DELETE",
      path: `${ROOT}/notes`,
      headers,
      bytes: null,
    });

    expect(removed.status).toBe(200);
    expect(JSON.parse(new TextDecoder().decode(removed.bytes))).toMatchObject({
      deletedCount: 1,
      freedBytes: 5,
    });

    const gone = await server.handleBinary({
      method: "GET",
      path: `${ROOT}/notes/a%20b.txt`,
      bytes: null,
    });

    expect(gone.status).toBe(404);
  });
});
