import { fireEvent, render, screen } from "@testing-library/react";
import { createElement, type MouseEvent } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { removeToast, toastSnapshot } from "../../ui/toast-store.ts";
import { followFileLink, openFile, saveBlob, saveUrl } from "./save-file.ts";

const URL_PATH = "/rails/active_storage/blobs/redirect/signed/notes.md?disposition=attachment";

const share = vi.fn<(data: ShareData) => Promise<void>>();

const canShare = vi.fn<(data: ShareData) => boolean>();

const fetched = vi.fn<typeof fetch>();

let clicked: { readonly href: string; readonly download: string }[] = [];

/** The browser the page runs in: `standalone` is only ever set by WebKit. */
function browser(facts: { readonly standalone?: boolean; readonly maxTouchPoints: number }): void {
  const all = { canShare, share, standalone: undefined, ...facts };

  for (const [name, value] of Object.entries(all)) {
    Object.defineProperty(navigator, name, { configurable: true, value });
  }
}

function attachment(body = "# Notes\n"): Response {
  return new Response(body, {
    headers: { "Content-Type": "text/markdown", "Content-Disposition": "attachment" },
  });
}

function sharedFile(call = 0): File | undefined {
  return share.mock.calls[call]?.[0].files?.[0];
}

const titles = () => toastSnapshot().map((record) => record.title);

beforeEach(() => {
  clicked = [];
  share.mockReset().mockResolvedValue();
  canShare.mockReset().mockReturnValue(true);
  fetched.mockReset().mockImplementation(() => Promise.resolve(attachment()));
  vi.stubGlobal("fetch", fetched);
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function click(
    this: HTMLAnchorElement,
  ) {
    clicked.push({ href: this.getAttribute("href") ?? "", download: this.download });
  });
});

afterEach(() => {
  for (const name of ["canShare", "share", "standalone", "maxTouchPoints"]) {
    Reflect.deleteProperty(navigator, name);
  }

  for (const { id } of toastSnapshot()) {
    removeToast(id);
  }

  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("opening a file", () => {
  const file = (contentType: string) => ({
    url: "/rails/active_storage/blobs/redirect/signed/notes.md",
    downloadUrl: URL_PATH,
    filename: "notes.md",
    contentType,
  });

  it.each([
    ["a picture in a Home Screen app", "image/png", { maxTouchPoints: 5, standalone: true }],
    ["a PDF in a Home Screen app", "application/pdf", { maxTouchPoints: 5, standalone: true }],
    ["any file in a phone's browser", "text/markdown", { maxTouchPoints: 5, standalone: false }],
    ["any file in a desktop browser", "text/markdown", { maxTouchPoints: 0 }],
  ])("opens a new view for %s", (_name, contentType, facts) => {
    const open = vi.spyOn(window, "open").mockReturnValue(null);

    browser(facts);
    openFile(file(contentType));

    expect(open).toHaveBeenCalledExactlyOnceWith(file("").url, "_blank", "noopener");
    expect(fetched).not.toHaveBeenCalled();
  });

  it("opens the share sheet for a file a Home Screen app's new view would leave blank", async () => {
    const open = vi.spyOn(window, "open").mockReturnValue(null);

    browser({ maxTouchPoints: 5, standalone: true });
    openFile(file("text/markdown"));
    await vi.waitFor(() => expect(share).toHaveBeenCalledOnce());

    expect(fetched).toHaveBeenCalledExactlyOnceWith(URL_PATH, undefined);
    expect(sharedFile()?.name).toBe("notes.md");
    expect(open).not.toHaveBeenCalled();
  });

  /** A click on a link to `contentType`; whether the link was left to the browser. */
  const followed = (contentType: string, click: MouseEventInit = {}) => {
    render(
      createElement(
        "a",
        {
          href: "#notes",
          onClick: (event: MouseEvent<HTMLAnchorElement>) =>
            followFileLink(event, file(contentType)),
        },
        "notes.md",
      ),
    );

    return fireEvent.click(screen.getByRole("link", { name: "notes.md" }), click);
  };

  it("opens the share sheet from a link in a Home Screen app, instead of following it", async () => {
    browser({ maxTouchPoints: 5, standalone: true });

    expect(followed("text/markdown")).toBe(false);
    await vi.waitFor(() => expect(share).toHaveBeenCalledOnce());
  });

  it.each([
    ["to a picture", "image/png", {}, { maxTouchPoints: 5, standalone: true }],
    [
      "with a key held",
      "text/markdown",
      { metaKey: true },
      { maxTouchPoints: 5, standalone: true },
    ],
    ["in a phone's browser", "text/markdown", {}, { maxTouchPoints: 5, standalone: false }],
    ["in a desktop browser", "text/markdown", {}, { maxTouchPoints: 0 }],
  ])("leaves a link %s to the browser", (_name, contentType, click, facts) => {
    browser(facts);

    expect(followed(contentType, click)).toBe(true);
    expect(fetched).not.toHaveBeenCalled();
  });
});

describe("saving a file", () => {
  it.each([
    ["a desktop browser", { maxTouchPoints: 0 }],
    ["a phone's browser", { maxTouchPoints: 5, standalone: false }],
    ["an installed app outside iOS", { maxTouchPoints: 5 }],
    ["a Mac Dock app", { maxTouchPoints: 0, standalone: true }],
  ])("follows a download link in %s", (_name, facts) => {
    browser(facts);
    saveUrl(URL_PATH, "notes.md");

    expect(clicked).toEqual([{ href: URL_PATH, download: "notes.md" }]);
    expect(document.querySelector("a[download]")).toBeNull();
    expect(fetched).not.toHaveBeenCalled();
    expect(share).not.toHaveBeenCalled();
  });

  describe("in an iPhone Home Screen app", () => {
    beforeEach(() => browser({ maxTouchPoints: 5, standalone: true }));

    it("opens the share sheet with the file alone, and follows no link", async () => {
      saveUrl(URL_PATH, "notes.md");
      await vi.waitFor(() => expect(share).toHaveBeenCalledOnce());

      const file = sharedFile();

      expect(Object.keys(share.mock.calls[0]?.[0] ?? {})).toEqual(["files"]);
      expect(file?.name).toBe("notes.md");
      expect(file?.type).toBe("text/markdown");
      await expect(file?.text()).resolves.toBe("# Notes\n");
      expect(clicked).toEqual([]);
      expect(titles()).toEqual([]);
    });

    it("names an unnamed file as the server does", async () => {
      fetched.mockResolvedValue(
        new Response("a,b\n", {
          headers: { "Content-Disposition": 'attachment; filename="audit-log-20261224.csv"' },
        }),
      );
      saveUrl("/account/audit_log.csv", "");
      await vi.waitFor(() => expect(share).toHaveBeenCalledOnce());

      expect(sharedFile()?.name).toBe("audit-log-20261224.csv");
    });

    it("shares a file the page made", async () => {
      saveBlob(new Blob(["one\n"], { type: "text/plain" }), "backup-codes.txt");
      await vi.waitFor(() => expect(share).toHaveBeenCalledOnce());

      expect(sharedFile()?.name).toBe("backup-codes.txt");
      expect(clicked).toEqual([]);
    });

    it("says nothing when the person closes the sheet", async () => {
      share.mockRejectedValue(new DOMException("Closed", "AbortError"));
      saveUrl(URL_PATH, "notes.md");
      await vi.waitFor(() => expect(share).toHaveBeenCalledOnce());
      await Promise.resolve();

      expect(titles()).toEqual([]);
    });

    it.each([
      ["the first no longer counts", "NotAllowedError"],
      ["another file's sheet is still up", "InvalidStateError"],
    ])("waits for a second tap when %s", async (_name, reason) => {
      share.mockRejectedValueOnce(new DOMException("Not now", reason));
      saveUrl(URL_PATH, "notes.md");
      await vi.waitFor(() => expect(titles()).toEqual(["notes.md is ready"]));
      expect(toastSnapshot()[0]?.persist).toBe(true);

      toastSnapshot()[0]?.action?.onClick();
      await vi.waitFor(() => expect(share).toHaveBeenCalledTimes(2));

      expect(sharedFile(1)).toBe(sharedFile(0));
      expect(fetched).toHaveBeenCalledOnce();
    });

    it.each([
      ["a refused request", () => Promise.resolve(new Response("", { status: 404 }))],
      ["a sign-in page", () => Promise.resolve(new Response("<html>"))],
      ["a lost connection", () => Promise.reject(new TypeError("Load failed"))],
    ])("shares nothing and says so after %s", async (_name, answer) => {
      fetched.mockImplementation(answer);
      saveUrl(URL_PATH, "notes.md");
      await vi.waitFor(() => expect(titles()).toEqual(["Couldn't download notes.md"]));

      expect(share).not.toHaveBeenCalled();
    });

    it("says so when the device can't share the file", async () => {
      canShare.mockReturnValue(false);
      saveUrl(URL_PATH, "notes.md");
      await vi.waitFor(() => expect(titles()).toEqual(["This device can't save notes.md"]));

      expect(share).not.toHaveBeenCalled();
    });

    it("fetches a slow file once however often it's tapped, and says it's coming", async () => {
      vi.useFakeTimers();

      const answer = Promise.withResolvers<Response>();

      fetched.mockReturnValue(answer.promise);
      saveUrl(URL_PATH, "notes.md");
      vi.advanceTimersByTime(599);
      expect(titles()).toEqual([]);
      vi.advanceTimersByTime(1);
      expect(titles()).toEqual(["Getting notes.md"]);
      expect(toastSnapshot()[0]?.persist).toBe(true);
      saveUrl(URL_PATH, "notes.md");
      expect(titles()).toEqual(["Getting notes.md"]);

      // Dismissed, then tapped again: it's still coming.
      removeToast(toastSnapshot()[0]?.id ?? 0);
      saveUrl(URL_PATH, "notes.md");
      expect(titles()).toEqual(["Getting notes.md"]);

      vi.useRealTimers();
      answer.resolve(attachment());
      await vi.waitFor(() => expect(share).toHaveBeenCalledOnce());

      expect(fetched).toHaveBeenCalledOnce();
      expect(toastSnapshot().every((record) => record.closing)).toBe(true);

      saveUrl(URL_PATH, "notes.md");
      await vi.waitFor(() => expect(fetched).toHaveBeenCalledTimes(2));
    });
  });
});
