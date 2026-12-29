import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { type ReactNode, useCallback, useEffect, useRef } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { RoomDoc } from "../../gen/RoomDoc.ts";
import type { RoomDocAuthor } from "../../gen/RoomDocAuthor.ts";
import type { RoomDocUpdated } from "../../gen/RoomDocUpdated.ts";
import type { RoomDocVersionList } from "../../gen/RoomDocVersionList.ts";
import { actions } from "../../sync/runtime.ts";
import { applyRoomDocUpdate, docByteLength, DocPane, mergeRoomDoc } from "./doc-pane.tsx";
import { type PaneChrome, PaneChromeContext, type PaneEscapeHandler } from "./pane-frame.tsx";

const ALICE: RoomDocAuthor = {
  id: 1,
  name: "Alice",
  avatarUrl: "/users/1/avatar",
  role: "member",
  bot: false,
};

const PRIYA: RoomDocAuthor = {
  id: 2,
  name: "Priya",
  avatarUrl: "/users/2/avatar",
  role: "member",
  bot: false,
};

function textareaValue(element: HTMLElement): string {
  if (!(element instanceof HTMLTextAreaElement)) {
    throw new Error("Expected textarea element");
  }

  return element.value;
}

function createWatcher() {
  let listener: (update: RoomDocUpdated) => void = () => {};

  vi.spyOn(actions.roomDoc, "watch").mockImplementation((_roomId, cb) => {
    listener = cb;

    return () => {
      listener = () => {};
    };
  });

  return {
    emit(update: RoomDocUpdated) {
      listener(update);
    },
  };
}

function makeDoc(overrides: Partial<RoomDoc> = {}): RoomDoc {
  return {
    roomId: 10,
    body: "",
    bodyHtml: "",
    version: 0,
    updatedBy: null,
    updatedAt: null,
    canEdit: true,
    maxBytes: 65_536,
    ...overrides,
  };
}

describe("doc-pane helpers", () => {
  it("normalizes CRLF and counts UTF-8 bytes", () => {
    expect(docByteLength("a\r\nb")).toBe(3);
    expect(docByteLength("🔥")).toBe(4);
  });

  it("applies newer room_doc.updated broadcasts while preserving canEdit", () => {
    const current = makeDoc({ version: 1, body: "v1", canEdit: false });

    const stale = applyRoomDocUpdate(current, {
      roomId: 10,
      version: 1,
      body: "old",
      bodyHtml: "<p>old</p>",
      updatedBy: PRIYA,
      updatedAt: "2026-12-29T16:00:00.000Z",
    });

    expect(stale).toBe(current);

    const next = applyRoomDocUpdate(current, {
      roomId: 10,
      version: 2,
      body: "v2",
      bodyHtml: '<div class="markdown-body"><p>v2</p></div>',
      updatedBy: PRIYA,
      updatedAt: "2026-12-29T16:01:00.000Z",
    });

    expect(next.version).toBe(2);
    expect(next.body).toBe("v2");
    expect(next.canEdit).toBe(false);
    expect(next.updatedBy).toEqual(PRIYA);
  });
});

describe("DocPane", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("shows empty state, creates a doc, and applies live updates in view mode", async () => {
    const watcher = createWatcher();

    vi.spyOn(actions.roomDoc, "read").mockResolvedValue(makeDoc());

    const v1 = makeDoc({
      version: 1,
      body: "# Hello",
      bodyHtml: '<div class="markdown-body"><h1>Hello</h1></div>',
      updatedBy: ALICE,
      updatedAt: "2026-12-29T16:00:00.000Z",
    });

    const updateSpy = vi
      .spyOn(actions.roomDoc, "update")
      .mockResolvedValue({ kind: "saved", doc: v1 });

    const user = userEvent.setup();

    render(<DocPane roomId={10} />);

    await expect(screen.findByText("No doc yet.")).resolves.toBeTruthy();
    await user.click(screen.getByRole("button", { name: "Create doc" }));

    const editor = screen.getByRole("textbox", { name: "Channel doc" });

    await user.type(editor, "# Hello");
    await user.click(screen.getByRole("button", { name: "Save" }));

    expect(updateSpy).toHaveBeenCalledWith(10, "# Hello", 0);
    await expect(screen.findByRole("heading", { name: "Hello" })).resolves.toBeTruthy();

    // Live sync broadcast refreshes view mode immediately.
    watcher.emit({
      roomId: 10,
      version: 2,
      body: "# Live",
      bodyHtml: '<div class="markdown-body"><h1>Live</h1></div>',
      updatedBy: PRIYA,
      updatedAt: "2026-12-29T16:02:00.000Z",
    });

    await expect(screen.findByRole("heading", { name: "Live" })).resolves.toBeTruthy();
    expect(screen.getByText("v2")).toBeTruthy();
  });

  it("preserves unsaved text on live update and 409 conflict, with Load latest and Save onto latest", async () => {
    const watcher = createWatcher();

    const v1 = makeDoc({
      version: 1,
      body: "initial",
      bodyHtml: '<div class="markdown-body"><p>initial</p></div>',
      updatedBy: ALICE,
      updatedAt: "2026-12-29T16:00:00.000Z",
    });

    const v2 = makeDoc({
      version: 2,
      body: "server edit",
      bodyHtml: '<div class="markdown-body"><p>server edit</p></div>',
      updatedBy: PRIYA,
      updatedAt: "2026-12-29T16:01:00.000Z",
    });

    const v3 = makeDoc({
      version: 3,
      body: "merged edit",
      bodyHtml: '<div class="markdown-body"><p>merged edit</p></div>',
      updatedBy: ALICE,
      updatedAt: "2026-12-29T16:02:00.000Z",
    });

    vi.spyOn(actions.roomDoc, "read").mockResolvedValue(v1);

    const updateSpy = vi
      .spyOn(actions.roomDoc, "update")
      .mockResolvedValueOnce({ kind: "conflict", doc: v2, message: "conflict" })
      .mockResolvedValueOnce({ kind: "saved", doc: v3 });

    const user = userEvent.setup();

    render(<DocPane roomId={10} />);

    await screen.findByText("initial");
    await user.click(screen.getByRole("button", { name: "Edit" }));

    const editor = screen.getByRole("textbox", { name: "Channel doc" });

    await user.clear(editor);
    await user.type(editor, "my unsaved draft");

    // Incoming live update during edit does not clobber draft.
    watcher.emit({
      roomId: 10,
      version: 2,
      body: "server edit",
      bodyHtml: '<div class="markdown-body"><p>server edit</p></div>',
      updatedBy: PRIYA,
      updatedAt: "2026-12-29T16:01:00.000Z",
    });

    await expect(screen.findByText("Updated to v2 by Priya")).resolves.toBeTruthy();
    expect(textareaValue(editor)).toBe("my unsaved draft");

    // Attempting to save onto v1 gets 409 conflict; draft remains intact.
    await user.click(screen.getByRole("button", { name: "Save" }));
    expect(updateSpy).toHaveBeenNthCalledWith(1, 10, "my unsaved draft", 1);

    await expect(screen.findByRole("button", { name: "Load latest" })).resolves.toBeTruthy();
    expect(textareaValue(editor)).toBe("my unsaved draft");

    // Inspect latest, merge, and save onto v2.
    await user.click(screen.getByRole("button", { name: "View latest" }));
    expect(screen.getByText("server edit")).toBeTruthy();

    await user.clear(editor);
    await user.type(editor, "merged edit");
    await user.click(screen.getByRole("button", { name: "Save onto v2" }));

    expect(updateSpy).toHaveBeenNthCalledWith(2, 10, "merged edit", 2);
    await expect(screen.findByText("merged edit")).resolves.toBeTruthy();
  });

  it("browses version history and restores an older version onto the current baseVersion", async () => {
    vi.spyOn(actions.roomDoc, "watch").mockReturnValue(() => {});

    const v2 = makeDoc({
      version: 2,
      body: "current v2",
      bodyHtml: '<div class="markdown-body"><p>current v2</p></div>',
      updatedBy: PRIYA,
      updatedAt: "2026-12-29T16:01:00.000Z",
    });

    const history: RoomDocVersionList = {
      roomId: 10,
      versions: [
        {
          version: 2,
          body: "current v2",
          bodyHtml: '<div class="markdown-body"><p>current v2</p></div>',
          author: PRIYA,
          createdAt: "2026-12-29T16:01:00.000Z",
        },
        {
          version: 1,
          body: "older v1",
          bodyHtml: '<div class="markdown-body"><p>older v1</p></div>',
          author: ALICE,
          createdAt: "2026-12-29T16:00:00.000Z",
        },
      ],
      hasMore: false,
      nextBeforeVersion: null,
    };

    const v3 = makeDoc({
      version: 3,
      body: "older v1",
      bodyHtml: '<div class="markdown-body"><p>older v1</p></div>',
      updatedBy: ALICE,
      updatedAt: "2026-12-29T16:02:00.000Z",
    });

    vi.spyOn(actions.roomDoc, "read").mockResolvedValue(v2);
    vi.spyOn(actions.roomDoc, "versions").mockResolvedValue(history);

    const updateSpy = vi
      .spyOn(actions.roomDoc, "update")
      .mockResolvedValue({ kind: "saved", doc: v3 });

    const user = userEvent.setup();

    render(<DocPane roomId={10} />);

    await screen.findByText("current v2");
    await user.click(screen.getByRole("button", { name: "History" }));

    await screen.findByText("v1");
    await user.click(screen.getByRole("button", { name: /v1/ }));
    await expect(screen.findByText("older v1")).resolves.toBeTruthy();

    await user.click(screen.getByRole("button", { name: "Restore in editor" }));

    const editor = screen.getByRole("textbox", { name: "Channel doc" });

    expect(textareaValue(editor)).toBe("older v1");

    await user.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => {
      expect(updateSpy).toHaveBeenCalledWith(10, "older v1", 2);
    });
  });

  it("hides edit controls when canEdit is false", async () => {
    vi.spyOn(actions.roomDoc, "watch").mockReturnValue(() => {});
    vi.spyOn(actions.roomDoc, "read").mockResolvedValue(makeDoc({ canEdit: false }));

    render(<DocPane roomId={10} />);

    await expect(screen.findByText("No doc yet.")).resolves.toBeTruthy();
    expect(screen.queryByRole("button", { name: "Create doc" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Edit" })).toBeNull();
  });

  function PaneEscapeHarness({
    onCloseTop,
    children,
  }: {
    readonly onCloseTop: () => void;
    readonly children: ReactNode;
  }) {
    const guardRef = useRef<PaneEscapeHandler | null>(null);

    const registerEscape = useCallback((handler: PaneEscapeHandler) => {
      guardRef.current = handler;

      return () => {
        if (guardRef.current === handler) {
          guardRef.current = null;
        }
      };
    }, []);

    useEffect(() => {
      const onKeyDown = (event: KeyboardEvent) => {
        if (event.key !== "Escape" || event.defaultPrevented) {
          return;
        }

        const outcome = guardRef.current?.(event) ?? "pass";

        if (outcome === "ignore") {
          return;
        }

        event.preventDefault();

        if (outcome === "block" || outcome === "handled") {
          return;
        }

        onCloseTop();
      };

      window.addEventListener("keydown", onKeyDown);

      return () => window.removeEventListener("keydown", onKeyDown);
    }, [onCloseTop]);

    const chrome: PaneChrome = {
      onBack: null,
      backLabel: "Back",
      onClose: onCloseTop,
      phone: false,
      headingId: "right-pane-heading",
      registerEscape,
    };

    return <PaneChromeContext value={chrome}>{children}</PaneChromeContext>;
  }

  it("cancels pending history load on Back + Edit and protects dirty drafts from Escape and accidental reload", async () => {
    const watcher = createWatcher();
    const onCloseTop = vi.fn();
    const onCallEscape = vi.fn();

    const v1 = makeDoc({
      version: 1,
      body: "v1 body",
      bodyHtml: '<div class="markdown-body"><p>v1 body</p></div>',
      updatedBy: ALICE,
      updatedAt: "2026-12-29T16:00:00.000Z",
    });

    vi.spyOn(actions.roomDoc, "read").mockResolvedValue(v1);

    const versionsDeferred = Promise.withResolvers<RoomDocVersionList>();

    vi.spyOn(actions.roomDoc, "versions").mockReturnValue(versionsDeferred.promise);

    const user = userEvent.setup();

    render(
      <>
        <div className="call-view">
          <button
            type="button"
            onKeyDown={(e) => e.key === "Escape" && !e.defaultPrevented && onCallEscape()}
          >
            Call control
          </button>
        </div>
        <aside className="right-pane">
          <PaneEscapeHarness onCloseTop={onCloseTop}>
            <DocPane roomId={10} />
          </PaneEscapeHarness>
        </aside>
      </>,
    );
    await screen.findByText("v1 body");

    // Start slow History load, then Back -> Edit before it resolves.
    await user.click(screen.getByRole("button", { name: "History" }));
    await user.click(screen.getByRole("button", { name: "Back" }));
    await user.click(screen.getByRole("button", { name: "Edit" }));

    const editor = screen.getByRole("textbox", { name: "Channel doc" });

    expect(document.activeElement).toBe(editor);
    await user.type(editor, " + draft");

    // Late history resolution must NOT yank back into history or discard draft.
    await act(async () => {
      versionsDeferred.resolve({
        roomId: 10,
        versions: [
          {
            version: 1,
            body: "v1 body",
            bodyHtml: '<div class="markdown-body"><p>v1 body</p></div>',
            author: ALICE,
            createdAt: "2026-12-29T16:00:00.000Z",
          },
        ],
        hasMore: false,
        nextBeforeVersion: null,
      });
      await Promise.resolve();
    });
    expect(textareaValue(editor)).toBe("v1 body + draft");

    // Live update arrives; Reload asks confirmation while dirty before discarding.
    watcher.emit({
      roomId: 10,
      version: 2,
      body: "v2 remote",
      bodyHtml: '<div class="markdown-body"><p>v2 remote</p></div>',
      updatedBy: PRIYA,
      updatedAt: "2026-12-29T16:01:00.000Z",
    });
    await screen.findByText("Updated to v2 by Priya");

    // Escape from a covering call view is NOT intercepted and does not close the pane.
    const callControl = screen.getByRole("button", { name: "Call control" });

    callControl.focus();
    await user.keyboard("{Escape}");
    expect(onCallEscape).toHaveBeenCalledTimes(1);
    expect(onCloseTop).not.toHaveBeenCalled();

    // Escape while focused on Reload inside the pane is blocked and keeps the dirty draft open.
    const reloadButton = screen.getByRole("button", { name: "Reload" });

    reloadButton.focus();
    const esc = new KeyboardEvent("keydown", { key: "Escape", cancelable: true, bubbles: true });

    reloadButton.dispatchEvent(esc);
    expect(esc.defaultPrevented).toBe(true);
    expect(onCloseTop).not.toHaveBeenCalled();
    expect(textareaValue(editor)).toBe("v1 body + draft");

    // First click on Reload opens confirmation without clobbering draft; Discard draft loads v2.
    await user.click(reloadButton);
    expect(textareaValue(editor)).toBe("v1 body + draft");
    await user.click(screen.getByRole("button", { name: "Discard draft" }));
    expect(textareaValue(editor)).toBe("v2 remote");

    // Clean Edit steps back to View on Escape inside the pane without closing the pane.
    editor.focus();
    await user.keyboard("{Escape}");
    await expect(screen.findByText("v2 remote")).resolves.toBeTruthy();
    expect(onCloseTop).not.toHaveBeenCalled();
  });

  it("advances conflict banner, preview, and target baseVersion when v3 arrives over a v2 conflict", async () => {
    const watcher = createWatcher();

    const v1 = makeDoc({
      version: 1,
      body: "v1 initial",
      bodyHtml: '<div class="markdown-body"><p>v1 initial</p></div>',
      updatedBy: ALICE,
      updatedAt: "2026-12-29T16:00:00.000Z",
    });

    const v2 = makeDoc({
      version: 2,
      body: "v2 body",
      bodyHtml: '<div class="markdown-body"><p>v2 body</p></div>',
      updatedBy: PRIYA,
      updatedAt: "2026-12-29T16:01:00.000Z",
    });

    const v4 = makeDoc({
      version: 4,
      body: "final",
      bodyHtml: '<div class="markdown-body"><p>final</p></div>',
      updatedBy: ALICE,
      updatedAt: "2026-12-29T16:03:00.000Z",
    });

    vi.spyOn(actions.roomDoc, "read").mockResolvedValue(v1);

    const updateSpy = vi
      .spyOn(actions.roomDoc, "update")
      .mockResolvedValueOnce({ kind: "conflict", doc: v2, message: "conflict" })
      .mockResolvedValueOnce({ kind: "saved", doc: v4 });

    const user = userEvent.setup();

    render(<DocPane roomId={10} />);
    await screen.findByText("v1 initial");
    await user.click(screen.getByRole("button", { name: "Edit" }));

    const editor = screen.getByRole("textbox", { name: "Channel doc" });

    await user.clear(editor);
    await user.type(editor, "local");
    await user.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByRole("button", { name: "Save onto v2" });

    // v3 arrives live while the v2 conflict banner is already open.
    watcher.emit({
      roomId: 10,
      version: 3,
      body: "v3 body",
      bodyHtml: '<div class="markdown-body"><p>v3 body</p></div>',
      updatedBy: PRIYA,
      updatedAt: "2026-12-29T16:02:00.000Z",
    });

    await expect(screen.findByText("Updated to v3 by Priya")).resolves.toBeTruthy();
    await user.click(screen.getByRole("button", { name: "View latest" }));
    expect(screen.getByText("v3 body")).toBeTruthy();

    await user.clear(editor);
    await user.type(editor, "final");
    await user.click(screen.getByRole("button", { name: "Save onto v3" }));

    expect(updateSpy).toHaveBeenNthCalledWith(2, 10, "final", 3);
    await expect(screen.findByText("final")).resolves.toBeTruthy();
  });

  it("keeps newer versions across stale resync reads and initial-load live updates", async () => {
    const v2 = makeDoc({ version: 2, body: "v2", canEdit: false });
    const staleV1 = makeDoc({ version: 1, body: "v1", canEdit: true });
    const merged = mergeRoomDoc(v2, staleV1);

    expect(merged.version).toBe(2);
    expect(merged.body).toBe("v2");
    expect(merged.canEdit).toBe(true);

    // Live update arriving before initial read resolves must not be lost.
    const watcher = createWatcher();
    const readDeferred = Promise.withResolvers<RoomDoc>();

    vi.spyOn(actions.roomDoc, "read").mockReturnValue(readDeferred.promise);

    render(<DocPane roomId={10} />);

    watcher.emit({
      roomId: 10,
      version: 3,
      body: "live v3",
      bodyHtml: '<div class="markdown-body"><p>live v3</p></div>',
      updatedBy: PRIYA,
      updatedAt: "2026-12-29T16:02:00.000Z",
    });

    readDeferred.resolve(
      makeDoc({
        version: 2,
        body: "stale v2",
        bodyHtml: '<div class="markdown-body"><p>stale v2</p></div>',
        updatedBy: ALICE,
        updatedAt: "2026-12-29T16:01:00.000Z",
      }),
    );

    await expect(screen.findByText("live v3")).resolves.toBeTruthy();
    expect(screen.getByText("v3")).toBeTruthy();
  });
});
