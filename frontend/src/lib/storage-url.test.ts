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
    const tooDeep = Array.from({ length: 17 }, () => "d").join("/");
    const tooLongSegment = "s".repeat(129);
    const tooLongPath = Array.from({ length: 5 }, () => "s".repeat(120)).join("/");

    for (const href of [
      "https://elsewhere.example/api/v1/storage/12/a.md",
      "//elsewhere.example/api/v1/storage/12/a.md",
      "/api/v1/storage/12/a.md?download=1",
      "/api/v1/storage/12/a.md#section",
      "/api/v1/storage/0/a.md",
      "/api/v1/storage/ember/a.md",
      "/api/v1/storage/99999999999999999999/a.md",
      "/api/v1/storage/12/",
      "/api/v1/storage/12/a//b.md",
      "/api/v1/storage/12/a/",
      "/api/v1/storage/12/%E0%A4%A",
      "/api/v1/storage/12/../../rooms/1",
      "/api/v1/storage/12/%2e%2e/2/secret.md",
      "/api/v1/storage/12/%2e%2e%2f2%2fsecret.md",
      "/api/v1/storage/12/%2e%2e%2f%2e%2e%2frooms%2f1",
      "/api/v1/storage/12/a%2f..%2fb.md",
      "/api/v1/storage/12/%2e/a.md",
      "/api/v1/storage/12/a%5cb.md",
      "/api/v1/storage/12/a%00b.md",
      "/api/v1/storage/12/a%0ab.md",
      "/api/v1/storage/12/a%3fb.md",
      "/api/v1/storage/12/a%23b.md",
      `/api/v1/storage/12/${tooDeep}`,
      `/api/v1/storage/12/${tooLongSegment}`,
      `/api/v1/storage/12/${tooLongPath}`,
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
