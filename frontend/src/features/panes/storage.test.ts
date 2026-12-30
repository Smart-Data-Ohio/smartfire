import { describe, expect, it } from "vitest";
import type { StorageFile } from "../../gen/StorageFile.ts";
import {
  baseName,
  crumbs,
  downloadUrl,
  folderEntries,
  formatMebibytes,
  joinPath,
  parentFolder,
} from "./storage.ts";

const file = (path: string, sizeBytes = 10): StorageFile => ({
  path,
  sizeBytes,
  contentType: "text/plain",
  sha256: "0".repeat(64),
  updatedAt: "2026-12-29T10:00:00.000Z",
  url: `/api/v1/storage/4/${path}`,
});

describe("storage paths", () => {
  it("splits and joins", () => {
    expect(baseName("a/b/c.md")).toBe("c.md");
    expect(baseName("c.md")).toBe("c.md");
    expect(parentFolder("a/b/c.md")).toBe("a/b");
    expect(parentFolder("c.md")).toBe("");
    expect(joinPath("", "c.md")).toBe("c.md");
    expect(joinPath("a/b", "c.md")).toBe("a/b/c.md");
    expect(downloadUrl(file("c.md"))).toBe("/api/v1/storage/4/c.md?download=1");
  });

  it("leads from the agent through each folder to the file", () => {
    expect(crumbs("Ember", { kind: "file", agentId: 4, path: "a/b.md" })).toEqual([
      { label: "Ember", location: { kind: "folder", agentId: 4, path: "" } },
      { label: "a", location: { kind: "folder", agentId: 4, path: "a" } },
      { label: "b.md", location: { kind: "file", agentId: 4, path: "a/b.md" } },
    ]);

    expect(crumbs("Ember", { kind: "folder", agentId: 4, path: "" })).toHaveLength(1);
  });
});

describe("folderEntries", () => {
  const files = [
    file("a/deep/one.txt", 1),
    file("a/two.txt", 2),
    file("ab.txt", 4),
    file("part-10.txt"),
    file("part-2.txt"),
  ];

  it("lists folders with their totals first, then files, in natural order", () => {
    expect(
      folderEntries(files, "").map((entry) =>
        entry.kind === "folder" ? [entry.path, entry.fileCount, entry.sizeBytes] : entry.path,
      ),
    ).toEqual([["a", 2, 3], "ab.txt", "part-2.txt", "part-10.txt"]);
  });

  it("lists only what sits directly in a folder, not a neighbour sharing its prefix", () => {
    expect(folderEntries(files, "a").map(({ kind, name, path }) => [kind, name, path])).toEqual([
      ["folder", "deep", "a/deep"],
      ["file", "two.txt", "a/two.txt"],
    ]);
  });
});

it("formats sizes in the units the limits are set in", () => {
  expect(formatMebibytes(0)).toBe("0 MiB");
  expect(formatMebibytes(1.25 * 1024 * 1024)).toBe("1.3 MiB");
  expect(formatMebibytes(100 * 1024 * 1024)).toBe("100 MiB");
  expect(formatMebibytes(10 * 1024 * 1024 * 1024)).toBe("10 GiB");
});
