import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { StorageFile } from "../../gen/StorageFile.ts";
import type { StorageFolder } from "../../gen/StorageFolder.ts";
import type { StoragePreview } from "../../gen/StoragePreview.ts";
import { actions } from "../../sync/runtime.ts";
import { closeStorage, openStorage, useStorageLocation } from "./pane-store.ts";
import { StoragePane } from "./storage-pane.tsx";

const EMBER = { id: 4, name: "Ember", avatarUrl: "/users/4/avatar" };

const file = (path: string, contentType: string): StorageFile => ({
  path,
  sizeBytes: 2048,
  contentType,
  sha256: "0".repeat(64),
  updatedAt: "2026-12-29T10:00:00.000Z",
  url: `/api/v1/storage/4/${path}`,
});

const folder = (patch: Partial<StorageFolder> = {}): StorageFolder => ({
  agent: EMBER,
  prefix: "",
  usedBytes: 1024 * 1024,
  quotaBytes: 100 * 1024 * 1024,
  maxFileBytes: 10 * 1024 * 1024,
  canWrite: true,
  files: [file("reports/q4.md", "text/markdown"), file("notes.txt", "text/plain")],
  ...patch,
});

function Shown() {
  const location = useStorageLocation();

  return location === null ? null : <StoragePane location={location} dialog />;
}

function mockFile(path: string, contentType: string, preview: StoragePreview, canWrite = true) {
  return vi
    .spyOn(actions.storage, "preview")
    .mockResolvedValue({ agent: EMBER, file: file(path, contentType), canWrite, preview });
}

async function showFile(path: string, contentType: string, preview: StoragePreview, own = true) {
  mockFile(path, contentType, preview, own);
  act(() => openStorage({ kind: "file", agentId: 4, path }));

  const view = render(<Shown />);

  await screen.findByRole("button", { name: "Ember" });

  return view.container;
}

afterEach(() => {
  act(closeStorage);
  vi.restoreAllMocks();
});

describe("a file", () => {
  it("shows an agent's HTML only in a frame that is allowed nothing", async () => {
    const source = `<script>window.pwned = true</script><h1>Hi</h1>`;

    const container = await showFile("dash.html", "text/html", {
      kind: "html",
      source,
      truncated: false,
    });

    const frame = screen.getByTitle("dash.html");
    const srcdoc = frame.getAttribute("srcdoc") ?? "";

    expect(frame.tagName).toBe("IFRAME");
    expect(frame.getAttribute("sandbox")).toBe("");
    expect(srcdoc).toContain(
      `<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; img-src data:; font-src data:; base-uri 'none'; form-action 'none'">`,
    );
    expect(srcdoc.endsWith(source)).toBe(true);
    expect(container.querySelector("h1, script")).toBeNull();

    await userEvent.setup().click(screen.getByRole("tab", { name: "Source" }));
    expect(screen.queryByTitle("dash.html")).toBeNull();
    expect(container.querySelector("code")?.textContent).toBe(source);
    expect(container.querySelector("h1, script")).toBeNull();
  });

  it("shows an image, a table, Markdown, code and a file it can't show", async () => {
    const image = await showFile("a.png", "image/png", {
      kind: "image",
      src: "/api/v1/storage/4/a.png",
    });

    expect(within(image).getByRole("img", { name: "a.png" }).getAttribute("src")).toBe(
      "/api/v1/storage/4/a.png",
    );

    mockFile("a.csv", "text/csv", {
      kind: "table",
      headers: ["Week", "Signups"],
      rows: [["1", "412"], ["2"]],
      totalRows: 300,
      truncated: true,
    });
    act(() => openStorage({ kind: "file", agentId: 4, path: "a.csv" }));
    expect(await screen.findByRole("columnheader", { name: "Signups" })).toBeTruthy();
    expect(screen.getByText("2 of 300 rows")).toBeTruthy();
    expect(screen.getByText("Preview truncated")).toBeTruthy();
    // A short row still fills its columns.
    expect(screen.getAllByRole("cell")).toHaveLength(4);

    mockFile("a.md", "text/markdown", {
      kind: "markdown",
      bodyHtml: `<div class="markdown-body"><h2>Totals</h2></div>`,
      truncated: false,
    });
    act(() => openStorage({ kind: "file", agentId: 4, path: "a.md" }));
    expect(await screen.findByRole("heading", { name: "Totals" })).toBeTruthy();

    mockFile("a.json", "application/json", {
      kind: "code",
      language: "json",
      text: `{ "a": "<b>1</b>" }`,
      truncated: false,
    });
    act(() => openStorage({ kind: "file", agentId: 4, path: "a.json" }));
    expect(await screen.findByRole("button", { name: /Copy/ })).toBeTruthy();
    expect(image.querySelector("code")?.textContent).toBe(`{ "a": "<b>1</b>" }`);

    mockFile("a.bin", "application/octet-stream", { kind: "binary" });
    act(() => openStorage({ kind: "file", agentId: 4, path: "a.bin" }));
    // The toolbar's and the card's.
    await waitFor(() =>
      expect(screen.getAllByRole("button", { name: "Download" })).toHaveLength(2),
    );
  });

  it("offers Delete only to someone who can write, and goes to the folder afterwards", async () => {
    const view = await showFile("reports/q4.md", "text/markdown", { kind: "binary" }, false);

    expect(within(view).queryByRole("button", { name: "Delete" })).toBeNull();

    mockFile("reports/q3.md", "text/markdown", { kind: "binary" });

    const list = vi.spyOn(actions.storage, "folder").mockResolvedValue(folder());

    const remove = vi
      .spyOn(actions.storage, "remove")
      .mockResolvedValue({ deletedCount: 1, freedBytes: 2048, usedBytes: 0 });

    const user = userEvent.setup();

    act(() => openStorage({ kind: "file", agentId: 4, path: "reports/q3.md" }));
    await user.click(await screen.findByRole("button", { name: "Delete" }));

    const dialog = await screen.findByRole("alertdialog", { name: "Delete q3.md?" });

    await user.click(within(dialog).getByRole("button", { name: "Delete" }));
    expect(remove).toHaveBeenCalledWith(4, "reports/q3.md");
    await waitFor(() => expect(list).toHaveBeenCalledWith(4, "reports"));
  });

  it("says why it can't open and retries cleanly", async () => {
    const preview = vi
      .spyOn(actions.storage, "preview")
      .mockRejectedValueOnce(new Error("Not found"))
      .mockResolvedValueOnce({
        agent: EMBER,
        file: file("gone.md", "text/markdown"),
        canWrite: false,
        preview: { kind: "binary" },
      });

    act(() => openStorage({ kind: "file", agentId: 4, path: "gone.md" }));
    render(<Shown />);
    expect(await screen.findByText("Not found")).toBeTruthy();

    await userEvent.setup().click(screen.getByRole("button", { name: "Try again" }));
    await waitFor(() => expect(preview).toHaveBeenCalledTimes(2));
    expect(await screen.findByRole("button", { name: "Ember" })).toBeTruthy();
  });

  it("ignores a stale response from a previous agent when switching quickly", async () => {
    let resolveFirst:
      | ((value: Awaited<ReturnType<typeof actions.storage.preview>>) => void)
      | null = null;

    const secondAgent = { id: 9, name: "Kestrel", avatarUrl: "/users/9/avatar" };

    vi.spyOn(actions.storage, "preview").mockImplementation((agentId) => {
      if (agentId === 4) {
        return new Promise((resolve) => {
          resolveFirst = resolve;
        });
      }

      return Promise.resolve({
        agent: secondAgent,
        file: { ...file("b.txt", "text/plain"), url: "/api/v1/storage/9/b.txt" },
        canWrite: false,
        preview: { kind: "binary" },
      });
    });

    act(() => openStorage({ kind: "file", agentId: 4, path: "a.txt" }));
    render(<Shown />);
    act(() => openStorage({ kind: "file", agentId: 9, path: "b.txt" }));

    expect(await screen.findByRole("button", { name: "Kestrel" })).toBeTruthy();

    await act(async () => {
      resolveFirst?.({
        agent: EMBER,
        file: file("a.txt", "text/plain"),
        canWrite: false,
        preview: { kind: "binary" },
      });
    });

    expect(screen.getByRole("button", { name: "Kestrel" })).toBeTruthy();
  });
});

describe("a folder", () => {
  it("drills into a folder and a file, and back out through the breadcrumbs", async () => {
    const list = vi.spyOn(actions.storage, "folder").mockResolvedValue(folder());
    const user = userEvent.setup();

    act(() => openStorage({ kind: "folder", agentId: 4, path: "" }));
    render(<Shown />);

    expect(await screen.findByText("1 MiB of 100 MiB")).toBeTruthy();
    await user.click(screen.getByRole("button", { name: /^reports/ }));
    await waitFor(() => expect(list).toHaveBeenLastCalledWith(4, "reports"));

    mockFile("reports/q4.md", "text/markdown", { kind: "binary" });
    await user.click(await screen.findByRole("button", { name: /^q4\.md/ }));
    expect(await screen.findByText("text/markdown")).toBeTruthy();

    const trail = screen.getByRole("navigation", { name: "Folder" });

    expect(within(trail).getByText("q4.md").getAttribute("aria-current")).toBe("page");
    await user.click(within(trail).getByRole("button", { name: "Ember" }));
    await waitFor(() => expect(list).toHaveBeenLastCalledWith(4, ""));
  });

  it("uploads into the folder shown and reads it again", async () => {
    const list = vi.spyOn(actions.storage, "folder").mockResolvedValue(folder());

    const upload = vi.spyOn(actions.storage, "upload").mockResolvedValue({
      file: file("reports/new.txt", "text/plain"),
      usedBytes: 2048,
      quotaBytes: 4096,
    });

    act(() => openStorage({ kind: "folder", agentId: 4, path: "reports" }));
    render(<Shown />);

    const picked = new File(["hello"], "new.txt", { type: "text/plain" });

    await userEvent.setup().upload(await screen.findByLabelText("Upload files"), picked);
    expect(upload).toHaveBeenCalledWith(4, "reports/new.txt", picked);
    await waitFor(() => expect(list).toHaveBeenCalledTimes(2));
  });

  it("offers a reader no changes, and nobody uploads while the quota is zero", async () => {
    const list = vi.spyOn(actions.storage, "folder").mockResolvedValue(folder({ canWrite: false }));

    act(() => openStorage({ kind: "folder", agentId: 4, path: "" }));

    const view = render(<Shown />);

    await screen.findByText("notes.txt");
    expect(screen.queryByRole("button", { name: /Delete|Upload/ })).toBeNull();
    view.unmount();

    list.mockResolvedValue(folder({ quotaBytes: 0 }));
    render(<Shown />);
    await screen.findByText("notes.txt");
    expect(screen.queryByRole("button", { name: "Upload" })).toBeNull();
    expect(screen.getByRole("button", { name: "Delete notes.txt" })).toBeTruthy();
  });
});
