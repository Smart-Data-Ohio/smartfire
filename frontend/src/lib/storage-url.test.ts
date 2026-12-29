import { describe, expect, it } from "vitest";
import { encodeStoragePath, parseStorageUrl } from "./storage-url.ts";

const ORIGIN = "https://chat.example";

describe("parseStorageUrl", () => {
  it("reads relative and same-origin links to a file or a whole folder", () => {
    const target = { agentId: 12, path: "reports/Q4 plan.md" };

    expect(parseStorageUrl("/api/v1/storage/12/reports/Q4%20plan.md", ORIGIN)).toEqual(target);
    expect(parseStorageUrl(`${ORIGIN}/api/v1/storage/12/reports/Q4%20plan.md`, ORIGIN)).toEqual(
      target,
    );

    expect(parseStorageUrl("/api/v1/storage/12", ORIGIN)).toEqual({ agentId: 12, path: "" });
  });

  it("leaves every other link alone", () => {
    for (const href of [
      "https://elsewhere.example/api/v1/storage/12/a.md",
      "//elsewhere.example/api/v1/storage/12/a.md",
      "/api/v1/storage/12/a.md?download=1",
      "/api/v1/storage/0/a.md",
      "/api/v1/storage/ember/a.md",
      "/api/v1/storage/99999999999999999999/a.md",
      "/api/v1/storage/12/%E0%A4%A",
      "/api/v1/storage/12/../../rooms/1",
      "/api/v1/storage_preview/12/a.md",
      "http://[",
    ]) {
      expect(parseStorageUrl(href, ORIGIN), href).toBeNull();
    }
  });

  it("reverses encodeStoragePath", () => {
    const path = "a b/100% & more/ñandú (1).png";

    expect(parseStorageUrl(`/api/v1/storage/3/${encodeStoragePath(path)}`, ORIGIN)).toEqual({
      agentId: 3,
      path,
    });
  });
});
